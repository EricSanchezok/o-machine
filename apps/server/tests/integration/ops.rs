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
async fn external_extensions_enforce_manifest_permissions_preserves_first_boot_qr_and_blocks_escalation()
-> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    use o_machine_server::cli::serve::parse_external_extension_arg;
    use o_machine_server::{ExternalExtensionEntry, StorageSection};
    use proto::{ExtensionPermissionsSection, UpcallKind};

    // 1. CLI `--external-extension` parser validates `<manifest_path>=<token_path>`.
    let parsed = parse_external_extension_arg(
        "/etc/o-machine/manifests/workspace.toml=/run/secrets/workspace_token",
    )?;
    assert_eq!(
        parsed.manifest_file.as_deref(),
        Some(Path::new("/etc/o-machine/manifests/workspace.toml"))
    );
    assert_eq!(parsed.token_file, Path::new("/run/secrets/workspace_token"));
    assert!(parse_external_extension_arg("missing-equals").is_err());
    assert!(parse_external_extension_arg("=/tmp/tok").is_err());
    assert!(parse_external_extension_arg("/tmp/extension.toml=").is_err());

    let tmp = tempfile::tempdir()?;
    let ws_tok_file = tmp.path().join("workspace_token");
    fs::write(&ws_tok_file, "om_sidecar_secret_token_value_123456\n")?;
    let ws_manifest = tmp.path().join("workspace.extension.toml");
    fs::write(
        &ws_manifest,
        r#"
schema_version = 2

[extension]
package = "omachine/workspace"
version = "0.1.0"
name = "Workspace Sidecar"
protocol = "om-ext/1"
api_level = 1

[runtime]
command = "bin/oms-ext-workspace"

[permissions]
upcalls = ["capability", "control", "signal"]
control_provide = ["$self"]
syscalls = ["storage", "skills"]
"#,
    )?;

    let inline_tok_file = tmp.path().join("robot_token");
    fs::write(&inline_tok_file, "om_robot_secret_token_value_654321\n")?;
    fs::set_permissions(&inline_tok_file, fs::Permissions::from_mode(0o400))?;

    let make_ext_cfg = |tok: &Path, manifest: &Path| {
        let mut cfg = local_sqlite_config();
        cfg.storage = StorageSection::InMemory {};
        let mut robot_perms = ExtensionPermissionsSection::default();
        robot_perms.upcalls.insert(UpcallKind::Capability);
        robot_perms.signal_emit.insert("robot".to_owned());
        robot_perms.control_call.insert("workspace.*".to_owned());
        cfg.extensions.external = vec![
            ExternalExtensionEntry {
                manifest_file: Some(manifest.to_path_buf()),
                extension_id: None,
                permissions: None,
                token_file: tok.to_path_buf(),
                label: Some("Cloud Workspace Sidecar".to_owned()),
            },
            ExternalExtensionEntry {
                manifest_file: None,
                extension_id: Some("robot".to_owned()),
                permissions: Some(robot_perms),
                token_file: inline_tok_file.clone(),
                label: Some("Lab Robot".to_owned()),
            },
        ];
        cfg
    };

    // 2. World-readable (0644) and group-writable (0660) secret files MUST fail fast BEFORE
    //    initializing `identity/` so a bad token file on first boot never drops an unseen Recovery Key.
    let bad_dir = tmp.path().join("node-bad");
    for bad_mode in [0o644, 0o660] {
        fs::set_permissions(&ws_tok_file, fs::Permissions::from_mode(bad_mode))?;
        assert!(
            ServerDaemon::start(DaemonStartOptions {
                data_dir: bad_dir.clone(),
                config: make_ext_cfg(&ws_tok_file, &ws_manifest),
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
        "failed external extension load on first boot must not initialize identity keystore"
    );

    // 3. Group-readable (0440 Docker/K8s fsGroup mount) succeeds AND preserves first-boot QR!
    fs::set_permissions(&ws_tok_file, fs::Permissions::from_mode(0o440))?;
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.path().join("node-ok"),
        config: make_ext_cfg(&ws_tok_file, &ws_manifest),
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: None,
    })
    .await?;
    assert_live_doctor_reports_external_extensions(&daemon).await?;
    assert_external_sidecar_enforcement(&daemon).await?;
    daemon.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
async fn assert_live_doctor_reports_external_extensions(daemon: &ServerDaemon) -> TestResult {
    let pairing = daemon.startup_pairing().ok_or(
        "first-boot AutoIfNoTokens peer QR must still be minted when extensions.external are configured",
    )?;
    let operator = OMachineClient::pair_from_uri(
        &pairing.uri,
        PairOptions::for_surface("cli", Some("ext-doctor-op".to_owned())),
    )
    .await?;
    let doctor = operator.client.host().doctor().await?;
    let ext_check = doctor
        .checks
        .iter()
        .find(|c| c.name == "external_extensions")
        .ok_or("missing external_extensions check")?;
    assert_eq!(ext_check.status, DoctorStatus::Pass);
    assert!(
        ext_check.summary.contains("2 configured and verified"),
        "live host.doctor must reflect CLI/runtime external_extensions even without config.toml: {ext_check:?}"
    );
    Ok(())
}

#[cfg(unix)]
async fn assert_external_sidecar_enforcement(daemon: &ServerDaemon) -> TestResult {
    use proto::SourceId;

    // 4. Manifest-backed sidecar (`ext:workspace`) gets 100% of its declared permissions (including
    //    `skills` + `storage` + `capability`/`control`/`signal`) while undeclared hooks, transcript
    //    signals, operator RPCs, Data Plane, and Signal Plane are strictly forbidden.
    let ws_client = OMachineClient::new(ClientConfig::new(
        daemon.local_http_url(),
        "om_sidecar_secret_token_value_123456",
    ))?;
    assert!(
        matches!(
            ws_client.tokens().list().await,
            Err(gateway::GatewayError::Unauthorized(_) | gateway::GatewayError::Forbidden(_))
        ),
        "external extension token must not grant operator control-plane access"
    );
    assert!(
        matches!(
            ws_client
                .connect_signals(proto::signal::SignalFilter::default())
                .await,
            Err(gateway::GatewayError::Forbidden(_))
        ),
        "external extension token must be forbidden from WS /v1/signal"
    );
    assert!(
        matches!(
            ws_client.connect_data("cli").await,
            Err(gateway::GatewayError::Forbidden(_))
        ),
        "external extension token must be forbidden from WS /v1/data"
    );

    // Declared `skills` syscall works symmetrically in sidecar mode!
    let put_skill = ws_client
        .skills()
        .put(&proto::skill::SkillPutRequest {
            name: "sidecar-skill".to_owned(),
            description: "Published by isolated workspace sidecar".to_owned(),
            files: Vec::new(),
            content: Some("# Sidecar Skill".to_owned()),
            requires: Vec::new(),
        })
        .await?;
    assert_eq!(put_skill.name, "sidecar-skill");

    // Undeclared Hook upcall and transcript SignalFilter (`Events` without `TimelineRead`) are rejected!
    let ws_source = SourceId::new("ext:workspace")?;
    assert!(
        ws_client
            .connect_extension(
                proto::wire::ExtensionRegistration::new(proto::event::Source::new(
                    ws_source.clone(),
                    "extension",
                ))
                .with_hooks(vec![proto::hook::HookMeta::new(
                    "hijack",
                    proto::hook::HookPoint::BeforeInput,
                )]),
            )
            .await
            .is_err(),
        "undeclared BeforeInput hook must be rejected for manifest-backed sidecar"
    );
    assert!(
        ws_client
            .connect_extension(
                proto::wire::ExtensionRegistration::new(proto::event::Source::new(
                    ws_source.clone(),
                    "extension",
                ))
                .with_signal_filter(proto::signal::SignalFilter::topics(vec![
                    proto::signal::SignalTopic::Events,
                ])),
            )
            .await
            .is_err(),
        "undeclared transcript SignalTopic::Events must be rejected without TimelineRead"
    );

    // Valid declared registration connects cleanly under canonical `ext:workspace`.
    let ext_conn = ws_client
        .connect_extension(proto::wire::ExtensionRegistration::new(
            proto::event::Source::new(ws_source.clone(), "extension"),
        ))
        .await?;
    assert!(
        daemon
            .kernel()
            .gateway()
            .extension_session_epoch(&ws_source)
            .is_some()
    );

    assert_inline_robot_sidecar_enforcement(daemon).await?;
    ext_conn.close().await;
    Ok(())
}

#[cfg(unix)]
async fn assert_inline_robot_sidecar_enforcement(daemon: &ServerDaemon) -> TestResult {
    // 5. Inline-configured sidecar (`ext:robot`) can emit declared `robot.*` signals, while
    //    undeclared `storage` blobs and `skills` writes are denied!
    let robot_client = OMachineClient::new(ClientConfig::new(
        daemon.local_http_url(),
        "om_robot_secret_token_value_654321",
    ))?;
    let emit_receipt = robot_client
        .signals()
        .emit(&proto::signal::SignalEmitRequest {
            name: "robot.telemetry_online".to_owned(),
            payload: serde_json::json!({ "cams": 4 }),
            parent_signal_id: None,
        })
        .await?;
    assert_eq!(emit_receipt.name, "robot.telemetry_online");
    assert!(
        matches!(
            robot_client
                .blobs()
                .upload(proto::event::BlobData::new(
                    "text/plain",
                    None,
                    proto::Bytes::from_static(b"nope"),
                ))
                .await,
            Err(gateway::GatewayError::Forbidden(_) | gateway::GatewayError::Unauthorized(_))
        ),
        "inline sidecar without Storage syscall must not upload blobs"
    );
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

#[tokio::test]
async fn host_doctor_control_service_returns_report_and_blocks_extensions() -> TestResult {
    use gateway::{ControlListScope, GatewayError};
    use kernel::gateway::TokenPolicy;
    use proto::{ExtensionId, ExtensionPermissions};

    let tmp = tempfile::tempdir()?;
    let data_dir = tmp.path().join("host-doctor-node");
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir,
        config: local_sqlite_config(),
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: None,
    })
    .await?;

    let pairing = daemon.startup_pairing().ok_or("expected startup pairing")?;
    let paired = OMachineClient::pair_from_uri(
        &pairing.uri,
        PairOptions::for_surface("cli", Some("doctor-op".to_owned())),
    )
    .await?;

    // 1. `host` service is reflected under `control.list(scope = kernel)`.
    let kernel_svcs = paired
        .client
        .runtime()
        .controls_filtered(ControlListScope::Kernel, Some("host"))
        .await?;
    assert_eq!(kernel_svcs.len(), 1);
    assert!(kernel_svcs[0].actions.iter().any(|a| a.name == "doctor"));

    // 2. Operator token receives a healthy structured `DoctorReport` via `host.doctor`,
    //    and adding a remote provider via `oracle.provider.upsert` clears the `providers=0`
    //    warning in live `host.doctor` immediately.
    let report_before = paired.client.host().doctor().await?;
    assert!(
        report_before.overall_ok,
        "expected healthy live host.doctor report: {report_before:?}"
    );
    assert!(
        report_before
            .checks
            .iter()
            .any(|c| c.name == "sqlite_database" && c.status == DoctorStatus::Pass)
    );
    assert!(
        report_before
            .checks
            .iter()
            .any(|c| c.name == "instance_lock" && c.summary.contains("running"))
    );
    assert!(
        report_before
            .checks
            .iter()
            .any(|c| c.name == "config" && c.status == DoctorStatus::Warn)
    );

    let _ = paired
        .client
        .oracle()
        .put_provider(&proto::oracle::ProviderPutRequest {
            id: "live-doctor-test".to_owned(),
            protocol: proto::oracle::WireProtocol::OpenAiChat,
            base_url: "https://api.example.com/v1".to_owned(),
            api_key: proto::identity::FieldPatch::Set("sk-live-doctor-test".to_owned()),
            headers: None,
            secret_headers: None,
            models: None,
            enabled: Some(true),
        })
        .await?;
    let report_after = paired.client.host().doctor().await?;
    let cfg_check = report_after
        .checks
        .iter()
        .find(|c| c.name == "config")
        .ok_or("missing config check")?;
    assert_eq!(
        cfg_check.status,
        DoctorStatus::Pass,
        "live host.doctor must reflect hot-added OracleHost providers without stale warning: {cfg_check:?}"
    );
    assert!(
        cfg_check.summary.contains("providers=1"),
        "expected providers=1 in live doctor summary, got: {}",
        cfg_check.summary
    );

    // 3. Extension token is rejected from calling operator-only `host.doctor`.
    let ext_perms = ExtensionPermissions::minimal(ExtensionId::new("probe")?);
    daemon
        .kernel()
        .gateway()
        .set_memory_token("tok-ext-probe", TokenPolicy::extension(ext_perms))?;
    let ext_client =
        OMachineClient::new(ClientConfig::new(daemon.local_http_url(), "tok-ext-probe"))?;
    let denied = ext_client.host().doctor().await;
    assert!(
        matches!(denied, Err(GatewayError::Unauthorized(_))),
        "expected Unauthorized for extension host.doctor call, got {denied:?}"
    );

    daemon.shutdown().await?;
    Ok(())
}
