// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end tests for `oms backup`, `oms restore`, and strictly read-only `oms doctor`.

use std::fs::{self, File};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use gateway::{ClientConfig, OMachineClient, PairOptions};
use o_machine_server::cli::ops::{
    BackupArgs, DoctorArgs, DoctorStatus, RestoreArgs, execute_backup, execute_doctor,
    execute_restore,
};
use o_machine_server::{DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy};
use proto::event::BlobData;
use serde_json::json;

use crate::TestResult;

fn local_sqlite_config() -> DaemonConfig {
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.oracle.discover_from_env = false;
    cfg
}

#[tokio::test]
async fn online_backup_restore_roundtrip_and_readonly_doctor() -> TestResult {
    let base = tempfile::tempdir()?;
    let missing_dir = base.path().join("never-created");

    // 1. `oms doctor` is strictly read-only and never creates missing directories or files.
    let missing_report = execute_doctor(&DoctorArgs {
        data_dir: missing_dir.clone(),
        config: None,
        json: false,
    });
    assert!(!missing_dir.exists(), "doctor must never create data_dir");
    assert!(missing_report.overall_ok, "warnings alone must not fail");

    // 2. Start a live SQLite+FS daemon and write real state + binary blob + token.
    let src_dir = base.path().join("live-node");
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: src_dir.clone(),
        config: local_sqlite_config(),
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: None,
    })
    .await?;
    let orig_machine_id = daemon.machine_id().to_string();
    let pairing = daemon.startup_pairing().ok_or("expected startup pairing")?;
    let paired = OMachineClient::pair_from_uri(
        &pairing.uri,
        PairOptions::for_surface("cli", Some("ops-test".to_owned())),
    )
    .await?;
    let client = &paired.client;

    assert!(
        client
            .control("state.set", json!({ "key": "ops:marker", "value": "v42" }))
            .await?
            .ok
    );
    let receipt = client
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            Some("hello.txt".to_owned()),
            proto::Bytes::from_static(b"backup-blob-payload"),
        ))
        .await?;

    // 3. `oms doctor` against a live running daemon reports locked PID and healthy SQLite.
    assert_live_doctor_healthy(&src_dir)?;

    // 4. Take an ONLINE backup while `daemon` is running and verify 0600 archive + manifest.
    let archive_path = base.path().join("snapshot.tar.gz");
    let backup = execute_backup(&BackupArgs {
        data_dir: src_dir.clone(),
        config: None,
        output: Some(archive_path.clone()),
        include_workspace: false,
    })?;
    assert_eq!(
        backup.manifest.machine_id.as_deref(),
        Some(orig_machine_id.as_str())
    );
    assert!(backup.manifest.files.contains_key("data/o-machine.db"));
    assert!(backup.manifest.files.contains_key("identity/signing.key"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&archive_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "backup archive must be 0600");
    }

    // 5. `oms restore` refuses to overwrite a live running daemon holding InstanceLock.
    assert!(
        execute_restore(&RestoreArgs {
            archive: archive_path.clone(),
            data_dir: src_dir.clone(),
            force: true,
        })
        .is_err(),
        "restore must fail while live daemon holds lock"
    );
    daemon.shutdown().await?;

    // 6. Restore into a fresh target directory, verify --force rollback, and reboot daemon.
    let restored_dir = base.path().join("restored-node");
    verify_restore_and_reboot(
        &archive_path,
        &restored_dir,
        &orig_machine_id,
        &paired.token,
        &receipt.id,
    )
    .await
}

fn assert_live_doctor_healthy(src_dir: &Path) -> TestResult {
    let live_doc = execute_doctor(&DoctorArgs {
        data_dir: src_dir.to_path_buf(),
        config: None,
        json: true,
    });
    assert!(
        live_doc.overall_ok,
        "unexpected doctor failure: {live_doc:?}"
    );
    let lock_check = live_doc
        .checks
        .iter()
        .find(|c| c.name == "instance_lock")
        .ok_or("missing instance_lock check")?;
    assert!(
        lock_check.summary.contains("running"),
        "got {}",
        lock_check.summary
    );
    let db_check = live_doc
        .checks
        .iter()
        .find(|c| c.name == "sqlite_database")
        .ok_or("missing sqlite_database check")?;
    assert_eq!(db_check.status, DoctorStatus::Pass);
    Ok(())
}

async fn verify_restore_and_reboot(
    archive_path: &Path,
    restored_dir: &Path,
    orig_machine_id: &str,
    bearer_token: &str,
    blob_id: &proto::BlobId,
) -> TestResult {
    let restored = execute_restore(&RestoreArgs {
        archive: archive_path.to_path_buf(),
        data_dir: restored_dir.to_path_buf(),
        force: false,
    })?;
    assert!(restored.rollback_dir.is_none());

    assert!(
        execute_restore(&RestoreArgs {
            archive: archive_path.to_path_buf(),
            data_dir: restored_dir.to_path_buf(),
            force: false,
        })
        .is_err()
    );
    let forced = execute_restore(&RestoreArgs {
        archive: archive_path.to_path_buf(),
        data_dir: restored_dir.to_path_buf(),
        force: true,
    })?;
    assert!(forced.rollback_dir.is_some_and(|p| p.is_dir()));

    let rebooted = ServerDaemon::start(DaemonStartOptions {
        data_dir: restored_dir.to_path_buf(),
        config: local_sqlite_config(),
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: None,
    })
    .await?;
    assert_eq!(rebooted.machine_id().to_string(), orig_machine_id);
    let mut reboot_cfg = ClientConfig::new(rebooted.local_http_url(), bearer_token);
    reboot_cfg.expected_machine_id = Some(rebooted.machine_id().clone());
    let reboot_client = OMachineClient::new(reboot_cfg)?;
    let got_state = reboot_client
        .control("state.get", json!({ "key": "ops:marker" }))
        .await?;
    assert_eq!(got_state.payload["value"], json!("v42"));
    let got_blob = reboot_client.blobs().download(blob_id).await?;
    assert_eq!(got_blob.bytes.as_ref(), b"backup-blob-payload");
    rebooted.shutdown().await?;
    Ok(())
}

#[test]
fn restore_rejects_traversal_and_tampered_manifest_without_mutating_live_data() -> TestResult {
    let base = tempfile::tempdir()?;
    let target = base.path().join("target");
    fs::create_dir_all(&target)?;
    fs::write(target.join("config.toml"), "schema_version = 1\n")?;

    // Build a malicious tar.gz containing a path-traversal entry (`../escape.txt`).
    let bad_archive = base.path().join("traversal.tar.gz");
    write_raw_tar_gz(&bad_archive, &[("../escape.txt", b"pwned")])?;
    assert!(
        execute_restore(&RestoreArgs {
            archive: bad_archive,
            data_dir: target.clone(),
            force: true,
        })
        .is_err()
    );
    assert!(!base.path().join("escape.txt").exists());
    assert_eq!(
        fs::read_to_string(target.join("config.toml"))?,
        "schema_version = 1\n"
    );

    // Build a tampered archive whose SHA-256 in backup_manifest.json does not match payload.
    let tampered_archive = base.path().join("tampered.tar.gz");
    let bad_manifest = serde_json::to_vec(&json!({
        "schema_version": 1,
        "created_at_ms": 1,
        "includes_workspace": false,
        "files": {
            "config.toml": {
                "size_bytes": 19,
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
            }
        }
    }))?;
    write_raw_tar_gz(
        &tampered_archive,
        &[
            ("config.toml", b"schema_version = 1\n"),
            ("backup_manifest.json", &bad_manifest),
        ],
    )?;
    assert!(
        execute_restore(&RestoreArgs {
            archive: tampered_archive,
            data_dir: target,
            force: true,
        })
        .is_err()
    );
    Ok(())
}

fn write_raw_tar_gz(dest: &Path, entries: &[(&str, &[u8])]) -> TestResult {
    let file = File::create(dest)?;
    let enc = GzEncoder::new(file, Compression::default());
    let mut tar = tar::Builder::new(enc);
    for (name, bytes) in entries {
        let mut header = tar::Header::new_old();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        header.set_mode(0o600);
        let name_bytes = name.as_bytes();
        header.as_old_mut().name[..name_bytes.len()].copy_from_slice(name_bytes);
        header.set_cksum();
        tar.append(&header, *bytes)?;
    }
    let enc = tar.into_inner()?;
    let _ = enc.finish()?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn external_extension_token_file_enforces_perms_preserves_first_boot_qr_and_restricts_plane()
-> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    use o_machine_server::cli::serve::parse_extension_token_file_arg;
    use o_machine_server::{ExternalExtensionTokenEntry, StorageSection};
    use proto::SourceId;

    // 1. CLI `--extension-token-file` parser validates `<source_id>=<path>`.
    let parsed = parse_extension_token_file_arg("node:workspace=/run/secrets/workspace_token")?;
    assert_eq!(parsed.source_id, "node:workspace");
    assert_eq!(parsed.token_file, Path::new("/run/secrets/workspace_token"));
    assert!(parse_extension_token_file_arg("missing-equals").is_err());
    assert!(parse_extension_token_file_arg("invalid id=/tmp/tok").is_err());

    let tmp = tempfile::tempdir()?;
    let tok_file = tmp.path().join("workspace_token");
    fs::write(&tok_file, "om_sidecar_secret_token_value_123456\n")?;

    let make_ext_cfg = |tok: &Path| {
        let mut cfg = local_sqlite_config();
        cfg.storage = StorageSection::InMemory {};
        cfg.extensions.external_tokens = vec![ExternalExtensionTokenEntry {
            source_id: "node:workspace".to_owned(),
            token_file: tok.to_path_buf(),
            label: Some("Cloud Sidecar".to_owned()),
        }];
        cfg
    };

    // 2. World-readable (0644) and group-writable (0660) secret files MUST fail fast BEFORE
    //    initializing `identity/` so a bad token file on first boot never drops an unseen Recovery Key.
    let bad_dir = tmp.path().join("node-bad");
    for bad_mode in [0o644, 0o660] {
        fs::set_permissions(&tok_file, fs::Permissions::from_mode(bad_mode))?;
        assert!(
            ServerDaemon::start(DaemonStartOptions {
                data_dir: bad_dir.clone(),
                config: make_ext_cfg(&tok_file),
                startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
                oracle_override: None,
            })
            .await
            .is_err(),
            "insecure mode {bad_mode:04o} external token file must be rejected"
        );
    }
    assert!(
        !bad_dir.join("identity/signing.key").exists(),
        "failed external token load on first boot must not initialize identity keystore"
    );

    // 3. Group-readable (0440 Docker/K8s fsGroup mount) succeeds AND preserves first-boot QR!
    fs::set_permissions(&tok_file, fs::Permissions::from_mode(0o440))?;
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.path().join("node-ok"),
        config: make_ext_cfg(&tok_file),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: None,
    })
    .await?;
    assert!(
        daemon.startup_pairing().is_some(),
        "first-boot AutoIfNoTokens peer QR must still be minted when external_tokens are configured"
    );

    // 4. External sidecar token is strictly `extension_only`: privileged Control Plane RPCs,
    //    Observe Plane, and Data Plane are rejected while Extension Plane authenticates cleanly.
    let sidecar_client = OMachineClient::new(ClientConfig::new(
        daemon.local_http_url(),
        "om_sidecar_secret_token_value_123456",
    ))?;
    assert!(
        matches!(
            sidecar_client.tokens().list().await,
            Err(gateway::GatewayError::Unauthorized(_) | gateway::GatewayError::Forbidden(_))
        ),
        "external extension token must not grant privileged control-plane access"
    );
    assert!(
        matches!(
            sidecar_client
                .connect_observe(proto::observe::ObserveFilter::default())
                .await,
            Err(gateway::GatewayError::Forbidden(_))
        ),
        "external extension token must be forbidden from WS /v1/observe"
    );
    assert!(
        matches!(
            sidecar_client.connect_data("cli").await,
            Err(gateway::GatewayError::Forbidden(_))
        ),
        "external extension token must be forbidden from WS /v1/data"
    );
    let source_id = SourceId::new("node:workspace")?;
    let ext_conn = sidecar_client
        .connect_extension(proto::wire::ExtensionRegistration::new(
            proto::event::Source::new(source_id.clone(), "extension"),
        ))
        .await?;
    assert!(
        daemon
            .kernel()
            .gateway()
            .extension_session_epoch(&source_id)
            .is_some()
    );
    ext_conn.close().await;
    daemon.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn backup_preserves_external_parent_mode_and_doctor_accepts_symlinked_root() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir()?;
    let node_dir = tmp.path().join("node");
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: node_dir.clone(),
        config: local_sqlite_config(),
        startup_pairing: StartupPairingPolicy::Never,
        oracle_override: None,
    })
    .await?;
    daemon.shutdown().await?;

    let ext_out_dir = tmp.path().join("external-0755");
    fs::create_dir_all(&ext_out_dir)?;
    fs::set_permissions(&ext_out_dir, fs::Permissions::from_mode(0o755))?;
    let snap_path = ext_out_dir.join("snap.tar.gz");
    let _ = execute_backup(&BackupArgs {
        data_dir: node_dir.clone(),
        config: None,
        output: Some(snap_path.clone()),
        include_workspace: false,
    })?;
    let dir_mode = fs::metadata(&ext_out_dir)?.permissions().mode() & 0o777;
    assert_eq!(
        dir_mode, 0o755,
        "explicit backup --output must never mutate permissions of existing external parent dir"
    );
    let snap_mode = fs::metadata(&snap_path)?.permissions().mode() & 0o777;
    assert_eq!(snap_mode, 0o600, "backup archive itself must remain 0600");

    let symlink_root = tmp.path().join("systemd-root-link");
    std::os::unix::fs::symlink(&node_dir, &symlink_root)?;
    let doc = execute_doctor(&DoctorArgs {
        data_dir: symlink_root,
        config: None,
        json: true,
    });
    assert!(
        doc.overall_ok,
        "doctor should accept symlinked root_dir (systemd DynamicUser=yes): {doc:#?}"
    );
    Ok(())
}
