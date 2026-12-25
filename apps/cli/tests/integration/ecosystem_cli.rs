// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end CLI and cross-language Node.js ↔ Rust Ed25519 interoperability tests for the
//! 5-pillar Extension Ecosystem Foundation (ADR 0028):
//! 1. Real `node scripts/build-extension-bundle.mjs` (`keygen` -> `pack` -> `index`) verified
//!    byte-for-byte by Rust `RegistryClient` + `ServerDaemon`, plus automatic transitive
//!    dependency installation (`om ext install app` installing `base` first).
//! 2. Multi-instance `--as base-gpu` + `om base-gpu ...` `OMACHINE_EXT_ID=base-gpu` injection,
//!    `om ext tree`, `om ext rollback`, and `om ext lock export` -> `om ext lock sync --prune`
//!    across two independent `ServerDaemon`s.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use clap::Parser as _;
use o_machine_cli::cli::ext_cache::{ExtensionCliCache, binding_scope_key};
use o_machine_cli::cli::pair::execute_pair_join;
use o_machine_cli::cli::{Cli, dispatch};
use o_machine_cli::{ClientLayout, ConnectionTarget, TargetOptions};
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy, StorageSection,
};
use proto::event::Source;
use proto::wire::ExtensionRegistration;
use proto::{ExtensionId, ExtensionRuntimeState, SourceId, current_platform_target};
use sdk::{ClientConfig, OMachineClient};

use crate::TestResult;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-cli-eco-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct AutoExtConnector {
    task: tokio::task::JoinHandle<()>,
}

impl AutoExtConnector {
    fn spawn(handoff_dir: PathBuf, ext_id: &str) -> Result<Self, Box<dyn std::error::Error>> {
        fs::create_dir_all(&handoff_dir)?;
        let reg = ExtensionRegistration::new(Source::new(
            SourceId::new(format!("ext:{ext_id}"))?,
            "extension",
        ));
        let task = tokio::spawn(async move {
            let mut last_token = String::new();
            let mut active_conn = None;
            let token_path = handoff_dir.join("token.txt");
            let endpoint_path = handoff_dir.join("endpoint.txt");
            loop {
                if let (Ok(token), Ok(endpoint)) = (
                    tokio::fs::read_to_string(&token_path).await,
                    tokio::fs::read_to_string(&endpoint_path).await,
                ) && !token.is_empty()
                    && !endpoint.is_empty()
                    && token != last_token
                {
                    drop(active_conn.take());
                    if let Ok(client) = OMachineClient::new(ClientConfig::new(&endpoint, &token))
                        && let Ok(conn) = client.connect_extension(reg.clone()).await
                    {
                        last_token = token;
                        active_conn = Some(conn);
                    }
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        });
        Ok(Self { task })
    }
}

impl Drop for AutoExtConnector {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn bundler_script_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/build-extension-bundle.mjs")
}

async fn run_node_bundler(args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let script = bundler_script_path();
    let out = tokio::process::Command::new("node")
        .arg(&script)
        .args(args)
        .output()
        .await?;
    if !out.status.success() {
        return Err(format!(
            "build-extension-bundle.mjs {:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn prepare_packable_extension(
    root: &Path,
    name: &str,
    version: &str,
    provides: &[&str],
    requires: &[&str],
    handoff_dir: &Path,
    cli_dump_file: &Path,
) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let ext_dir = root.join(format!("src-{name}-{version}"));
    let target_dir = root.join(format!("bin-{name}-{version}"));
    fs::create_dir_all(&ext_dir)?;
    fs::create_dir_all(&target_dir)?;

    let provides_toml = provides
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let requires_toml = requires
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let manifest = format!(
        r#"schema_version = 2

[extension]
package = "omachine/{name}"
version = "{version}"
name = "Node Interop {name}"
description = "Cross-language signed test extension"
protocol = "om-ext/1"
api_level = 1

[contracts]
provides = [{provides_toml}]
requires = [{requires_toml}]

[permissions]
upcalls = ["control"]
control_provide = ["$self"]

[runtime]
command = "bin/oms-ext-{name}"
cli_command = "bin/om-{name}"
"#
    );
    fs::write(ext_dir.join("extension.toml"), manifest)?;

    let daemon_bin = target_dir.join(format!("oms-ext-{name}"));
    let hdir = handoff_dir.display();
    let daemon_script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         trap 'exit 0' TERM INT\n\
         mkdir -p '{hdir}'\n\
         printf '%s' \"$OMACHINE_EXT_ENDPOINT\" > '{hdir}/endpoint.txt.tmp'\n\
         mv '{hdir}/endpoint.txt.tmp' '{hdir}/endpoint.txt'\n\
         printf '%s' \"$OMACHINE_EXT_TOKEN\" > '{hdir}/token.txt.tmp'\n\
         mv '{hdir}/token.txt.tmp' '{hdir}/token.txt'\n\
         while true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done\n"
    );
    fs::write(&daemon_bin, daemon_script)?;
    fs::set_permissions(&daemon_bin, fs::Permissions::from_mode(0o755))?;

    let cli_bin = target_dir.join(format!("om-{name}"));
    let dump = cli_dump_file.display();
    let cli_script = format!(
        "#!/bin/sh\n\
         printf 'EXT_ID=%s\\nARGS=%s\\n' \"${{OMACHINE_EXT_ID:-}}\" \"$*\" > '{dump}'\n\
         echo 'cli-ok'\n"
    );
    fs::write(&cli_bin, cli_script)?;
    fs::set_permissions(&cli_bin, fs::Permissions::from_mode(0o755))?;

    Ok((ext_dir, target_dir))
}

async fn read_http_head(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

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

async fn spawn_static_dir_server(
    dir: PathBuf,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), std::io::Error> {
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let root = dir.clone();
            tokio::spawn(async move {
                let buf = read_http_head(&mut sock).await.unwrap_or_default();
                let req_path = std::str::from_utf8(&buf)
                    .unwrap_or("")
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .trim_start_matches('/');
                if req_path.is_empty() || req_path.contains("..") || req_path.contains('/') {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let file_path = root.join(req_path);
                let Ok(body) = tokio::fs::read(&file_path).await else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };
                let ext_is = |s: &str| {
                    Path::new(req_path)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case(s))
                };
                let ct = if ext_is("json") {
                    "application/json"
                } else if ext_is("gz") {
                    "application/gzip"
                } else {
                    "application/octet-stream"
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    Ok((addr, handle))
}

async fn start_server_and_pair(
    server_dir: PathBuf,
    cli_dir: &Path,
    alias: &str,
) -> Result<(ServerDaemon, OMachineClient), Box<dyn std::error::Error>> {
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = StorageSection::InMemory {};
    cfg.extensions.allow_private_registry_hosts = vec!["127.0.0.1".to_owned()];
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: server_dir,
        config: cfg,
        oracle_override: None,
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing")?
        .uri
        .clone();
    let target_opts = TargetOptions {
        cli_dir: cli_dir.to_path_buf(),
        machine: None,
        endpoint: None,
        token: None,
        allow_insecure_http: false,
    };
    let _ = execute_pair_join(
        &target_opts,
        &uri,
        Some(alias),
        Some("cli".to_owned()),
        None,
    )
    .await?;
    let client_opts = TargetOptions {
        machine: Some(alias.to_owned()),
        ..target_opts
    };
    let client = ConnectionTarget::resolve(&client_opts)?.client;
    Ok((daemon, client))
}

async fn run_om(cli_dir: &Path, args: &[&str]) -> TestResult {
    let dir_s = cli_dir.to_string_lossy().into_owned();
    let mut full = vec!["om", "--cli-dir", &dir_s, "--json"];
    full.extend_from_slice(args);
    dispatch(Cli::try_parse_from(full)?).await?;
    Ok(())
}

async fn wait_for_running(admin: &OMachineClient, id: &str) -> TestResult {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let detail = admin.extensions().get(id).await?;
        if matches!(
            detail.summary.management,
            proto::ExtensionManagement::Supervised {
                state: ExtensionRuntimeState::Running,
                ..
            }
        ) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for '{id}' to reach Running, last management={:?}",
                detail.summary.management
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_bundler_ed25519_keygen_pack_index_verifies_end_to_end_in_rust_cli_and_server()
-> TestResult {
    let tmp = TempDir::new("node-interop")?;
    let h_base = tmp.0.join("h-base");
    let h_app = tmp.0.join("h-app");
    let c_base = AutoExtConnector::spawn(h_base.clone(), "base")?;
    let c_app = AutoExtConnector::spawn(h_app.clone(), "app")?;
    let (public_key, reg_addr, reg_task) =
        build_node_interop_registry(&tmp.0, &h_base, &h_app, &tmp.0.join("cli-dump.txt")).await?;
    let registry_url = format!("http://{reg_addr}/registry.json");

    let cli_dir = tmp.0.join("cli");
    let (daemon, admin) =
        start_server_and_pair(tmp.0.join("server"), &cli_dir, "node-test").await?;

    trust_key_on(&cli_dir, "node-test", "node-rel-v1", &public_key).await?;
    run_om(
        &cli_dir,
        &[
            "ext",
            "install",
            "app",
            "--registry",
            &registry_url,
            "--yes",
        ],
    )
    .await?;

    let list = admin.extensions().list().await?;
    assert!(list.iter().any(|e| e.id.as_str() == "base"));
    assert!(list.iter().any(|e| e.id.as_str() == "app"));
    wait_for_running(&admin, "app").await?;

    let cache = ExtensionCliCache::from_layout(&ClientLayout::new(&cli_dir));
    let scope = binding_scope_key(Some(daemon.machine_id()));
    assert!(
        cache
            .resolve(Some(&scope), &ExtensionId::new("base")?)?
            .is_some()
    );
    assert!(
        cache
            .resolve(Some(&scope), &ExtensionId::new("app")?)?
            .is_some()
    );

    // Monotonic anti-rollback watermark (sequence = 7) must be persisted in oms `trust.json`,
    // and replaying a validly signed older registry (sequence = 6) must be rejected fail-closed!
    let trust_store = admin.extensions().trust_list().await?;
    assert_eq!(
        trust_store.registry_watermarks.get(&registry_url),
        Some(&7),
        "expected sequence watermark 7 persisted in trust.json"
    );
    let dist_dir = tmp.0.join("dist");
    let _ = run_node_bundler(&[
        "index",
        "--input-dir",
        &dist_dir.to_string_lossy(),
        "--out",
        &dist_dir.join("registry.json").to_string_lossy(),
        "--sequence",
        "6",
        "--key-id",
        "node-rel-v1",
        "--signing-key",
        &tmp.0.join("release.seed").to_string_lossy(),
    ])
    .await?;
    assert!(
        run_om(
            &cli_dir,
            &["ext", "search", "app", "--registry", &registry_url]
        )
        .await
        .is_err(),
        "replaying validly signed older registry sequence 6 < 7 must be rejected"
    );

    drop((c_base, c_app));
    daemon.shutdown().await?;
    reg_task.abort();
    Ok(())
}

async fn build_node_interop_registry(
    root: &Path,
    h_base: &Path,
    h_app: &Path,
    dump: &Path,
) -> Result<(String, std::net::SocketAddr, tokio::task::JoinHandle<()>), Box<dyn std::error::Error>>
{
    let platform = current_platform_target();
    let dist_dir = root.join("dist");
    let seed_file = root.join("release.seed");
    let keygen_out = run_node_bundler(&[
        "keygen",
        "--out-seed",
        &seed_file.to_string_lossy(),
        "--json",
    ])
    .await?;
    let public_key = serde_json::from_str::<serde_json::Value>(&keygen_out)?["public_key"]
        .as_str()
        .ok_or("missing public_key from node keygen")?
        .to_owned();

    let (base_src, base_bin) =
        prepare_packable_extension(root, "base", "0.1.0", &["base@1.0"], &[], h_base, dump)?;
    let (app_src, app_bin) = prepare_packable_extension(
        root,
        "app",
        "0.1.0",
        &["app@1.0"],
        &["base@1.0"],
        h_app,
        dump,
    )?;
    for (src, bin) in [(&base_src, &base_bin), (&app_src, &app_bin)] {
        let _ = run_node_bundler(&[
            "pack",
            "--ext-dir",
            &src.to_string_lossy(),
            "--platform",
            &platform,
            "--target-dir",
            &bin.to_string_lossy(),
            "--out-dir",
            &dist_dir.to_string_lossy(),
        ])
        .await?;
    }
    let reg_out = dist_dir.join("registry.json");
    let _ = run_node_bundler(&[
        "index",
        "--input-dir",
        &dist_dir.to_string_lossy(),
        "--out",
        &reg_out.to_string_lossy(),
        "--sequence",
        "7",
        "--key-id",
        "node-rel-v1",
        "--signing-key",
        &seed_file.to_string_lossy(),
    ])
    .await?;
    let (addr, task) = spawn_static_dir_server(dist_dir).await?;
    Ok((public_key, addr, task))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn om_ext_as_instance_env_dispatch_tree_rollback_and_lock_sync_prune() -> TestResult {
    let tmp = TempDir::new("cli-lock")?;
    let dump = tmp.0.join("cli-dump.txt");
    let h_gpu = tmp.0.join("h-gpu");
    let h_stray = tmp.0.join("h-stray");
    let c_gpu = AutoExtConnector::spawn(h_gpu.clone(), "base-gpu")?;
    let c_stray = AutoExtConnector::spawn(h_stray.clone(), "stray")?;

    let (public_key, reg_addr, reg_task) =
        build_lock_sync_registry(&tmp.0, &h_gpu, &h_stray, &dump).await?;
    let registry_url = format!("http://{reg_addr}/registry.json");
    let cli_dir = tmp.0.join("cli");
    let (daemon1, admin1) = start_server_and_pair(tmp.0.join("s1"), &cli_dir, "primary").await?;

    trust_key_on(&cli_dir, "primary", "lock-rel-v1", &public_key).await?;
    let lock_path = tmp.0.join("exported.lock");
    verify_primary_as_rollback_and_export(&cli_dir, &admin1, &registry_url, &dump, &lock_path)
        .await?;
    verify_replica_lock_sync_prune(
        &tmp.0,
        &cli_dir,
        &public_key,
        &registry_url,
        &lock_path,
        c_gpu,
        c_stray,
    )
    .await?;

    daemon1.shutdown().await?;
    reg_task.abort();
    Ok(())
}

async fn verify_primary_as_rollback_and_export(
    cli_dir: &Path,
    admin1: &OMachineClient,
    registry_url: &str,
    dump: &Path,
    lock_path: &Path,
) -> TestResult {
    run_om(
        cli_dir,
        &[
            "--machine",
            "primary",
            "ext",
            "install",
            "base@0.1.0",
            "--as",
            "base-gpu",
            "--registry",
            registry_url,
            "--yes",
        ],
    )
    .await?;
    dispatch(Cli::try_parse_from([
        "om",
        "--cli-dir",
        &cli_dir.to_string_lossy(),
        "--machine",
        "primary",
        "base-gpu",
        "ping",
    ])?)
    .await?;
    let dumped = fs::read_to_string(dump)?;
    assert!(
        dumped.contains("EXT_ID=base-gpu"),
        "expected OMACHINE_EXT_ID=base-gpu in external dispatch, got:\n{dumped}"
    );

    run_om(cli_dir, &["--machine", "primary", "ext", "tree"]).await?;
    run_om(
        cli_dir,
        &[
            "--machine",
            "primary",
            "ext",
            "install",
            "base@0.2.0",
            "--as",
            "base-gpu",
            "--replace",
            "--registry",
            registry_url,
            "--yes",
        ],
    )
    .await?;
    assert_eq!(
        admin1
            .extensions()
            .get("base-gpu")
            .await?
            .summary
            .version
            .as_deref(),
        Some("0.2.0")
    );
    run_om(
        cli_dir,
        &["--machine", "primary", "ext", "rollback", "base-gpu"],
    )
    .await?;
    assert_eq!(
        admin1
            .extensions()
            .get("base-gpu")
            .await?
            .summary
            .version
            .as_deref(),
        Some("0.1.0")
    );
    run_om(
        cli_dir,
        &[
            "--machine",
            "primary",
            "ext",
            "lock",
            "export",
            "--output",
            &lock_path.to_string_lossy(),
        ],
    )
    .await?;
    assert!(lock_path.is_file());
    Ok(())
}

async fn trust_key_on(cli_dir: &Path, machine: &str, key_id: &str, public_key: &str) -> TestResult {
    run_om(
        cli_dir,
        &[
            "--machine",
            machine,
            "ext",
            "trust",
            "add",
            "--key-id",
            key_id,
            "--public-key",
            public_key,
            "--publisher",
            "omachine",
            "--role",
            "registry",
        ],
    )
    .await
}

async fn verify_replica_lock_sync_prune(
    root: &Path,
    cli_dir: &Path,
    public_key: &str,
    registry_url: &str,
    lock_path: &Path,
    c_gpu: AutoExtConnector,
    c_stray: AutoExtConnector,
) -> TestResult {
    let (daemon2, admin2) = start_server_and_pair(root.join("s2"), cli_dir, "replica").await?;
    trust_key_on(cli_dir, "replica", "lock-rel-v1", public_key).await?;
    run_om(
        cli_dir,
        &[
            "--machine",
            "replica",
            "ext",
            "install",
            "stray",
            "--registry",
            registry_url,
            "--yes",
        ],
    )
    .await?;
    run_om(
        cli_dir,
        &[
            "--machine",
            "replica",
            "ext",
            "lock",
            "sync",
            &lock_path.to_string_lossy(),
            "--registry",
            registry_url,
            "--prune",
            "--yes",
        ],
    )
    .await?;

    let replica_exts = admin2.extensions().list().await?;
    assert_eq!(
        replica_exts.len(),
        1,
        "stray must be pruned on replica: {replica_exts:?}"
    );
    assert_eq!(replica_exts[0].id.as_str(), "base-gpu");
    assert_eq!(replica_exts[0].version.as_deref(), Some("0.1.0"));
    drop((c_gpu, c_stray));
    daemon2.shutdown().await?;
    Ok(())
}

async fn build_lock_sync_registry(
    root: &Path,
    h_gpu: &Path,
    h_stray: &Path,
    dump: &Path,
) -> Result<(String, std::net::SocketAddr, tokio::task::JoinHandle<()>), Box<dyn std::error::Error>>
{
    let platform = current_platform_target();
    let dist_dir = root.join("dist");
    let seed_file = root.join("release.seed");
    let keygen_out = run_node_bundler(&[
        "keygen",
        "--out-seed",
        &seed_file.to_string_lossy(),
        "--json",
    ])
    .await?;
    let public_key = serde_json::from_str::<serde_json::Value>(&keygen_out)?["public_key"]
        .as_str()
        .ok_or("missing public_key")?
        .to_owned();

    let (b1_src, b1_bin) =
        prepare_packable_extension(root, "base", "0.1.0", &["base@1.0"], &[], h_gpu, dump)?;
    let (b2_src, b2_bin) =
        prepare_packable_extension(root, "base", "0.2.0", &["base@1.0"], &[], h_gpu, dump)?;
    let (st_src, st_bin) =
        prepare_packable_extension(root, "stray", "0.1.0", &["stray@1.0"], &[], h_stray, dump)?;

    for (src, bin) in [(&b1_src, &b1_bin), (&b2_src, &b2_bin), (&st_src, &st_bin)] {
        let _ = run_node_bundler(&[
            "pack",
            "--ext-dir",
            &src.to_string_lossy(),
            "--platform",
            &platform,
            "--target-dir",
            &bin.to_string_lossy(),
            "--out-dir",
            &dist_dir.to_string_lossy(),
        ])
        .await?;
    }
    let reg_out = dist_dir.join("registry.json");
    let _ = run_node_bundler(&[
        "index",
        "--input-dir",
        &dist_dir.to_string_lossy(),
        "--out",
        &reg_out.to_string_lossy(),
        "--sequence",
        "1",
        "--key-id",
        "lock-rel-v1",
        "--signing-key",
        &seed_file.to_string_lossy(),
    ])
    .await?;
    let (addr, task) = spawn_static_dir_server(dist_dir).await?;
    Ok((public_key, addr, task))
}
