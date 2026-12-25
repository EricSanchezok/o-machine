// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use gateway::{ControlActionSpec, ControlServiceSpec};
use kernel::gateway::{ControlContext, ControlNamespace};
use kernel::{KernelError, Result as KernelResult};
use o_machine_homie_core::contract::{
    HomieEvent, OracleDefaultsPatchInput, OracleEffortOverridePatch, OracleModelOverridePatch,
    OracleReasoningEffort,
};
use proto::Value;
use proto::oracle::{ProviderOrigin, ProviderSummary, RouteSummary, RouteTarget, WireProtocol};
use proto::runtime::RuntimeConfigPatch;
use serde_json::json;

use crate::TestResult;
use crate::harness::{HomieTestRig, wait_for_event};

struct MockOracleControl {
    route_reset_called: Arc<AtomicBool>,
}

#[async_trait]
impl ControlNamespace for MockOracleControl {
    async fn handle(
        &self,
        action: &str,
        payload: Value,
        _ctx: ControlContext,
    ) -> KernelResult<Value> {
        match action {
            "provider.list" => Ok(json!({
                "providers": [
                    ProviderSummary {
                        id: "deepseek".to_owned(),
                        protocol: WireProtocol::OpenAiChat,
                        base_url: "https://api.deepseek.com".to_owned(),
                        origin: ProviderOrigin::Managed,
                        overridden: false,
                        enabled: true,
                        has_api_key: true,
                        header_keys: Vec::new(),
                        secret_header_keys: Vec::new(),
                        model_override_count: 0,
                        catalog_model_count: 2,
                    }
                ]
            })),
            "route.list" => Ok(json!({
                "routes": [
                    RouteSummary {
                        alias: "default".to_owned(),
                        targets: vec![RouteTarget::new("deepseek", "deepseek-chat")],
                        origin: ProviderOrigin::Config,
                        overridden: true,
                        enabled: true,
                    }
                ]
            })),
            "route.reset" => {
                self.route_reset_called.store(true, Ordering::SeqCst);
                let alias = payload
                    .get("alias")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_owned();
                Ok(json!({
                    "alias": alias,
                    "cleared_override": true,
                    "route": null,
                }))
            }
            other => Err(KernelError::NotFound(format!("unsupported oracle.{other}"))),
        }
    }
}

fn attach_mock_oracle_control(rig: &HomieTestRig) -> TestResult<Arc<AtomicBool>> {
    let route_reset_called = Arc::new(AtomicBool::new(false));
    let spec = ControlServiceSpec::new("oracle")
        .with_description("Mock Oracle control service")
        .with_actions(vec![
            ControlActionSpec::new("provider.list", "List providers"),
            ControlActionSpec::new("route.list", "List routes"),
            ControlActionSpec::new("route.reset", "Reset route"),
        ]);
    rig.kernel.gateway().register_host_control_service(
        spec,
        Arc::new(MockOracleControl {
            route_reset_called: Arc::clone(&route_reset_called),
        }),
    )?;
    Ok(route_reset_called)
}

#[tokio::test]
async fn oracle_snapshot_patches_defaults_resets_route_and_syncs_on_runtime_signal() -> TestResult {
    let rig = HomieTestRig::start().await?;
    let route_reset_called = attach_mock_oracle_control(&rig)?;
    let (_dir, runtime, mut rx) = rig.pair_fresh_homie("oracle-mac").await?;
    rig.wait_for_signal_subscribed().await?;
    let admin = rig.admin_client()?;

    // 1. Initial snapshot returns live kernel defaults, providers, routes, and exposed models.
    let initial = runtime.oracle_snapshot().await?;
    assert_eq!(initial.defaults.default_model, "foreground");
    assert_eq!(initial.defaults.bot_model.as_deref(), Some("foreground"));
    assert_eq!(initial.providers.len(), 1);
    assert_eq!(initial.providers[0].id, "deepseek");
    assert_eq!(initial.routes.len(), 1);
    assert_eq!(initial.routes[0].alias, "default");
    assert_eq!(initial.models.len(), 2);
    assert_eq!(initial.models[0].provider, "test-vendor");
    assert_eq!(initial.models[0].model, "foreground");

    // 2. Patch all 4 default slots + independent per-slot reasoning effort (ADR 0031).
    let patched = runtime
        .oracle_patch_defaults(&OracleDefaultsPatchInput {
            default_model: Some("test-vendor/foreground".to_owned()),
            default_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Medium),
            bot_model: OracleModelOverridePatch::Set("default".to_owned()),
            bot_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Low),
            utility_model: OracleModelOverridePatch::Set("test-vendor/fast".to_owned()),
            utility_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Off),
            arbiter_model: OracleModelOverridePatch::Set("test-vendor/foreground".to_owned()),
            arbiter_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Low),
        })
        .await?;
    assert_eq!(patched.defaults.default_model, "test-vendor/foreground");
    assert_eq!(
        patched.defaults.default_reasoning_effort,
        Some(OracleReasoningEffort::Medium)
    );
    assert_eq!(patched.defaults.bot_model.as_deref(), Some("default"));
    assert_eq!(
        patched.defaults.bot_reasoning_effort,
        Some(OracleReasoningEffort::Low)
    );
    assert_eq!(
        patched.defaults.utility_model.as_deref(),
        Some("test-vendor/fast")
    );
    assert_eq!(
        patched.defaults.utility_reasoning_effort,
        Some(OracleReasoningEffort::Off)
    );
    assert_eq!(
        patched.defaults.arbiter_model.as_deref(),
        Some("test-vendor/foreground")
    );
    assert_eq!(
        patched.defaults.arbiter_reasoning_effort,
        Some(OracleReasoningEffort::Low)
    );

    // 3. Clear optional slot models & reasoning effort overrides back to inherit/default.
    let cleared = runtime
        .oracle_patch_defaults(&OracleDefaultsPatchInput {
            bot_model: OracleModelOverridePatch::Clear,
            utility_model: OracleModelOverridePatch::Clear,
            arbiter_model: OracleModelOverridePatch::Clear,
            default_reasoning_effort: OracleEffortOverridePatch::Clear,
            bot_reasoning_effort: OracleEffortOverridePatch::Clear,
            utility_reasoning_effort: OracleEffortOverridePatch::Clear,
            arbiter_reasoning_effort: OracleEffortOverridePatch::Clear,
            ..OracleDefaultsPatchInput::default()
        })
        .await?;
    assert_eq!(cleared.defaults.bot_model, None);
    assert_eq!(cleared.defaults.utility_model, None);
    assert_eq!(cleared.defaults.arbiter_model, None);
    assert_eq!(cleared.defaults.default_reasoning_effort, None);
    assert_eq!(cleared.defaults.bot_reasoning_effort, None);
    assert_eq!(cleared.defaults.utility_reasoning_effort, None);
    assert_eq!(cleared.defaults.arbiter_reasoning_effort, None);

    // 4. Route reset forwards cleanly to `oracle.route.reset`.
    let _ = runtime.oracle_reset_route("default").await?;
    assert!(route_reset_called.load(Ordering::SeqCst));

    // 5. External config.patch emits Signal::RuntimeChanged(Config) -> HomieEvent::OracleChanged.
    let _ = admin
        .config()
        .patch(&RuntimeConfigPatch {
            default_model: Some("default".to_owned()),
            ..RuntimeConfigPatch::default()
        })
        .await?;
    wait_for_event(&mut rx, "OracleChanged after external config.patch", |ev| {
        matches!(
            ev,
            HomieEvent::OracleChanged(snap) if snap.defaults.default_model == "default"
        )
    })
    .await?;

    runtime.shutdown().await;
    Ok(())
}
