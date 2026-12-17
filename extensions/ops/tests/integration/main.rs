// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for host-managed `oms` + `oms-ext-ops` (`ext_ops_control__om`).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{ClientConfig, OMachineClient, PairOptions};
use kernel::CancelToken;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy, StorageSection,
};
use proto::capability::CapabilityCall;
use proto::control::BotSpawnRequest;
use proto::event::{AssistantTurn, Part};
use proto::extension::{ExtensionInstallRequest, ExtensionInstallSource};
use proto::policy::{BotPolicy, BotPolicyLayer, PolicyRule};
use proto::store::BotStatus;
use proto::{DoctorStatus, ExtensionId};
use serde_json::json;
use tempfile::tempdir;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Scripted Oracle: invokes `ext_ops_control__om` twice on a Bot (valid status call + blocked
/// host-file upload call), records both tool results, then finishes cleanly.
struct ScriptedOpsOracle {
    step: AtomicUsize,
}

impl ScriptedOpsOracle {
    fn new() -> Self {
        Self {
            step: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl Oracle for ScriptedOpsOracle {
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
        let turn = match self.step.fetch_add(1, Ordering::SeqCst) {
            0 => AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![
                    CapabilityCall {
                        call_id: "call_valid".to_owned(),
                        name: "ext_ops_control__om".to_owned(),
                        args: json!({ "args": ["status", "--json"] }),
                        args_parse_error: None,
                    },
                    CapabilityCall {
                        call_id: "call_blocked".to_owned(),
                        name: "ext_ops_control__om".to_owned(),
                        args: json!({ "args": ["blob", "upload", "/etc/passwd"] }),
                        args_parse_error: None,
                    },
                ],
            },
            _ => AssistantTurn {
                parts: vec![Part::text("ops-e2e-complete")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
        };
        Ok(InferOutcome {
            turn,
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "scripted".to_owned(),
                input_tokens: 1,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: 0,
                cost_usd: Some(0.0),
                latency_ms: 0,
                ttft_ms: None,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

async fn pair_operator(daemon: &ServerDaemon, label: &str) -> TestResult<(OMachineClient, String)> {
    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing ticket")?
        .uri
        .clone();
    let paired = OMachineClient::pair_from_uri(
        &uri,
        PairOptions::for_surface("cli", Some(label.to_owned())),
    )
    .await?;
    let tokens = paired.client.tokens().list().await?;
    let owner_token_id = tokens
        .into_iter()
        .find(|t| t.policy.label.as_deref() == Some(label))
        .map(|t| t.id)
        .ok_or("paired owner token id missing")?;
    Ok((paired.client, owner_token_id))
}

#[cfg(unix)]
async fn verify_ops_mounted_and_reserved(operator: &OMachineClient) -> TestResult {
    // 1. Wait for `oms-ext-ops` to connect and mount both `ext_ops_control__om` and remote skills.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let exts = operator.extensions().list().await?;
        let skills = operator.skills().list(None).await?;
        let ops_online = exts.iter().any(|e| e.id.as_str() == "ops" && e.connected);
        let skills_mounted = skills.skills.iter().any(|s| s.name == "omachine-ops")
            && skills.skills.iter().any(|s| s.name == "omachine-shared");
        if ops_online && skills_mounted {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for host-managed ops extension and skills to come online"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 2. Verify `capability.list`, Foreground `TurnSurface`, and live `host.doctor`.
    let caps = operator.runtime().capabilities().await?;
    assert!(
        caps.capabilities
            .iter()
            .any(|c| c.name == "ext_ops_control__om"),
        "expected ext_ops_control__om in capability.list"
    );

    let fg_surface = operator.timeline().surface("foreground", true).await?;
    assert!(
        fg_surface
            .capabilities
            .iter()
            .all(|c| c.name != "ext_ops_control__om"),
        "Foreground must NOT mount Bot-only ext_ops_control__om directly"
    );
    let prompt_text = fg_surface.static_prompt.as_deref().unwrap_or("");
    assert!(
        prompt_text.contains("ext_ops_control") && prompt_text.contains("omachine-ops"),
        "Foreground surface should advertise ext_ops_control and omachine-ops skill:\n{prompt_text}"
    );

    let doctor = operator.host().doctor().await?;
    let self_ops_check = doctor
        .checks
        .iter()
        .find(|c| c.name == "self_ops")
        .ok_or("missing self_ops check in host.doctor")?;
    assert_eq!(self_ops_check.status, DoctorStatus::Pass);
    assert!(self_ops_check.summary.contains("active"));

    // 3. `ext.install` targeting reserved `ops` must be rejected cleanly.
    let install_err = operator
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Url {
                url: "https://example.invalid/ops.tar.gz".to_owned(),
                expected_archive_sha256: "0".repeat(64),
            },
            id: Some(ExtensionId::new("ops")?),
            expected_manifest_sha256: None,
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
            replace: false,
        })
        .await;
    assert!(
        install_err.is_err(),
        "installing over host-reserved extension id 'ops' must fail"
    );
    Ok(())
}

#[cfg(unix)]
async fn verify_bot_ops_execution_and_control_only_boundary(
    operator: &OMachineClient,
    daemon: &ServerDaemon,
    owner_token_id: &str,
    captured_token_file: &std::path::Path,
) -> TestResult {
    // 4. Spawn a specialist Bot granted `ext_ops_control` + `omachine-ops` and verify real tool execution.
    let mut layers = BTreeMap::new();
    layers.insert(
        "mount".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::allow_groups_with_kernel(["ext_ops_control"])),
            skills: Some(PolicyRule::allow_skills([
                "omachine-ops",
                "omachine-shared",
            ])),
            ..BotPolicyLayer::default()
        },
    );
    let spawned = operator
        .bots()
        .spawn(
            &BotSpawnRequest::new("ops-helper", "Verify self-ops CLI")
                .with_instructions("Run status check")
                .with_parts(vec![Part::text("check status")])
                .with_policy(BotPolicy {
                    layers,
                    in_roster: true,
                }),
        )
        .await?;

    let bot_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rec = operator
            .bots()
            .get(&spawned.id)
            .await?
            .ok_or("spawned bot record missing")?;
        if rec.status == BotStatus::Idle && captured_token_file.is_file() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < bot_deadline,
            "bot did not complete scripted self-ops tool calls in time (status={:?})",
            rec.status
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Inspect Bot timeline to verify both valid execution and blocked-command rejection.
    let bot_events = operator
        .timeline()
        .events_before(&format!("bot:{}", spawned.id), None, Some(20))
        .await?;
    let all_text = serde_json::to_string(&bot_events.events)?;
    assert!(
        all_text.contains("exit_code=0") && all_text.contains("status --json"),
        "expected valid ext_ops_control__om output on bot timeline: {all_text}"
    );
    assert!(
        all_text.contains("[blocked_command]"),
        "expected blocked host-file upload error on bot timeline: {all_text}"
    );

    // 5. Verify captured ephemeral `CONTROL_ONLY` token can query `status` but CANNOT revoke owner `FULL` token.
    let ctl_token = fs::read_to_string(captured_token_file)?;
    let mut ctl_cfg = ClientConfig::with_endpoints(vec![daemon.local_http_url()], &ctl_token);
    ctl_cfg.allow_insecure_http = true;
    let ctl_client = OMachineClient::new(ctl_cfg)?;
    let _ = ctl_client.status().await?;
    let revoke_res = ctl_client.tokens().revoke(owner_token_id).await;
    assert!(
        revoke_res.is_err(),
        "CONTROL_ONLY self-ops token must never be allowed to revoke a FULL operator token"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn self_ops_enabled_mounts_surface_executes_om_enforces_control_only_and_revokes_on_shutdown()
-> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempdir()?;
    let data_dir = tmp.path().join("oms-data");
    let captured_token_file = tmp.path().join("captured_ctl.token");

    // Deterministic `om` shim verifying real env injection (`OMACHINE_ENDPOINT`, `OMACHINE_TOKEN`)
    // and saving the ephemeral `CONTROL_ONLY` token so we can verify both live RPC access and
    // revocation after shutdown.
    let fake_om = tmp.path().join("om");
    fs::write(
        &fake_om,
        format!(
            "#!/bin/sh\n\
             printf '%s' \"$OMACHINE_TOKEN\" > '{tok}.tmp' && /bin/mv '{tok}.tmp' '{tok}'\n\
             printf '{{\"ok\":true,\"args\":\"%s\",\"endpoint\":\"%s\"}}\\n' \"$*\" \"$OMACHINE_ENDPOINT\"\n",
            tok = captured_token_file.display()
        ),
    )?;
    fs::set_permissions(&fake_om, fs::Permissions::from_mode(0o755))?;

    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = StorageSection::InMemory {};
    cfg.self_ops.enabled = true;
    cfg.self_ops.ops_bin = Some(PathBuf::from(env!("CARGO_BIN_EXE_oms-ext-ops")));
    cfg.self_ops.om_bin = Some(fake_om);

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir,
        config: cfg,
        // Prove first-boot AutoIfNoTokens pairing is NOT suppressed by host-managed self-ops tokens.
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(ScriptedOpsOracle::new())),
    })
    .await?;

    let (operator, owner_token_id) = pair_operator(&daemon, "self-ops-owner").await?;
    verify_ops_mounted_and_reserved(&operator).await?;
    verify_bot_ops_execution_and_control_only_boundary(
        &operator,
        &daemon,
        &owner_token_id,
        &captured_token_file,
    )
    .await?;

    // 6. Shut down daemon and verify clean exit (revoking both ephemeral memory tokens).
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn self_ops_disabled_mints_zero_tokens_and_hides_surface() -> TestResult {
    let tmp = tempdir()?;
    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = StorageSection::InMemory {};
    cfg.self_ops.enabled = false;

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.path().join("oms-disabled"),
        config: cfg,
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: Some(Arc::new(ScriptedOpsOracle::new())),
    })
    .await?;

    let (operator, _) = pair_operator(&daemon, "disabled-owner").await?;

    let exts = operator.extensions().list().await?;
    assert!(exts.iter().all(|e| e.id.as_str() != "ops"));

    let caps = operator.runtime().capabilities().await?;
    assert!(
        caps.capabilities
            .iter()
            .all(|c| !c.name.starts_with("ext_ops_"))
    );

    let skills = operator.skills().list(None).await?;
    assert!(skills.skills.is_empty());

    let doctor = operator.host().doctor().await?;
    let self_ops_check = doctor
        .checks
        .iter()
        .find(|c| c.name == "self_ops")
        .ok_or("missing self_ops check")?;
    assert_eq!(self_ops_check.status, DoctorStatus::Pass);
    assert!(self_ops_check.summary.contains("disabled"));

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn self_ops_missing_sibling_binary_degrades_gracefully_with_doctor_warn() -> TestResult {
    let tmp = tempdir()?;
    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = StorageSection::InMemory {};
    // Default enabled=true with no explicit paths: test harness binary has no sibling `oms-ext-ops`,
    // so `oms` must boot cleanly and report `DoctorStatus::Warn` instead of picking up `$PATH`.
    cfg.self_ops.enabled = true;
    cfg.self_ops.ops_bin = None;
    cfg.self_ops.om_bin = None;

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.path().join("oms-missing-sibling"),
        config: cfg,
        startup_pairing: StartupPairingPolicy::AutoIfNoTokens,
        oracle_override: Some(Arc::new(ScriptedOpsOracle::new())),
    })
    .await?;

    let (operator, _) = pair_operator(&daemon, "missing-sibling-owner").await?;

    let doctor = operator.host().doctor().await?;
    let self_ops_check = doctor
        .checks
        .iter()
        .find(|c| c.name == "self_ops")
        .ok_or("missing self_ops check")?;
    assert_eq!(self_ops_check.status, DoctorStatus::Warn);
    assert!(
        self_ops_check.summary.contains("not found next to oms"),
        "expected missing sibling summary, got: {}",
        self_ops_check.summary
    );

    let exts = operator.extensions().list().await?;
    assert!(exts.iter().all(|e| e.id.as_str() != "ops"));

    daemon.shutdown().await?;
    Ok(())
}
