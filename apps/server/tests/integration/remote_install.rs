// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Anti-SSRF and end-to-end remote `ext.install(ExtensionInstallSource::Url)` tests.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use gateway::{OMachineClient, PairOptions};
use host::extension::{
    pack_extension_bundle_tar_gz, read_manifest_with_sha256_from_tar_gz, sha256_hex,
};
use o_machine_server::extensions::fetch::{
    RemoteBundleFetchPolicy, fetch_remote_bundle_to_temp, is_disallowed_remote_ip,
};
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy, StorageSection,
};
use proto::{ExtensionInstallRequest, ExtensionInstallSource};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use crate::TestResult;

#[test]
fn anti_ssrf_ip_classifier_blocks_all_private_link_local_metadata_and_nat64_ranges() {
    let blocked: &[IpAddr] = &[
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), // Cloud IMDS
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),      // CGNAT
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),       // Multicast
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V6("fc00::1".parse().unwrap_or(Ipv6Addr::LOCALHOST)),
        IpAddr::V6("fe80::1".parse().unwrap_or(Ipv6Addr::LOCALHOST)),
        IpAddr::V6(
            "::ffff:169.254.169.254"
                .parse()
                .unwrap_or(Ipv6Addr::LOCALHOST),
        ),
        IpAddr::V6("64:ff9b::a9fe:a9fe".parse().unwrap_or(Ipv6Addr::LOCALHOST)),
    ];
    for &ip in blocked {
        assert!(is_disallowed_remote_ip(ip), "expected SSRF block for {ip}");
    }

    let allowed: &[IpAddr] = &[
        IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
        IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        IpAddr::V6("2606:2800:220:1::1".parse().unwrap_or(Ipv6Addr::LOCALHOST)),
    ];
    for &ip in allowed {
        assert!(
            !is_disallowed_remote_ip(ip),
            "expected public IP allowed: {ip}"
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_url_install_enforces_anti_ssrf_redirects_sha256_and_succeeds_end_to_end()
-> TestResult {
    let tmp = tempfile::tempdir()?;
    let (archive_bytes, manifest_sha) = build_sleep_bundle(&tmp.path().join("src"), "remote-demo")?;
    let archive_sha = sha256_hex(&archive_bytes);

    let (mock_addr, mock_task) = spawn_mock_bundle_server(archive_bytes.clone()).await?;
    let bundle_url = format!("http://{mock_addr}/remote-demo.tar.gz");
    let redirect_imds_url = format!("http://{mock_addr}/redirect-imds");

    // 1. Default policy rejects plaintext HTTP & loopback SSRF immediately.
    let default_policy = RemoteBundleFetchPolicy::default();
    assert!(
        fetch_remote_bundle_to_temp(&bundle_url, &archive_sha, &default_policy)
            .await
            .is_err(),
        "default policy must block http://127.0.0.1"
    );
    assert!(
        fetch_remote_bundle_to_temp(
            "https://169.254.169.254/latest/meta-data",
            &archive_sha,
            &default_policy
        )
        .await
        .is_err(),
        "default policy must block cloud metadata IP 169.254.169.254"
    );

    // 2. Allowlisting 127.0.0.1 still blocks redirect hop to 169.254.169.254!
    let private_policy = RemoteBundleFetchPolicy {
        allowed_install_hosts: vec!["127.0.0.1".to_owned()],
        allow_private_registry_hosts: vec!["127.0.0.1".to_owned()],
        max_bytes: 16 * 1024 * 1024,
    };
    let redirect_err =
        fetch_remote_bundle_to_temp(&redirect_imds_url, &archive_sha, &private_policy)
            .await
            .err()
            .ok_or("redirect to IMDS must be rejected")?;
    assert!(
        redirect_err.to_string().contains("169.254.169.254")
            || redirect_err.to_string().contains("not permitted"),
        "unexpected redirect error: {redirect_err}"
    );

    // 3. Tampered archive SHA-256 is rejected before extraction.
    let bad_sha = "f".repeat(64);
    assert!(
        fetch_remote_bundle_to_temp(&bundle_url, &bad_sha, &private_policy)
            .await
            .is_err()
    );

    // 4. End-to-end `ext.install(ExtensionInstallSource::Url)` on live ServerDaemon with Ed25519 trust.
    verify_remote_daemon_install_with_trust(
        &tmp.path().join("daemon"),
        bundle_url,
        archive_sha,
        manifest_sha,
    )
    .await?;

    mock_task.abort();
    Ok(())
}

#[cfg(unix)]
async fn verify_remote_daemon_install_with_trust(
    daemon_dir: &Path,
    bundle_url: String,
    archive_sha: String,
    manifest_sha: String,
) -> TestResult {
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = StorageSection::InMemory {};
    cfg.extensions.allow_private_registry_hosts = vec!["127.0.0.1".to_owned()];

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: daemon_dir.to_path_buf(),
        config: cfg,
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: None,
    })
    .await?;
    let uri = daemon
        .startup_pairing()
        .ok_or("expected startup pairing")?
        .uri
        .clone();
    let admin = OMachineClient::pair_from_uri(&uri, PairOptions::default())
        .await?
        .client;

    // Unsigned remote URL MUST be rejected under default `Strict` trust policy even with allow_unsigned=true.
    let unsigned_remote = admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Url {
                url: bundle_url.clone(),
                expected_archive_sha256: archive_sha.clone(),
            },
            id: None,
            expected_manifest_sha256: Some(manifest_sha.clone()),
            approve_permissions: false,
            allow_unsigned: true,
            allow_downgrade: false,
            allow_missing_deps: false,
            replace_package: false,
            skip_data_snapshot: false,
            force: false,
            key_id: None,
            signature: None,
            enable: true,
            replace: false,
        })
        .await;
    assert!(
        unsigned_remote.is_err(),
        "unsigned remote URL must be rejected under Strict trust policy"
    );

    // Trust an ephemeral publisher Ed25519 key and sign the remote bundle payload.
    let secret_seed = [0x42_u8; 32];
    let public_key = proto::extension::trust::ed25519_public_key_b64(&secret_seed);
    let _ = admin
        .extensions()
        .trust_add(&proto::ExtensionTrustAddRequest {
            key_id: "remote-pub-v1".to_owned(),
            public_key,
            publishers: std::collections::BTreeSet::from(["omachine".to_owned()]),
            role: proto::TrustedKeyRole::Publisher,
            label: Some("remote-install test key".to_owned()),
        })
        .await?;
    let pkg = proto::PackageId::new("omachine/remote-demo")?;
    let platform = proto::current_platform_target();
    let payload = proto::extension::trust::bundle_signing_payload(
        &pkg,
        "0.1.0",
        &platform,
        &archive_sha,
        &manifest_sha,
    );
    let signature = proto::extension::trust::sign_ed25519_payload(&secret_seed, &payload);

    let installed = admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Url {
                url: bundle_url,
                expected_archive_sha256: archive_sha,
            },
            id: None,
            expected_manifest_sha256: Some(manifest_sha),
            approve_permissions: false,
            allow_unsigned: false,
            allow_downgrade: false,
            allow_missing_deps: false,
            replace_package: false,
            skip_data_snapshot: false,
            force: false,
            key_id: Some("remote-pub-v1".to_owned()),
            signature: Some(signature),
            enable: true,
            replace: false,
        })
        .await?;
    assert_eq!(installed.extension.id.as_str(), "remote-demo");
    assert!(!installed.replaced);
    assert!(matches!(
        installed.extension.management,
        proto::ExtensionManagement::Supervised { pid: Some(_), .. }
    ));

    daemon.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
fn build_sleep_bundle(
    dir: &Path,
    id: &str,
) -> Result<(Vec<u8>, String), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    fs::create_dir_all(dir.join("bin"))?;
    let manifest = format!(
        "schema_version = 2\n\
         [extension]\n\
         package = \"omachine/{id}\"\n\
         version = \"0.1.0\"\n\
         protocol = \"om-ext/1\"\n\
         api_level = 1\n\
         [runtime]\n\
         command = \"bin/run.sh\"\n"
    );
    fs::write(dir.join("extension.toml"), manifest)?;
    let script = dir.join("bin/run.sh");
    fs::write(
        &script,
        "#!/bin/sh\ntrap 'exit 0' TERM INT\nwhile true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done\n",
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;

    let (_, archive) = pack_extension_bundle_tar_gz(dir)?;
    let (_, manifest_sha) = read_manifest_with_sha256_from_tar_gz(&archive)?;
    Ok((archive, manifest_sha))
}

async fn read_http_head(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while buf.len() < 8 * 1024 {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buf)
}

async fn spawn_mock_bundle_server(
    archive: Vec<u8>,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let body = archive.clone();
            tokio::spawn(async move {
                let req_buf = read_http_head(&mut sock).await.unwrap_or_default();
                let req_line = std::str::from_utf8(&req_buf)
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("");
                if req_line.contains("/redirect-imds") {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if req_line.contains("/remote-demo.tar.gz") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
        }
    });
    Ok((addr, handle))
}
