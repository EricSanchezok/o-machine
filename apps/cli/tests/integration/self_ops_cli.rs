// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Real `om` binary verification under the exact stateless `PlaneAccess::CONTROL_ONLY` environment
//! injected by `oms-ext-ops` (`OMACHINE_ENDPOINT`, `OMACHINE_TOKEN`, `OMACHINE_CLI_DIR`,
//! `OMACHINE_NO_UPDATE_CHECK=1`, `NO_COLOR=1`).

use std::sync::Arc;

use async_trait::async_trait;
use kernel::CancelToken;
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use o_machine_server::{
    DaemonConfig, DaemonStartOptions, ServerDaemon, StartupPairingPolicy, StorageSection,
};
use proto::SourceId;
use proto::event::{AssistantTurn, Part};
use sdk::{OMachineClient, PairOptions};
use serde_json::Value;
use tempfile::tempdir;
use tokio::process::Command;

use crate::TestResult;

struct StaticOracle;

#[async_trait]
impl Oracle for StaticOracle {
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
                vendor: "static".to_owned(),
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

#[tokio::test]
async fn real_om_binary_works_with_control_only_token_and_cannot_revoke_full_owner() -> TestResult {
    let tmp = tempdir()?;
    let mut cfg = DaemonConfig::default();
    cfg.server.bind = "127.0.0.1:0".to_owned();
    cfg.storage = StorageSection::InMemory {};
    cfg.self_ops.enabled = false;

    let daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: tmp.path().join("oms-data"),
        config: cfg,
        startup_pairing: StartupPairingPolicy::Always,
        oracle_override: Some(Arc::new(StaticOracle)),
    })
    .await?;

    let uri = daemon
        .startup_pairing()
        .ok_or("missing startup pairing")?
        .uri
        .clone();
    let paired = OMachineClient::pair_from_uri(
        &uri,
        PairOptions::for_surface("cli", Some("human-owner".to_owned())),
    )
    .await?;
    let owner_token_id = paired
        .client
        .tokens()
        .list()
        .await?
        .into_iter()
        .find(|t| t.policy.label.as_deref() == Some("human-owner"))
        .map(|t| t.id)
        .ok_or("missing owner token id")?;

    let ctl_token = "om_selfops_ctl_test_token";
    daemon.kernel().gateway().set_memory_token(
        ctl_token,
        TokenPolicy::control_only(SourceId::new("ops:self")?),
    )?;

    let om_bin = env!("CARGO_BIN_EXE_om");
    let cli_dir = tmp.path().join("isolated-cli");

    let status_out = Command::new(om_bin)
        .args(["status", "--json"])
        .env_clear()
        .env("OMACHINE_ENDPOINT", daemon.local_http_url())
        .env("OMACHINE_TOKEN", ctl_token)
        .env("OMACHINE_CLI_DIR", &cli_dir)
        .env("OMACHINE_NO_UPDATE_CHECK", "1")
        .env("NO_COLOR", "1")
        .output()
        .await?;
    assert!(
        status_out.status.success(),
        "real `om status --json` failed under CONTROL_ONLY token: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&status_out.stdout)?;
    assert!(parsed.get("version").is_some());

    // Attempting to revoke a FULL owner token via real `om token revoke` must fail cleanly.
    // Also verify `OMACHINE_ALLOW_INSECURE_HTTP=true` is accepted by Clap's boolean parser.
    let revoke_out = Command::new(om_bin)
        .args(["token", "revoke", &owner_token_id, "--json"])
        .env_clear()
        .env("OMACHINE_ENDPOINT", daemon.local_http_url())
        .env("OMACHINE_TOKEN", ctl_token)
        .env("OMACHINE_CLI_DIR", &cli_dir)
        .env("OMACHINE_ALLOW_INSECURE_HTTP", "true")
        .env("OMACHINE_NO_UPDATE_CHECK", "1")
        .env("NO_COLOR", "1")
        .output()
        .await?;
    assert!(
        !revoke_out.status.success(),
        "CONTROL_ONLY `om token revoke` must fail against FULL owner token"
    );
    let revoke_err = String::from_utf8_lossy(&revoke_out.stderr);
    assert!(
        !revoke_err.contains("invalid value"),
        "revoke must fail on server authorization, not CLI flag parsing: {revoke_err}"
    );

    daemon.shutdown().await?;
    Ok(())
}
