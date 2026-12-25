// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for `oms` `ExtensionHost`, `FsSecretStore`, environment
//! sandboxing (`env_clear()`), ephemeral least-privilege memory tokens, deterministic wipe on
//! uninstall, and `Weak<Gateway>` drop acyclicity.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{ClientConfig, OMachineClient, PairOptions};
use host::extension::{pack_extension_bundle_tar_gz, read_manifest_with_sha256_from_tar_gz};
use kernel::CancelToken;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, SECRETS_ENV_FILE_NAME, ServerDaemon, StartupPairingPolicy,
    StorageSection,
};
use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, Part, Source};
use proto::extension::{ExtensionInstallRequest, ExtensionInstallSource};
use proto::wire::{EXTENSION_PROTOCOL_VERSION, ExtensionRegistration};
use proto::{ExtensionRuntimeState, SourceId, Value};
use serde_json::json;

use crate::TestResult;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-server-ext-{label}-{}-{id}",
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

struct DummyOracle;

#[async_trait]
impl Oracle for DummyOracle {
    fn model(&self, id: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(id))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("default")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![Part::text("ok")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "dummy".to_owned(),
                input_tokens: 1,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

fn build_test_bundle(
    bundle_dir: &Path,
    id: &str,
    control_namespaces: &[&str],
) -> Result<(Vec<u8>, String), Box<dyn std::error::Error>> {
    build_test_bundle_with_signals(bundle_dir, id, control_namespaces, &[])
}

fn build_test_bundle_with_signals(
    bundle_dir: &Path,
    id: &str,
    control_namespaces: &[&str],
    signal_emit: &[&str],
) -> Result<(Vec<u8>, String), Box<dyn std::error::Error>> {
    fs::create_dir_all(bundle_dir.join("bin"))?;
    let ns_list = control_namespaces
        .iter()
        .map(|ns| format!("\"{ns}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let sig_list = signal_emit
        .iter()
        .map(|ns| format!("\"{ns}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let upcalls = if control_namespaces.is_empty() {
        "[\"capability\"]"
    } else {
        "[\"capability\", \"control\"]"
    };
    let manifest = format!(
        r#"
schema_version = 2

[extension]
package = "omachine/{id}"
version = "0.1.0"
name = "Test Extension {id}"
protocol = "om-ext/1"
api_level = 1

[runtime]
command = "bin/run-probe"

[permissions]
upcalls = {upcalls}
control_provide = [{ns_list}]
signal_emit = [{sig_list}]
syscalls = ["storage", "prompt", "secrets"]
"#
    );
    fs::write(bundle_dir.join("extension.toml"), manifest)?;

    let script = concat!(
        "#!/bin/sh\n",
        "set -eu\n",
        "trap 'exit 0' TERM INT\n",
        "env > \"$OMACHINE_EXT_DATA_DIR/env.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/env.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/env.txt\"\n",
        "printf '%s' \"$OMACHINE_EXT_ENDPOINT\" > \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/endpoint.txt\"\n",
        "printf '%s' \"$OMACHINE_EXT_TOKEN\" > \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/token.txt\"\n",
        "echo 'probe-booted' >&2\n",
        "while true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done\n",
    );
    let bin_path = bundle_dir.join("bin/run-probe");
    fs::write(&bin_path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o700))?;
    }
    let (_, archive) = pack_extension_bundle_tar_gz(bundle_dir)?;
    let (_, manifest_sha256) = read_manifest_with_sha256_from_tar_gz(&archive)?;
    Ok((archive, manifest_sha256))
}

#[cfg(unix)]
struct AutoExtConnector {
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl AutoExtConnector {
    fn spawn(ext_data_dir: PathBuf, reg: ExtensionRegistration) -> Self {
        let task = tokio::spawn(async move {
            let mut last_token = String::new();
            let mut active_conn = None;
            let token_path = ext_data_dir.join("token.txt");
            let endpoint_path = ext_data_dir.join("endpoint.txt");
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
        Self { task }
    }
}

#[cfg(unix)]
impl Drop for AutoExtConnector {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn wait_for_file(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    for _ in 0..600 {
        if let Ok(content) = tokio::fs::read_to_string(path).await
            && !content.is_empty()
        {
            return Ok(content);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err(format!("timed out waiting for '{}'", path.display()).into())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_host_enforces_sandbox_ephemeral_tokens_and_deterministic_wipe() -> TestResult {
    let tmp = TempDir::new("lifecycle")?;
    let data_dir = tmp.0.join("server-data");
    fs::create_dir_all(&data_dir)?;
    // Plant a host LLM secret in secrets.env; ExtensionHost MUST NEVER leak it to extensions.
    let secrets_env = data_dir.join(SECRETS_ENV_FILE_NAME);
    fs::write(
        &secrets_env,
        "OPENAI_API_KEY=sk-host-secret-must-not-leak\n",
    )?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&secrets_env, fs::Permissions::from_mode(0o600))?;
    }

    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = StorageSection::InMemory {};
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: data_dir.clone(),
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;

    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing ticket")?
        .uri
        .clone();
    let paired = OMachineClient::pair_from_uri(
        &uri,
        PairOptions::for_surface("cli", Some("ext-test".to_owned())),
    )
    .await?;
    let admin = paired.client;

    let ext_data_dir = daemon.layout().extensions_dir().join("probe/data");
    let probe_reg =
        ExtensionRegistration::new(Source::new(SourceId::new("ext:probe")?, "extension"))
            .with_capability_groups(vec![CapabilityGroup {
                interface: None,
                name: "tools".to_owned(),
                exposure: AgentExposure::Both,
                claim: None,
                instructions: None,
                entries: vec![CapabilitySpec {
                    name: "ping".to_owned(),
                    description: "Returns pong".to_owned(),
                    params_schema: json!({"type": "object"}),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::default(),
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                }],
                requires: Vec::new(),
            }])
            .with_control_services([proto::ControlServiceSpec::new("probe")]);
    let probe_connector = AutoExtConnector::spawn(ext_data_dir.clone(), probe_reg);

    // Upload and hot-install probe extension without restarting oms, plus verify C1 & namespace guards.
    verify_install_guards_and_install(&admin, &tmp.0, &daemon).await?;

    let env_dump = wait_for_file(&ext_data_dir.join("env.txt")).await?;
    let ext_token = wait_for_file(&ext_data_dir.join("token.txt")).await?;
    let ext_endpoint = wait_for_file(&ext_data_dir.join("endpoint.txt")).await?;

    assert!(env_dump.contains("OMACHINE_EXT_ID=probe"));
    assert!(env_dump.contains("OMACHINE_EXT_SOURCE_ID=ext:probe"));
    assert!(!env_dump.contains("sk-host-secret-must-not-leak"));
    assert!(!env_dump.contains("OPENAI_API_KEY="));

    verify_ephemeral_token_scope_and_connection(&admin, &ext_endpoint, &ext_token, &daemon).await?;
    verify_lifecycle_and_wipe(&admin, &ext_endpoint, &ext_token, &daemon).await?;
    drop(probe_connector);

    // Verify zero Arc reference cycles on daemon shutdown + drop.
    let weak_kernel = Arc::downgrade(daemon.kernel());
    let weak_gateway = Arc::downgrade(daemon.kernel().gateway());
    daemon.shutdown().await?;
    drop(admin);
    assert!(
        weak_kernel.upgrade().is_none(),
        "Kernel leaked after ServerDaemon shutdown"
    );
    assert!(
        weak_gateway.upgrade().is_none(),
        "Gateway leaked after ServerDaemon shutdown"
    );
    Ok(())
}

#[cfg(unix)]
async fn verify_install_guards_and_install(
    admin: &OMachineClient,
    scratch_root: &Path,
    daemon: &ServerDaemon,
) -> TestResult {
    let bundle_dir = scratch_root.join("probe-bundle");
    let (archive, manifest_sha256) = build_test_bundle_with_signals(
        &bundle_dir,
        "probe",
        &["$self", "$self-shared"],
        &["$self", "$self-events"],
    )?;
    let blob = admin
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some("probe.tar.gz".to_owned()),
            archive.clone(),
        ))
        .await?;

    // C1 regression: mismatched expected_manifest_sha256 must be rejected before installation,
    // AND the temporary unpinned upload blob must be cleaned up automatically.
    let mismatch = admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Blob {
                blob_id: blob.id.clone(),
            },
            id: None,
            expected_manifest_sha256: Some("0".repeat(64)),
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
        mismatch.is_err(),
        "ext.install must reject mismatched expected_manifest_sha256"
    );
    assert!(!daemon.layout().extensions_dir().join("probe").exists());
    assert!(
        admin.blobs().head(&blob.id).await.is_err(),
        "temporary unpinned install blob must be deleted even after failed install"
    );

    let blob2 = admin
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some("probe.tar.gz".to_owned()),
            archive,
        ))
        .await?;
    let installed = admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Blob {
                blob_id: blob2.id.clone(),
            },
            id: None,
            expected_manifest_sha256: Some(manifest_sha256),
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
        .await?;
    assert_eq!(installed.extension.id.as_str(), "probe");
    assert!(!installed.replaced);
    assert!(supervised_view(&installed.extension).2.is_some());
    assert!(
        admin.blobs().head(&blob2.id).await.is_err(),
        "temporary unpinned install blob must be deleted after successful install"
    );

    verify_namespace_install_conflicts(admin, scratch_root, daemon).await
}

#[cfg(unix)]
fn supervised_view(
    summary: &proto::ExtensionSummary,
) -> (bool, ExtensionRuntimeState, Option<u32>, u64, &[String]) {
    match &summary.management {
        proto::ExtensionManagement::Supervised {
            enabled,
            state,
            pid,
            config_revision,
            missing_config,
            ..
        } => (
            *enabled,
            *state,
            *pid,
            *config_revision,
            missing_config.as_slice(),
        ),
        other @ proto::ExtensionManagement::External { .. } => {
            panic!("expected Supervised management, got {other:?}")
        }
    }
}

#[cfg(unix)]
async fn verify_namespace_install_conflicts(
    admin: &OMachineClient,
    scratch_root: &Path,
    daemon: &ServerDaemon,
) -> TestResult {
    // Cross-extension control_provide conflict must be rejected at install time.
    let conflict_dir = scratch_root.join("conflict-bundle");
    let (conflict_archive, conflict_sha) =
        build_test_bundle(&conflict_dir, "probe-shared", &["$self"])?;
    let conflict_blob = admin
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some("probe-shared.tar.gz".to_owned()),
            conflict_archive,
        ))
        .await?;
    let conflict_res = admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Blob {
                blob_id: conflict_blob.id,
            },
            id: None,
            expected_manifest_sha256: Some(conflict_sha),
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
        conflict_res.is_err(),
        "ext.install must reject cross-extension control_namespaces conflict"
    );
    assert!(
        !daemon
            .layout()
            .extensions_dir()
            .join("probe-shared")
            .exists()
    );

    // Cross-extension signal_emit conflict must also be rejected at install time.
    let sig_conflict_dir = scratch_root.join("sig-conflict-bundle");
    let (sig_archive, sig_sha) =
        build_test_bundle_with_signals(&sig_conflict_dir, "probe-events", &[], &["$self"])?;
    let sig_blob = admin
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some("probe-events.tar.gz".to_owned()),
            sig_archive,
        ))
        .await?;
    let sig_conflict_res = admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Blob {
                blob_id: sig_blob.id,
            },
            id: None,
            expected_manifest_sha256: Some(sig_sha),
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
        sig_conflict_res.is_err(),
        "ext.install must reject cross-extension signal_emit namespace conflict"
    );
    assert!(
        !daemon
            .layout()
            .extensions_dir()
            .join("probe-events")
            .exists()
    );
    Ok(())
}

#[cfg(unix)]
async fn verify_ephemeral_token_scope_and_connection(
    admin: &OMachineClient,
    ext_endpoint: &str,
    ext_token: &str,
    daemon: &ServerDaemon,
) -> TestResult {
    let ext_client = OMachineClient::new(ClientConfig::new(ext_endpoint, ext_token))?;
    // AutoExtConnector connected WS /v1/extension during install using the minted ephemeral token.
    let detail = admin.extensions().get("probe").await?;
    assert_eq!(
        supervised_view(&detail.summary).1,
        ExtensionRuntimeState::Running
    );
    assert!(detail.summary.connected);
    assert_eq!(detail.summary.epoch, Some(1));
    assert!(
        detail
            .stderr_tail
            .iter()
            .any(|l| l.contains("probe-booted"))
    );

    // Allowed Syscalls with transparent server-side scoping (relative keys/slots -> `ext:probe:*`).
    ext_client
        .state()
        .set("cfg", Value::String("v1".to_owned()))
        .await?;
    assert_eq!(
        ext_client.state().get("cfg").await?,
        Some(Value::String("v1".to_owned()))
    );
    assert_eq!(
        admin.state().get("ext:probe:cfg").await?,
        Some(Value::String("v1".to_owned()))
    );
    ext_client.slots().put("prompt", "hello from probe").await?;
    assert!(
        admin
            .slots()
            .list()
            .await?
            .iter()
            .any(|slot| slot.slot_id == "ext:probe:prompt" && slot.content == "hello from probe")
    );
    ext_client
        .secrets()
        .set(Some("probe"), "api_key", "s3cr3t")
        .await?;
    let vault_path = daemon.layout().secrets_dir().join("probe.vault");
    assert!(vault_path.is_file());
    assert!(
        !String::from_utf8_lossy(&fs::read(&vault_path)?).contains("s3cr3t"),
        "on-disk vault must be encrypted at rest"
    );

    // Isolation & forbidden syscalls: host ext.*, cross-namespace state/secrets, operator ext:* slots.
    admin
        .state()
        .set("ext:other:cfg", Value::String("isolated".to_owned()))
        .await?;
    assert_eq!(ext_client.state().get("ext:other:cfg").await?, None);
    assert!(
        ext_client
            .state()
            .set(" bad", Value::String("x".to_owned()))
            .await
            .is_err()
    );
    assert!(
        admin
            .slots()
            .put("ext:probe:prompt", "operator cannot overwrite ext slot")
            .await
            .is_err()
    );
    // Public read-only directory discovery (`ext.list` / `ext.get`) succeeds for extension tokens
    // while redacting local daemon `stderr_tail`; mutating `ext.*` lifecycle ops remain forbidden.
    let ext_seen = ext_client.extensions().list().await?;
    assert!(
        ext_seen.iter().any(|e| e.id.as_str() == "probe"),
        "extension token must be able to discover peers via ext.list"
    );
    let ext_detail = ext_client.extensions().get("probe").await?;
    assert!(
        ext_detail.stderr_tail.is_empty(),
        "ext.get must redact supervised daemon stderr_tail for extension tokens"
    );
    assert!(ext_client.extensions().disable("probe").await.is_err());
    assert!(ext_client.extensions().reload("probe").await.is_err());
    assert!(
        ext_client
            .secrets()
            .get(Some("other"), "api_key")
            .await
            .is_err()
    );
    Ok(())
}

#[cfg(unix)]
async fn verify_lifecycle_and_wipe(
    admin: &OMachineClient,
    ext_endpoint: &str,
    first_token: &str,
    daemon: &ServerDaemon,
) -> TestResult {
    // Disable stops the process and IMMEDIATELY revokes the first ephemeral token.
    let disabled = admin.extensions().disable("probe").await?;
    let (dis_enabled, dis_state, _, _, _) = supervised_view(&disabled);
    assert_eq!(dis_state, ExtensionRuntimeState::Disabled);
    assert!(!dis_enabled);

    let stale_client = OMachineClient::new(ClientConfig::new(ext_endpoint, first_token))?;
    assert!(
        stale_client.state().get("cfg").await.is_err(),
        "revoked ephemeral token must be rejected immediately"
    );

    // Enable restarts with a new PID & epoch; reload rotates PID & epoch again.
    let enabled = admin.extensions().enable("probe").await?;
    let (en_enabled, _, en_pid, _, _) = supervised_view(&enabled);
    assert!(en_enabled && enabled.connected && enabled.epoch == Some(2));
    assert!(en_pid.is_some());
    let reloaded = admin.extensions().reload("probe").await?;
    assert!(reloaded.connected && reloaded.epoch == Some(3));
    assert!(supervised_view(&reloaded).2.is_some());

    // Remove wipes bundle dir, ext:probe:* state, ext:probe:* slots, and secrets/probe.vault.
    let removed = admin.extensions().remove("probe").await?;
    assert!(removed.removed);
    assert_eq!(removed.wiped_state_keys, 1);
    assert_eq!(removed.wiped_slots, 1);
    assert_eq!(removed.wiped_secrets, 1);
    assert!(!daemon.layout().extensions_dir().join("probe").exists());
    assert!(!daemon.layout().secrets_dir().join("probe.vault").exists());
    let remaining = admin.extensions().list().await?;
    assert!(
        remaining.is_empty(),
        "expected no extensions after remove: {remaining:?}"
    );
    Ok(())
}

#[cfg(unix)]
fn build_worker_bundle(
    bundle_dir: &Path,
    id: &str,
    version: &str,
    with_control_upcall: bool,
    script: &str,
) -> Result<(Vec<u8>, String), Box<dyn std::error::Error>> {
    let _ = fs::remove_dir_all(bundle_dir);
    fs::create_dir_all(bundle_dir.join("bin"))?;
    let upcalls_block = if with_control_upcall {
        "upcalls = [\"control\"]\ncontrol_provide = [\"$self\"]\n".to_owned()
    } else {
        String::new()
    };
    let manifest = format!(
        r#"
schema_version = 2

[extension]
package = "omachine/{id}"
version = "{version}"
name = "Worker {id}"
protocol = "om-ext/1"
api_level = 1

[runtime]
command = "bin/run-worker"

[permissions]
{upcalls_block}syscalls = ["storage"]
"#
    );
    fs::write(bundle_dir.join("extension.toml"), manifest)?;
    let bin_path = bundle_dir.join("bin/run-worker");
    fs::write(&bin_path, script)?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o700))?;
    }
    let (_, archive) = pack_extension_bundle_tar_gz(bundle_dir)?;
    let (_, manifest_sha256) = read_manifest_with_sha256_from_tar_gz(&archive)?;
    Ok((archive, manifest_sha256))
}

#[cfg(unix)]
async fn upload_and_install(
    admin: &OMachineClient,
    archive: Vec<u8>,
    sha: String,
    replace: bool,
) -> gateway::Result<proto::ExtensionInstallResult> {
    let blob = admin
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some("worker.tar.gz".to_owned()),
            archive,
        ))
        .await?;
    admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Blob { blob_id: blob.id },
            id: None,
            expected_manifest_sha256: Some(sha),
            approve_permissions: true,
            allow_unsigned: true,
            allow_downgrade: false,
            allow_missing_deps: false,
            replace_package: false,
            skip_data_snapshot: false,
            force: false,
            key_id: None,
            signature: None,
            enable: true,
            replace,
        })
        .await
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_host_graceful_shutdown_transactional_rollback_and_pinned_blob_preservation()
-> TestResult {
    let tmp = TempDir::new("wave-c1")?;
    let data_dir = tmp.0.join("server-data");
    fs::create_dir_all(&data_dir)?;
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    cfg.storage = StorageSection::InMemory {};
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;

    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing ticket")?
        .uri
        .clone();
    let admin = OMachineClient::pair_from_uri(
        &uri,
        PairOptions::for_surface("cli", Some("wave-c1-test".to_owned())),
    )
    .await?
    .client;

    let worker_reg =
        ExtensionRegistration::new(Source::new(SourceId::new("ext:worker")?, "extension"))
            .with_control_services(["worker"]);
    let worker_connector = AutoExtConnector::spawn(
        daemon.layout().extensions_dir().join("worker/data"),
        worker_reg,
    );
    verify_graceful_term_flush_and_revoke(&admin, &tmp.0, &daemon).await?;
    verify_upgrade_rollback_and_pinned_blob(&admin, &tmp.0, &daemon).await?;
    drop(worker_connector);
    daemon.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
async fn verify_graceful_term_flush_and_revoke(
    admin: &OMachineClient,
    scratch: &Path,
    daemon: &ServerDaemon,
) -> TestResult {
    let v1_script = concat!(
        "#!/bin/sh\n",
        "set -eu\n",
        "sleep_pid=\"\"\n",
        "on_term() {\n",
        "  printf 'term' > \"$OMACHINE_EXT_DATA_DIR/got_term.txt.tmp\"\n",
        "  mv \"$OMACHINE_EXT_DATA_DIR/got_term.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/got_term.txt\"\n",
        "  while [ ! -f \"$OMACHINE_EXT_DATA_DIR/flush_done.txt\" ]; do sleep 0.05; done\n",
        "  [ -n \"$sleep_pid\" ] && kill \"$sleep_pid\" 2>/dev/null || true\n",
        "  exit 0\n",
        "}\n",
        "trap on_term TERM INT\n",
        "printf '%s' \"$OMACHINE_EXT_ENDPOINT\" > \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/endpoint.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/endpoint.txt\"\n",
        "printf '%s' \"$OMACHINE_EXT_TOKEN\" > \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\"\n",
        "mv \"$OMACHINE_EXT_DATA_DIR/token.txt.tmp\" \"$OMACHINE_EXT_DATA_DIR/token.txt\"\n",
        "while true; do sleep 60 >/dev/null 2>&1 & sleep_pid=$!; wait \"$sleep_pid\" || true; done\n",
    );
    let (v1_archive, v1_sha) =
        build_worker_bundle(&scratch.join("v1"), "worker", "0.1.0", true, v1_script)?;
    let inst1 = upload_and_install(admin, v1_archive, v1_sha, false).await?;
    assert_eq!(inst1.extension.version.as_deref(), Some("0.1.0"));
    assert!(supervised_view(&inst1.extension).2.is_some());
    assert!(inst1.extension.connected);

    let ext_data = daemon.layout().extensions_dir().join("worker/data");
    let ext_token = wait_for_file(&ext_data.join("token.txt")).await?;
    let ext_endpoint = wait_for_file(&ext_data.join("endpoint.txt")).await?;

    // SIGTERM arrives BEFORE token revocation, allowing a final `state.set` flush while stopping,
    // then the token is rejected immediately once the process exits.
    let admin_bg = admin.clone();
    let disable_task = tokio::spawn(async move { admin_bg.extensions().disable("worker").await });
    let _ = wait_for_file(&ext_data.join("got_term.txt")).await?;
    let ext_client = OMachineClient::new(ClientConfig::new(&ext_endpoint, &ext_token))?;
    ext_client
        .state()
        .set("graceful_flush", Value::String("persisted".to_owned()))
        .await?;
    fs::write(ext_data.join("flush_done.txt"), b"ok")?;
    let disabled = disable_task.await??;
    assert_eq!(
        supervised_view(&disabled).1,
        ExtensionRuntimeState::Disabled
    );
    assert!(
        ext_client.state().get("graceful_flush").await.is_err(),
        "ephemeral token must be revoked immediately after process exit"
    );
    assert_eq!(
        admin.state().get("ext:worker:graceful_flush").await?,
        Some(Value::String("persisted".to_owned()))
    );

    let reenabled = admin.extensions().enable("worker").await?;
    let (reen_enabled, _, reen_pid, _, _) = supervised_view(&reenabled);
    assert!(reen_enabled && reen_pid.is_some());
    Ok(())
}

#[cfg(unix)]
async fn verify_upgrade_rollback_and_pinned_blob(
    admin: &OMachineClient,
    scratch: &Path,
    daemon: &ServerDaemon,
) -> TestResult {
    // Failed upgrade (v0.2.0-bad exits immediately with code 1) MUST auto-rollback to v0.1.0.
    let bad_script = "#!/bin/sh\necho 'fatal-v2-crash' >&2\nexit 1\n";
    let (bad_archive, bad_sha) = build_worker_bundle(
        &scratch.join("v2-bad"),
        "worker",
        "0.2.0-bad",
        true,
        bad_script,
    )?;
    let bad_res = upload_and_install(admin, bad_archive, bad_sha, true).await;
    let Err(bad_err) = bad_res else {
        return Err(
            format!("broken v0.2.0-bad upgrade must fail and roll back, got {bad_res:?}").into(),
        );
    };
    let msg = bad_err.to_string();
    assert!(
        msg.contains("automatically rolled back to v0.1.0") && msg.contains("fatal-v2-crash"),
        "expected rollback diagnostic with stderr tail, got: {msg}"
    );
    let after_rb = admin.extensions().get("worker").await?;
    assert_eq!(after_rb.summary.version.as_deref(), Some("0.1.0"));
    let (rb_enabled, _, rb_pid, _, _) = supervised_view(&after_rb.summary);
    assert!(rb_enabled && rb_pid.is_some());
    assert_no_temp_extension_dirs(daemon.layout().extensions_dir())?;

    // Healthy upgrade to zero-upcall v0.2.0 using a PINNED blob exercises ZERO_UPCALL_STABILITY_WAIT
    // AND preserves the pinned blob.
    let v2_script = "#!/bin/sh\ntrap 'exit 0' TERM INT\nwhile true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done\n";
    let (v2_archive, v2_sha) =
        build_worker_bundle(&scratch.join("v2-ok"), "worker", "0.2.0", false, v2_script)?;
    let pinned_blob = admin
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some("worker-v2.tar.gz".to_owned()),
            v2_archive,
        ))
        .await?;
    // Pin the uploaded archive blob through the real pin-before-append timeline path.
    admin
        .timeline()
        .submit(&gateway::TimelineSubmitRequest {
            parts: vec![Part::Blob {
                id: pinned_blob.id.clone(),
                mime: "application/gzip".to_owned(),
                name: Some("worker-v2.tar.gz".to_owned()),
            }],
            priority: proto::Priority::Low,
            source_kind: Some("test".to_owned()),
            source_id: None,
            idempotency_key: Some("pin-worker-v2".to_owned()),
            reply_to: None,
            meta: proto::Map::new(),
        })
        .await?;
    let upgraded = admin
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Blob {
                blob_id: pinned_blob.id.clone(),
            },
            id: None,
            expected_manifest_sha256: Some(v2_sha),
            approve_permissions: true,
            allow_unsigned: true,
            allow_downgrade: false,
            allow_missing_deps: false,
            replace_package: false,
            skip_data_snapshot: false,
            force: false,
            key_id: None,
            signature: None,
            enable: true,
            replace: true,
        })
        .await?;
    assert!(upgraded.replaced);
    assert_eq!(upgraded.extension.version.as_deref(), Some("0.2.0"));
    assert!(supervised_view(&upgraded.extension).2.is_some());
    assert!(
        admin.blobs().head(&pinned_blob.id).await?.pinned,
        "pinned blob matching an extension archive must never be deleted by ext.install"
    );
    assert_no_temp_extension_dirs(daemon.layout().extensions_dir())?;
    Ok(())
}

#[cfg(unix)]
fn assert_no_temp_extension_dirs(extensions_root: &Path) -> TestResult {
    for entry in fs::read_dir(extensions_root)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        assert!(
            !name.starts_with(".staging-"),
            "leftover staging dir found: {}",
            path.display()
        );
        if path.is_dir() && !name.starts_with('.') {
            for sub in fs::read_dir(&path)? {
                let sub_path = sub?.path();
                let sub_name = sub_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                assert!(
                    !sub_name.starts_with(".rollback-"),
                    "leftover rollback dir found: {}",
                    sub_path.display()
                );
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn server_secret_vault_uses_env_master_key_without_vault_key_file() -> TestResult {
    use storage::SecretMasterKey;

    let tmp_env = TempDir::new("vault-env-key")?;
    let dir_env = tmp_env.0.join("srv");
    fs::create_dir_all(&dir_env)?;
    let custom_key = SecretMasterKey::generate();
    let secrets_env = dir_env.join(SECRETS_ENV_FILE_NAME);
    fs::write(
        &secrets_env,
        format!(
            "OMACHINE_SECRET_MASTER_KEY={}\n",
            custom_key.to_encoded().as_str()
        ),
    )?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&secrets_env, fs::Permissions::from_mode(0o600))?;
    }
    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    let daemon_env = ServerDaemon::start(DaemonStartOptions {
        data_dir: dir_env,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    assert!(!daemon_env.layout().vault_key_path().exists());
    let paired_env = OMachineClient::pair_from_uri(
        &daemon_env
            .startup_pairing()
            .ok_or("missing env pairing")?
            .uri,
        PairOptions::for_surface("cli", Some("vault-env".to_owned())),
    )
    .await?;
    paired_env
        .client
        .secrets()
        .set(Some("demo"), "k", "from-env-key")
        .await?;
    assert!(
        paired_env
            .client
            .secrets()
            .compare_and_set(Some("demo"), "k", Some("from-env-key"), Some("rotated-env"))
            .await?
    );
    assert_eq!(
        paired_env
            .client
            .secrets()
            .get(Some("demo"), "k")
            .await?
            .as_deref(),
        Some("rotated-env")
    );
    assert!(
        daemon_env
            .layout()
            .secrets_dir()
            .join("demo.vault")
            .is_file()
    );
    daemon_env.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn server_secret_vault_key_survives_offline_identity_rotation() -> TestResult {
    use o_machine_server::{Keystore, ServerLayout};

    let tmp_rot = TempDir::new("vault-rot")?;
    let dir_rot = tmp_rot.0.join("srv");
    let layout_rot = ServerLayout::new(&dir_rot);
    let keystore = Keystore::from_layout(&layout_rot);
    let (_loaded, recovery_key) = keystore.init(
        1_700_000_000_000,
        Some("RotHost".to_owned()),
        None,
        vec![],
        false,
    )?;

    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    let daemon1 = ServerDaemon::start(DaemonStartOptions {
        data_dir: dir_rot.clone(),
        config: cfg.clone(),
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    assert!(daemon1.layout().vault_key_path().is_file());
    let paired1 = OMachineClient::pair_from_uri(
        &daemon1.startup_pairing().ok_or("missing rot pairing")?.uri,
        PairOptions::for_surface("cli", Some("vault-rot".to_owned())),
    )
    .await?;
    paired1
        .client
        .secrets()
        .set(Some("mcp"), "oauth", "survives-rotation")
        .await?;
    daemon1.shutdown().await?;

    // Rotate signing key offline using RecoveryKey, then reboot server and read back secret!
    let _rotated = keystore.rotate_offline(&recovery_key, 1_700_000_005_000)?;
    let daemon2 = ServerDaemon::start(DaemonStartOptions {
        data_dir: dir_rot,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let paired2 = OMachineClient::pair_from_uri(
        &daemon2.startup_pairing().ok_or("missing rot2 pairing")?.uri,
        PairOptions::for_surface("cli", Some("vault-rot2".to_owned())),
    )
    .await?;
    assert_eq!(
        paired2
            .client
            .secrets()
            .get(Some("mcp"), "oauth")
            .await?
            .as_deref(),
        Some("survives-rotation")
    );
    daemon2.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
fn build_configurable_bundle(
    bundle_dir: &Path,
    id: &str,
    version: &str,
    reload_mode: &str,
    with_control: bool,
    include_extra_field: bool,
    token_file: &Path,
) -> Result<(Vec<u8>, String), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    fs::create_dir_all(bundle_dir.join("bin"))?;
    let perms_block = if with_control {
        "upcalls = [\"control\"]\ncontrol_provide = [\"$self\"]".to_owned()
    } else {
        "upcalls = []".to_owned()
    };
    let test_action_line = if with_control {
        "test_action = \"$self.test_config\"\n".to_owned()
    } else {
        String::new()
    };
    let extra = if include_extra_field {
        "\n[[config.fields]]\nkey = \"legacy_tag\"\ntype = \"string\"\n"
    } else {
        ""
    };
    let manifest = format!(
        r#"schema_version = 2

[extension]
package = "omachine/{id}"
version = "{version}"
name = "Image Generator"
protocol = "{EXTENSION_PROTOCOL_VERSION}"
api_level = 1

[runtime]
command = "bin/ext.sh"

[permissions]
{perms_block}

[config]
schema_version = 1
reload = "{reload_mode}"
{test_action_line}
[[config.fields]]
key = "provider"
type = "enum"
title = "Provider"
options = ["openai", "fal", "comfyui"]
default = "fal"
required = true

[[config.fields]]
key = "model"
type = "string"
title = "Default Model"
suggestions = ["flux-2-pro", "gpt-image-1"]
suggestion_source = "oracle_models"
default = "flux-2-pro"
required = true

[[config.fields]]
key = "api_key"
type = "string"
title = "API Key"
secret = true
required = true
visible_when = {{ field = "provider", in = ["openai", "fal"] }}

[[config.fields]]
key = "base_url"
type = "string"
title = "ComfyUI URL"
required = true
visible_when = {{ field = "provider", equals = "comfyui" }}
{extra}"#
    );
    fs::write(bundle_dir.join("extension.toml"), manifest)?;
    let script_path = bundle_dir.join("bin/ext.sh");
    let tf = token_file.display();
    let script = format!(
        "#!/bin/sh\ntrap 'exit 0' TERM INT\nprintf '%s\\n%s\\n' \"$OMACHINE_EXT_ENDPOINT\" \"$OMACHINE_EXT_TOKEN\" > \"{tf}.tmp\" && mv \"{tf}.tmp\" \"{tf}\"\nwhile true; do sleep 60 >/dev/null 2>&1 & wait $! || true; done\n"
    );
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms)?;

    let (_, archive) = pack_extension_bundle_tar_gz(bundle_dir)?;
    let (_, manifest_sha) = read_manifest_with_sha256_from_tar_gz(&archive)?;
    Ok((archive, manifest_sha))
}

#[cfg(unix)]
async fn read_ext_client_from_dump(
    token_file: &Path,
) -> Result<OMachineClient, Box<dyn std::error::Error + Send + Sync>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(raw) = tokio::fs::read_to_string(token_file).await {
            let lines: Vec<&str> = raw.lines().collect();
            if lines.len() >= 2 && !lines[0].is_empty() && !lines[1].is_empty() {
                return Ok(OMachineClient::new(ClientConfig::new(lines[0], lines[1]))?);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("timed out waiting for extension token dump".into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(unix)]
fn spawn_test_ext_connector(
    token_file: &Path,
    img_id: &proto::ExtensionId,
) -> tokio::task::JoinHandle<
    Result<
        (OMachineClient, gateway::ResilientExtensionConnection),
        Box<dyn std::error::Error + Send + Sync>,
    >,
> {
    let tf = token_file.to_path_buf();
    let src_id = img_id.source_id();
    let ns = img_id.to_string();
    tokio::spawn(async move {
        let client = read_ext_client_from_dump(&tf).await?;
        let mut conn = client.connect_extension_resilient(
            ExtensionRegistration::new(Source::new(src_id, "extension"))
                .with_control_services([ns]),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            match tokio::time::timeout_at(deadline, conn.recv()).await {
                Ok(Some(gateway::ExtensionEvent::Registered { .. })) => {
                    return Ok((client, conn));
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    return Err("extension connector closed before registering".into());
                }
                Err(_) => {
                    return Err("timed out waiting for extension connector to register".into());
                }
            }
        }
    })
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declarative_extension_config_lifecycle_vault_hot_reload_and_wipe() -> TestResult {
    use std::collections::{BTreeMap, BTreeSet};

    use proto::signal::{SignalFilter, SignalTopic};
    use proto::{
        ConfigApplyAction, ConfigSuggestionSource, ExtensionConfigPatchRequest, ExtensionId,
    };

    let tmp = TempDir::new("decl-config")?;
    let data_dir = tmp.0.join("srv");
    let scratch = tmp.0.join("scratch");
    let token_file = tmp.0.join("ext-token.txt");
    fs::create_dir_all(&data_dir)?;
    fs::create_dir_all(&scratch)?;

    let mut cfg = DaemonConfig::default();
    "127.0.0.1:0".clone_into(&mut cfg.server.bind);
    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir,
        config: cfg,
        oracle_override: Some(Arc::new(DummyOracle)),
        startup_pairing: StartupPairingPolicy::Always,
    })
    .await?;
    let admin = OMachineClient::pair_from_uri(
        &daemon.startup_pairing().ok_or("missing pairing")?.uri,
        PairOptions::for_surface("cli", Some("cfg-admin".to_owned())),
    )
    .await?
    .client;
    let mut sig_sub = daemon
        .kernel()
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Runtime]));

    // 1. Fresh install with missing required `api_key` enters `NeedsConfig` without spawning.
    let (archive1, sha1) = build_configurable_bundle(
        &scratch.join("v1"),
        "img",
        "0.1.0",
        "hot",
        true,
        true,
        &token_file,
    )?;
    let installed = upload_and_install(&admin, archive1, sha1, false).await?;
    let (_, inst_state, inst_pid, _, inst_missing) = supervised_view(&installed.extension);
    assert_eq!(inst_state, ExtensionRuntimeState::NeedsConfig);
    assert_eq!(inst_pid, None);
    assert_eq!(inst_missing, &["api_key"]);
    assert!(!token_file.exists());

    // 2. `ext.config.get` exposes redacted status, schema, and live `oracle_models`; `self_config` forbidden.
    let view0 = admin.extensions().config_get("img").await?;
    assert_eq!(view0.missing_required, vec!["api_key"]);
    assert!(!view0.secrets["api_key"].is_set);
    assert!(
        view0
            .resolved_sources
            .get(&ConfigSuggestionSource::OracleModels)
            .is_some_and(|m| m.contains(&"default".to_owned()))
    );
    assert!(admin.extensions().self_config().await.is_err());

    // 3. Patching `api_key` + `legacy_tag` writes encrypted `ext.vault` and auto-starts `img`.
    let img_id = ExtensionId::new("img")?;
    let connector = spawn_test_ext_connector(&token_file, &img_id);
    let patched1 = admin
        .extensions()
        .config_patch(&ExtensionConfigPatchRequest {
            id: img_id.clone(),
            set: BTreeMap::from([
                ("api_key".to_owned(), json!("sk-super-secret-1")),
                ("legacy_tag".to_owned(), json!("keep-me")),
            ]),
            unset: BTreeSet::new(),
        })
        .await?;
    assert_eq!(patched1.applied, ConfigApplyAction::Started);
    assert_eq!(patched1.config.revision, 1);
    assert!(patched1.config.secrets["api_key"].is_set);
    let (_, p1_state, p1_pid, _, p1_missing) = supervised_view(&patched1.extension);
    assert_eq!(p1_missing, &[] as &[String]);
    assert_eq!(p1_state, ExtensionRuntimeState::Running);
    let pid1 = p1_pid.ok_or("expected spawned pid")?;
    assert!(daemon.layout().secrets_dir().join("ext.vault").is_file());

    assert_runtime_extensions_signal(&mut sig_sub).await;

    let (ext_client, ext_conn) = connector
        .await?
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    let self_snap1 = ext_client.extensions().self_config().await?;
    assert_eq!(self_snap1.revision, 1);
    assert_eq!(self_snap1.str("model"), Some("flux-2-pro"));
    assert_eq!(self_snap1.secret("api_key"), Some("sk-super-secret-1"));
    assert_eq!(self_snap1.str("base_url"), None);
    assert!(ext_client.extensions().config_get("img").await.is_err());

    verify_hot_reload_and_provider_toggle(&admin, ext_conn, &img_id, pid1, &token_file).await?;
    verify_upgrade_restart_and_wipe(&admin, &img_id, &scratch, &token_file).await?;
    daemon.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
async fn assert_runtime_extensions_signal(sig_sub: &mut kernel::signal::SignalSubscription) {
    use proto::signal::{RuntimeChangeKind, Signal};

    let mut saw_ext_signal = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while let Ok(kernel::signal::SignalRecv::Signal(sig)) =
        tokio::time::timeout_at(deadline, sig_sub.recv()).await
    {
        if matches!(
            *sig,
            Signal::RuntimeChanged {
                kind: RuntimeChangeKind::Extensions
            }
        ) {
            saw_ext_signal = true;
            break;
        }
    }
    assert!(
        saw_ext_signal,
        "expected RuntimeChangeKind::Extensions signal"
    );
}

#[cfg(unix)]
async fn verify_hot_reload_and_provider_toggle(
    admin: &OMachineClient,
    mut ext_conn: gateway::ResilientExtensionConnection,
    img_id: &proto::ExtensionId,
    pid1: u32,
    token_file: &Path,
) -> TestResult {
    use std::collections::{BTreeMap, BTreeSet};

    use proto::{ConfigApplyAction, ExtensionConfigPatchRequest};

    // 5. `ext.config.test` invokes `img.test_config` on the connected session.
    let test_task = {
        let admin = admin.clone();
        tokio::spawn(async move { admin.extensions().config_test("img").await })
    };
    let invoke = tokio::time::timeout(Duration::from_secs(10), ext_conn.recv()).await?;
    let Some(gateway::ExtensionEvent::Frame(frame)) = invoke else {
        return Err(format!("expected ControlInvoke for test_config, got {invoke:?}").into());
    };
    let proto::wire::ExtensionServerFrame::ControlInvoke {
        call_id, action, ..
    } = *frame
    else {
        return Err(format!("expected ControlInvoke for test_config, got {frame:?}").into());
    };
    assert_eq!(action, "test_config");
    ext_conn
        .sender()
        .send_control_result(&call_id, json!({ "ok": true, "message": "fal reachable" }))
        .await?;
    let probe = test_task.await??;
    assert!(probe.ok && probe.message == "fal reachable");

    // 6. Hot patch: PID unchanged, WS receives `ConfigChanged { revision: 2 }`.
    let hot = admin
        .extensions()
        .config_patch(&ExtensionConfigPatchRequest {
            id: img_id.clone(),
            set: BTreeMap::from([("model".to_owned(), json!("gpt-image-2"))]),
            unset: BTreeSet::new(),
        })
        .await?;
    assert_eq!(hot.applied, ConfigApplyAction::HotNotified);
    assert_eq!(supervised_view(&hot.extension).2, Some(pid1));
    let push = tokio::time::timeout(Duration::from_secs(10), ext_conn.recv()).await?;
    assert_eq!(
        push,
        Some(gateway::ExtensionEvent::ConfigChanged { revision: 2 })
    );
    ext_conn.close();

    // 7. Two-step provider switch: Step 1 pauses to `NeedsConfig`, Step 2 auto-starts with hidden api_key preserved.
    let step1 = admin
        .extensions()
        .config_patch(&ExtensionConfigPatchRequest {
            id: img_id.clone(),
            set: BTreeMap::from([("provider".to_owned(), json!("comfyui"))]),
            unset: BTreeSet::new(),
        })
        .await?;
    assert_eq!(step1.applied, ConfigApplyAction::StoppedForConfig);
    let (_, s1_state, _, _, s1_missing) = supervised_view(&step1.extension);
    assert_eq!(s1_state, ExtensionRuntimeState::NeedsConfig);
    assert_eq!(s1_missing, &["base_url"]);
    assert!(step1.config.secrets["api_key"].is_set);

    let _ = fs::remove_file(token_file);
    let connector2 = spawn_test_ext_connector(token_file, img_id);
    let step2 = admin
        .extensions()
        .config_patch(&ExtensionConfigPatchRequest {
            id: img_id.clone(),
            set: BTreeMap::from([("base_url".to_owned(), json!("http://127.0.0.1:8188"))]),
            unset: BTreeSet::new(),
        })
        .await?;
    assert_eq!(step2.applied, ConfigApplyAction::Started);
    let (ext_client2, conn2) = connector2
        .await?
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    let snap_comfy = ext_client2.extensions().self_config().await?;
    assert_eq!(snap_comfy.str("base_url"), Some("http://127.0.0.1:8188"));
    assert_eq!(
        snap_comfy.secret("api_key"),
        None,
        "hidden secret must be omitted from runtime snapshot"
    );
    conn2.close();
    Ok(())
}

#[cfg(unix)]
async fn verify_upgrade_restart_and_wipe(
    admin: &OMachineClient,
    img_id: &proto::ExtensionId,
    scratch: &Path,
    token_file: &Path,
) -> TestResult {
    use std::collections::{BTreeMap, BTreeSet};

    use proto::{ConfigApplyAction, ExtensionConfigPatchRequest};

    // 8. Upgrade to zero-upcall v0.2.0 (`reload = "restart"`, removed `legacy_tag`):
    //    preserves unknown key, restarts PID on patch, allows unsetting legacy key.
    let (archive2, sha2) = build_configurable_bundle(
        &scratch.join("v2"),
        "img",
        "0.2.0",
        "restart",
        false,
        false,
        token_file,
    )?;
    let _upgraded = upload_and_install(admin, archive2, sha2, true).await?;
    let view_v2 = admin.extensions().config_get("img").await?;
    assert_eq!(view_v2.unknown_stored_keys, vec!["legacy_tag"]);
    let pid_before_restart = supervised_view(&admin.extensions().get("img").await?.summary).2;
    let restarted = admin
        .extensions()
        .config_patch(&ExtensionConfigPatchRequest {
            id: img_id.clone(),
            set: BTreeMap::from([("model".to_owned(), json!("sdxl-local"))]),
            unset: BTreeSet::from(["legacy_tag".to_owned()]),
        })
        .await?;
    assert_eq!(restarted.applied, ConfigApplyAction::Restarted);
    assert_ne!(supervised_view(&restarted.extension).2, pid_before_restart);
    assert_eq!(restarted.config.unknown_stored_keys, [] as [String; 0]);

    // 9. Remove deterministically wipes host:ext_config:img AND ext.vault["config:img"].
    let removed = admin.extensions().remove("img").await?;
    assert!(removed.removed && removed.wiped_state_keys >= 1 && removed.wiped_secrets >= 1);
    let (archive3, sha3) = build_configurable_bundle(
        &scratch.join("v3"),
        "img",
        "0.1.0",
        "hot",
        false,
        false,
        token_file,
    )?;
    let reinstalled = upload_and_install(admin, archive3, sha3, false).await?;
    let (_, re_state, _, re_rev, _) = supervised_view(&reinstalled.extension);
    assert_eq!(re_state, ExtensionRuntimeState::NeedsConfig);
    assert_eq!(re_rev, 0);
    assert!(!admin.extensions().config_get("img").await?.secrets["api_key"].is_set);
    Ok(())
}
