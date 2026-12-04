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
use host::extension::pack_extension_bundle_tar_gz;
use kernel::CancelToken;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, SECRETS_ENV_FILE_NAME, ServerDaemon, StartupPairingPolicy,
};
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, Part, Source};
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

fn build_probe_bundle(bundle_dir: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    fs::create_dir_all(bundle_dir.join("bin"))?;
    let manifest = r#"
schema_version = 1

[extension]
id = "probe"
version = "0.1.0"
name = "Probe Extension"
protocol = "om-ext/0-alpha"

[runtime]
command = "bin/run-probe"

[permissions.upcalls]
capability = true
control = true
control_namespaces = ["probe"]

[permissions.syscalls]
storage = true
prompt = true
secrets = true
"#;
    fs::write(bundle_dir.join("extension.toml"), manifest)?;

    let script = concat!(
        "#!/bin/sh\n",
        "set -eu\n",
        "env > \"$OMACHINE_EXT_DATA_DIR/env.txt\"\n",
        "printf '%s' \"$OMACHINE_EXT_TOKEN\" > \"$OMACHINE_EXT_DATA_DIR/token.txt\"\n",
        "printf '%s' \"$OMACHINE_EXT_ENDPOINT\" > \"$OMACHINE_EXT_DATA_DIR/endpoint.txt\"\n",
        "echo 'probe-booted' >&2\n",
        "trap 'exit 0' TERM INT\n",
        "while true; do sleep 1; done\n",
    );
    let bin_path = bundle_dir.join("bin/run-probe");
    fs::write(&bin_path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o700))?;
    }
    let (_, archive) = pack_extension_bundle_tar_gz(bundle_dir)?;
    Ok(archive)
}

async fn wait_for_file(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    for _ in 0..80 {
        if let Ok(content) = fs::read_to_string(path)
            && !content.is_empty()
        {
            return Ok(content);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!("timed out waiting for '{}'", path.display()).into())
}

#[cfg(unix)]
#[tokio::test]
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

    // Upload and hot-install probe extension without restarting oms.
    let bundle_dir = tmp.0.join("probe-bundle");
    let archive = build_probe_bundle(&bundle_dir)?;
    let blob = admin
        .upload_blob(BlobData::new(
            "application/gzip",
            Some("probe.tar.gz".to_owned()),
            archive,
        ))
        .await?;
    let installed = admin.install_extension(&blob.id, true, false).await?;
    assert_eq!(installed.extension.id, "probe");
    assert!(!installed.replaced);
    assert!(installed.extension.pid.is_some());

    let ext_data_dir = daemon.layout().extensions_dir().join("probe/data");
    let env_dump = wait_for_file(&ext_data_dir.join("env.txt")).await?;
    let ext_token = wait_for_file(&ext_data_dir.join("token.txt")).await?;
    let ext_endpoint = wait_for_file(&ext_data_dir.join("endpoint.txt")).await?;

    assert!(env_dump.contains("OMACHINE_EXT_ID=probe"));
    assert!(env_dump.contains("OMACHINE_EXT_SOURCE_ID=ext:probe"));
    assert!(!env_dump.contains("sk-host-secret-must-not-leak"));
    assert!(!env_dump.contains("OPENAI_API_KEY="));

    verify_ephemeral_token_scope_and_connection(&admin, &ext_endpoint, &ext_token, &daemon).await?;
    verify_lifecycle_and_wipe(&admin, &ext_endpoint, &ext_token, &daemon).await?;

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
async fn verify_ephemeral_token_scope_and_connection(
    admin: &OMachineClient,
    ext_endpoint: &str,
    ext_token: &str,
    daemon: &ServerDaemon,
) -> TestResult {
    let ext_client = OMachineClient::new(ClientConfig::new(ext_endpoint, ext_token))?;
    // Connect via WS /v1/extension using the minted ephemeral token.
    let reg = ExtensionRegistration {
        protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
        source: Source::new(SourceId::new("ext:probe")?, "extension"),
        capability_groups: vec![CapabilityGroup {
            name: "tools".to_owned(),
            exposure: CapabilityExposure::Both,
            claim: None,
            instructions: None,
            entries: vec![CapabilitySpec {
                name: "ping".to_owned(),
                description: "Returns pong".to_owned(),
                params_schema: json!({"type": "object"}),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::default(),
            }],
        }],
        hooks: Vec::new(),
        observe: None,
        control_namespaces: vec!["probe".to_owned()],
    };
    let conn = ext_client.connect_extension(reg).await?;
    let detail = admin.get_extension("probe").await?;
    assert_eq!(detail.summary.state, ExtensionRuntimeState::Running);
    assert!(detail.summary.connected);
    assert_eq!(detail.summary.epoch, Some(1));
    assert!(
        detail
            .stderr_tail
            .iter()
            .any(|l| l.contains("probe-booted"))
    );

    // Allowed Syscalls: state (ext:probe:*), prompt slot (ext:probe:*), secrets (namespace "probe").
    ext_client
        .state_set("ext:probe:cfg", Value::String("v1".to_owned()))
        .await?;
    ext_client
        .put_slot("ext:probe:prompt", "hello from probe")
        .await?;
    ext_client
        .secret_set(Some("probe"), "api_key", "s3cr3t")
        .await?;
    assert!(daemon.layout().secrets_dir().join("probe.json").is_file());

    // Forbidden Syscalls: host ext.*, cross-namespace state, cross-namespace secrets, inference.
    assert!(ext_client.list_extensions().await.is_err());
    assert!(ext_client.state_get("ext:other:cfg").await.is_err());
    assert!(
        ext_client
            .secret_get(Some("other"), "api_key")
            .await
            .is_err()
    );

    drop(conn);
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
    let disabled = admin.disable_extension("probe").await?;
    assert_eq!(disabled.state, ExtensionRuntimeState::Disabled);
    assert!(!disabled.enabled);

    let stale_client = OMachineClient::new(ClientConfig::new(ext_endpoint, first_token))?;
    assert!(
        stale_client.state_get("ext:probe:cfg").await.is_err(),
        "revoked ephemeral token must be rejected immediately"
    );

    // Enable restarts with a new PID; reload rotates PID again.
    let enabled = admin.enable_extension("probe").await?;
    assert!(enabled.enabled);
    assert!(enabled.pid.is_some());
    let reloaded = admin.reload_extension("probe").await?;
    assert!(reloaded.pid.is_some());

    // Remove wipes bundle dir, ext:probe:* state, ext:probe:* slots, and secrets/probe.json.
    let removed = admin.remove_extension("probe").await?;
    assert!(removed.removed);
    assert_eq!(removed.wiped_state_keys, 1);
    assert_eq!(removed.wiped_slots, 1);
    assert_eq!(removed.wiped_secrets, 1);
    assert!(!daemon.layout().extensions_dir().join("probe").exists());
    assert!(!daemon.layout().secrets_dir().join("probe.json").exists());
    assert!(admin.list_extensions().await?.is_empty());
    Ok(())
}
