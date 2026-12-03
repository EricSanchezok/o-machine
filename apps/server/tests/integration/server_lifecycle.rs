// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full closed-loop lifecycle test against the real `o-machine-server` runtime and `0600` keystore.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use gateway::{CreatePairingRequest, GatewayError, OMachineClient};
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::telemetry::Usage;
use kernel::{CancelToken, SystemClock};
use o_machine_server::{
    RunningServer, SIGNING_KEY_FILE, ServerFileConfig, StartOptions, init_identity, load_identity,
    render_terminal_qr, rotate_offline,
};
use proto::SourceId;
use proto::event::{AssistantTurn, Part};
use proto::identity::{FieldPatch, IdentityProfilePatch};

use crate::TestResult;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-server-test-{prefix}-{}-{seq}",
            std::process::id()
        ));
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
                input_tokens: 10,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 4,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

#[cfg(unix)]
#[test]
fn keystore_enforces_0600_permissions_on_signing_key() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new("perms")?;
    let now = SystemClock::new().now_ms();
    let _ = init_identity(
        &tmp.0,
        now,
        Some("Perm Test".to_owned()),
        None,
        vec!["http://127.0.0.1:8080".to_owned()],
        false,
    )?;

    let key_path = tmp.0.join(SIGNING_KEY_FILE);
    let mode = fs::metadata(&key_path)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "signing.key must be created with 0600");

    // Widening permissions to 0644 causes `load_identity` to refuse booting!
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644))?;
    assert!(
        load_identity(&tmp.0).is_err(),
        "keystore must reject insecurely readable signing.key"
    );

    // Restoring 0600 allows loading cleanly.
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))?;
    let loaded = load_identity(&tmp.0)?;
    assert_eq!(loaded.log.events.len(), 1);
    Ok(())
}

#[tokio::test]
async fn server_closed_loop_bootstrap_device_a_to_b_profile_update_and_offline_rotation()
-> TestResult {
    let tmp = TempDir::new("lifecycle")?;

    // 1. Start headless server on ephemeral port with bootstrap QR ticket.
    let mut running = RunningServer::start(StartOptions {
        data_dir: tmp.0.clone(),
        config: ServerFileConfig::default(),
        bind_override: Some("127.0.0.1:0".to_owned()),
        bootstrap_pair: true,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;

    let original_id = running.machine_id().clone();
    let recovery_key = running
        .take_generated_recovery_key()
        .ok_or("first boot must emit one-time RecoveryKey")?;
    let bootstrap_uri = running
        .bootstrap_pairing()
        .ok_or("bootstrap_pair must produce ticket")?
        .uri
        .clone();

    // Terminal QR renders cleanly with Unicode half-blocks.
    let qr_art = render_terminal_qr(&bootstrap_uri)?;
    assert!(qr_art.lines().count() > 10);

    // 2. Device A (Mac Admin) redeems bootstrap QR ticket -> gets pinned full-plane client.
    let device_a = OMachineClient::pair_from_uri(&bootstrap_uri, Some("Mac".to_owned())).await?;
    assert_eq!(device_a.machine_id, original_id);
    assert!(device_a.allow_control);

    // 3. Device A issues QR ticket for Device B (Phone) -> Device B pairs directly & enforces Data-only.
    let b_ticket = device_a
        .client
        .create_pairing_ticket(&CreatePairingRequest::data_only(SourceId::new(
            "mobile:iphone",
        )?))
        .await?;
    let device_b = OMachineClient::pair_from_uri(&b_ticket.uri, Some("iPhone".to_owned())).await?;
    assert_eq!(device_b.machine_id, original_id);
    assert!(device_b.allow_data);
    assert!(!device_b.allow_control);
    assert!(matches!(
        device_b
            .client
            .control("status", serde_json::json!({}))
            .await,
        Err(GatewayError::Forbidden(_))
    ));

    // 4. Device A updates display_name & handle -> persisted cleanly on graceful shutdown!
    let updated = device_a
        .client
        .update_identity_profile(&IdentityProfilePatch {
            display_name: FieldPatch::Set("Eric's Emily".to_owned()),
            handle: FieldPatch::Set("emily.eric.dev".to_owned()),
            endpoints: None,
        })
        .await?;
    assert_eq!(updated.profile.version, 2);
    running.shutdown().await?;

    // 5. Offline Recovery Key rotation preserves exact MachineId while superseding hot key (`seq = 1`)!
    let rotated = rotate_offline(&tmp.0, &recovery_key, SystemClock::new().now_ms())?;
    assert_eq!(rotated.log.machine_id, original_id);
    assert_eq!(rotated.log.events.len(), 2);

    // 6. Restart server on the same data_dir -> verifies rotated identity & preserved profile live!
    let restarted = RunningServer::start(StartOptions {
        data_dir: tmp.0.clone(),
        config: ServerFileConfig::default(),
        bind_override: Some("127.0.0.1:0".to_owned()),
        bootstrap_pair: true,
        oracle_override: Some(Arc::new(DummyOracle)),
    })
    .await?;
    assert_eq!(restarted.machine_id(), &original_id);
    let uri2 = restarted
        .bootstrap_pairing()
        .ok_or("restarted bootstrap ticket missing")?
        .uri
        .clone();
    let verified_client = OMachineClient::pair_from_uri(&uri2, None).await?;
    let live_snap = verified_client.client.fetch_identity(true).await?;
    assert_eq!(live_snap.machine_id, original_id);
    assert_eq!(live_snap.log.events.len(), 2);
    assert_eq!(
        live_snap.profile.profile.display_name.as_deref(),
        Some("Eric's Emily")
    );
    assert_eq!(
        live_snap.profile.profile.handle.as_deref(),
        Some("emily.eric.dev")
    );

    restarted.shutdown().await?;
    Ok(())
}
