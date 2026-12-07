// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for `inference.generate 2.0`: model allowlists, `max_output_tokens`,
//! per-extension concurrency/RPM/TPM/daily budget guardrails (with `Telemetry` cold-start seeding),
//! and end-to-end cancellation propagation (request cancel, token revoke, extension session disconnect).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, BotStore, EventStore, SecretStore, StateStore};
use kernel::telemetry::{Telemetry, TelemetryEntry, Usage};
use kernel::{CancelToken, Clock, Kernel, KernelConfig, KernelDeps, ManualClock};
use proto::event::{AssistantTurn, Part, Source};
use proto::runtime::ExtensionInferenceGuardrails;
use proto::wire::{ControlRequest, ExtensionRegistration};
use proto::{ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, TestBlobStore, TestBotStore, TestEventStore, TestHarness, TestSecretStore,
    TestStateStore, TestTelemetry, text_turn,
};

fn ext_infer_policy(id: &str, models: &[&str]) -> kernel::Result<TokenPolicy> {
    let mut perms = ExtensionPermissions::minimal(ExtensionId::new(id)?);
    perms.upcalls.insert(UpcallKind::Control);
    perms.control_provide.insert(id.to_owned());
    perms.syscalls.insert(SyscallScope::Inference);
    for m in models {
        perms.inference_models.insert((*m).to_owned());
    }
    Ok(TokenPolicy::extension(perms))
}

async fn call_infer(
    gw: &kernel::gateway::Gateway,
    token: &str,
    payload: proto::Value,
    cancel: &CancelToken,
) -> proto::wire::ControlResponse {
    gw.handle_control(
        token,
        ControlRequest {
            op: "inference.generate".to_owned(),
            payload,
            parent_call_id: None,
            parent_signal_id: None,
        },
        cancel,
    )
    .await
}

struct BlockingCancelOracle {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    saw_cancel: Arc<AtomicBool>,
    last_max_tokens: Arc<AtomicUsize>,
}

#[async_trait]
impl Oracle for BlockingCancelOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("utility")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        self.last_max_tokens.store(
            usize::try_from(req.max_tokens.unwrap_or(0)).unwrap_or(0),
            Ordering::SeqCst,
        );
        self.entered.notify_waiters();
        let finish_reason = tokio::select! {
            () = cancel.cancelled() => {
                self.saw_cancel.store(true, Ordering::SeqCst);
                FinishReason::Cancelled
            }
            () = self.release.notified() => FinishReason::Stop,
        };
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![Part::text("partial")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "blocking".to_owned(),
                input_tokens: 10,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 5,
                reasoning_tokens: 0,
                cost_usd: Some(0.01),
                ttft_ms: None,
                latency_ms: 5,
            },
            finish_reason,
        })
    }
}

fn build_blocking_kernel(
    guardrails: ExtensionInferenceGuardrails,
    oracle: Arc<BlockingCancelOracle>,
) -> (Arc<Kernel>, Arc<ManualClock>, Arc<TestTelemetry>) {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
    let events = Arc::new(TestEventStore::new(
        Arc::clone(&blobs),
        Arc::clone(&clock) as Arc<dyn Clock>,
    ));
    let telemetry = Arc::new(TestTelemetry::default());
    let cfg = KernelConfig {
        default_model: "foreground".to_owned(),
        utility_model: Some("utility".to_owned()),
        extension_inference: guardrails,
        ..KernelConfig::default()
    };
    let kernel = Arc::new(Kernel::with_clock(
        cfg,
        Arc::clone(&clock) as Arc<dyn Clock>,
        KernelDeps {
            events: events as Arc<dyn EventStore>,
            bots: Arc::new(TestBotStore::default()) as Arc<dyn BotStore>,
            state: Arc::new(TestStateStore::default()) as Arc<dyn StateStore>,
            blobs: blobs as Arc<dyn BlobStore>,
            secrets: Some(Arc::new(TestSecretStore::default()) as Arc<dyn SecretStore>),
            oracle: oracle as Arc<dyn Oracle>,
            telemetry: Arc::clone(&telemetry) as Arc<dyn Telemetry>,
        },
    ));
    (kernel, clock, telemetry)
}

#[tokio::test]
async fn inference_generate_enforces_model_allowlist_and_max_output_tokens() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.extension_inference = ExtensionInferenceGuardrails {
        max_output_tokens: 512,
        ..ExtensionInferenceGuardrails::default()
    };
    let h = TestHarness::with_config(cfg);
    let gw = h.kernel.gateway();
    let no_cancel = CancelToken::new();

    gw.set_memory_token("tok-any-model", ext_infer_policy("mem", &[])?)?;
    gw.set_memory_token(
        "tok-restricted",
        ext_infer_policy("planner", &["foreground"])?,
    )?;
    gw.set_memory_token(
        "tok-admin",
        TokenPolicy::control_only(SourceId::new("ctl:a")?),
    )?;

    // Empty `inference_models` defaults omitted `model` to `utility_model` and allows any model.
    h.oracle
        .push_step("utility", ScriptedStep::turn(text_turn("ok-util")));
    let ok_util = call_infer(gw, "tok-any-model", json!({ "prompt": "hi" }), &no_cancel).await;
    assert!(ok_util.ok, "unexpected error: {}", ok_util.payload);

    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ok-fg")));
    let ok_any_fg = call_infer(
        gw,
        "tok-any-model",
        json!({ "prompt": "hi", "model": "foreground" }),
        &no_cancel,
    )
    .await;
    assert!(ok_any_fg.ok, "unexpected error: {}", ok_any_fg.payload);

    // Explicit `inference_models = ["foreground"]` restricts to `foreground` only.
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("planned")));
    let ok_fg = call_infer(
        gw,
        "tok-restricted",
        json!({ "prompt": "plan", "model": "foreground" }),
        &no_cancel,
    )
    .await;
    assert!(ok_fg.ok, "unexpected error: {}", ok_fg.payload);

    let denied_bot = call_infer(
        gw,
        "tok-restricted",
        json!({ "prompt": "x", "model": "bot" }),
        &no_cancel,
    )
    .await;
    assert!(!denied_bot.ok && denied_bot.payload["code"] == "unauthorized");

    let denied_util = call_infer(gw, "tok-restricted", json!({ "prompt": "x" }), &no_cancel).await;
    assert!(!denied_util.ok && denied_util.payload["code"] == "unauthorized");

    // Full operator tokens remain unrestricted.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("admin-ok")));
    let ok_admin = call_infer(
        gw,
        "tok-admin",
        json!({ "prompt": "x", "model": "bot", "max_tokens": 9999 }),
        &no_cancel,
    )
    .await;
    assert!(ok_admin.ok);

    // Oversized `max_tokens` rejected when `max_output_tokens > 0`; zero defaults allow any size.
    let too_large = call_infer(
        gw,
        "tok-any-model",
        json!({ "prompt": "x", "max_tokens": 513 }),
        &no_cancel,
    )
    .await;
    assert!(!too_large.ok && too_large.payload["code"] == "guardrail_exceeded");

    // Default `ExtensionInferenceGuardrails::default()` sets max_output_tokens/RPM/TPM to 0 (unlimited).
    let default_h = TestHarness::new();
    let default_gw = default_h.kernel.gateway();
    default_gw.set_memory_token("tok-default", ext_infer_policy("mem", &[])?)?;
    default_h
        .oracle
        .push_step("utility", ScriptedStep::turn(text_turn("large-ok")));
    let unlimited_ok = call_infer(
        default_gw,
        "tok-default",
        json!({ "prompt": "x", "max_tokens": 32_768 }),
        &no_cancel,
    )
    .await;
    assert!(
        unlimited_ok.ok,
        "expected default unlimited max_output_tokens to permit 32768: {}",
        unlimited_ok.payload
    );
    Ok(())
}

#[tokio::test]
async fn inference_generate_enforces_rpm_tpm_and_daily_budget_with_cold_start_seeding() -> TestResult
{
    let mut cfg = TestHarness::default_config();
    cfg.extension_inference = ExtensionInferenceGuardrails {
        max_output_tokens: 4096,
        max_concurrency: 4,
        max_requests_per_minute: 2,
        max_tokens_per_minute: 100,
        max_daily_tokens: Some(150),
        max_daily_cost_usd: None,
    };
    let h = TestHarness::with_config(cfg);
    let gw = h.kernel.gateway();
    let no_cancel = CancelToken::new();
    gw.set_memory_token("tok-mem", ext_infer_policy("mem", &[])?)?;

    // Seed prior usage in Telemetry for BOTH `ext:mem` (80 tokens) and `ext:memory` (500 tokens).
    // Exact caller matching MUST ignore `ext:memory` when seeding `ext:mem`.
    let now_ms = h.clock.now_ms();
    h.telemetry.record(TelemetryEntry::Usage {
        caller: "ext:mem".to_owned(),
        usage: Usage {
            model: "utility".to_owned(),
            vendor: "test".to_owned(),
            input_tokens: 50,
            cached_read_tokens: 0,
            cached_write_tokens: 0,
            output_tokens: 30,
            reasoning_tokens: 0,
            cost_usd: Some(0.02),
            ttft_ms: None,
            latency_ms: 1,
        },
        created_at: now_ms - 1_000,
    });
    h.telemetry.record(TelemetryEntry::Usage {
        caller: "ext:memory".to_owned(),
        usage: Usage {
            model: "utility".to_owned(),
            vendor: "test".to_owned(),
            input_tokens: 500,
            cached_read_tokens: 0,
            cached_write_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: Some(5.0),
            ttft_ms: None,
            latency_ms: 1,
        },
        created_at: now_ms - 1_000,
    });

    // Call 1 (usage = 60 tokens -> daily = 140 < 150) succeeds.
    h.oracle.push_step(
        "utility",
        ScriptedStep::Immediate {
            text_chunks: Vec::new(),
            turn: text_turn("a"),
            input_tokens: 40,
            output_tokens: 20,
        },
    );
    let r1 = call_infer(gw, "tok-mem", json!({ "prompt": "1" }), &no_cancel).await;
    assert!(r1.ok, "call 1 failed: {}", r1.payload);

    // Call 2 (usage = 20 tokens -> daily = 160 >= 150) succeeds, then RPM=2 is reached.
    h.oracle.push_step(
        "utility",
        ScriptedStep::Immediate {
            text_chunks: Vec::new(),
            turn: text_turn("b"),
            input_tokens: 10,
            output_tokens: 10,
        },
    );
    let r2 = call_infer(gw, "tok-mem", json!({ "prompt": "2" }), &no_cancel).await;
    assert!(r2.ok, "call 2 failed: {}", r2.payload);

    // Call 3 within 60s trips RPM limit.
    let r3 = call_infer(gw, "tok-mem", json!({ "prompt": "3" }), &no_cancel).await;
    assert!(!r3.ok && r3.payload["code"] == "guardrail_exceeded");
    assert!(
        r3.payload["error"]
            .as_str()
            .unwrap_or("")
            .contains("requests/min")
    );

    // Advance clock 61s: RPM/TPM window clears, but 24h daily token budget (160 >= 150) still blocks!
    h.clock.advance_ms(61_000);
    let r4 = call_infer(gw, "tok-mem", json!({ "prompt": "4" }), &no_cancel).await;
    assert!(!r4.ok && r4.payload["code"] == "guardrail_exceeded");
    assert!(
        r4.payload["error"]
            .as_str()
            .unwrap_or("")
            .contains("24h token budget")
    );

    // Advance clock > 24h: rolling 24h window clears -> call succeeds again!
    h.clock.advance_ms(25 * 3_600_000);
    h.oracle.push_step(
        "utility",
        ScriptedStep::Immediate {
            text_chunks: Vec::new(),
            turn: text_turn("fresh"),
            input_tokens: 5,
            output_tokens: 5,
        },
    );
    let r5 = call_infer(gw, "tok-mem", json!({ "prompt": "5" }), &no_cancel).await;
    assert!(r5.ok, "call 5 after 24h failed: {}", r5.payload);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inference_generate_propagates_request_token_and_session_cancellation_and_concurrency()
-> TestResult {
    let oracle = Arc::new(BlockingCancelOracle {
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
        saw_cancel: Arc::new(AtomicBool::new(false)),
        last_max_tokens: Arc::new(AtomicUsize::new(0)),
    });
    let guardrails = ExtensionInferenceGuardrails {
        max_output_tokens: 777,
        max_concurrency: 1,
        ..ExtensionInferenceGuardrails::default()
    };
    let (kernel, _clock, _telemetry) = build_blocking_kernel(guardrails, Arc::clone(&oracle));
    let gw = kernel.gateway();
    gw.set_memory_token("tok-1", ext_infer_policy("worker", &[])?)?;

    // 1. Request CancelToken cancels in-flight call AND concurrency cap blocks 2nd concurrent call.
    let req_cancel = CancelToken::new();
    let gw_bg = Arc::clone(gw);
    let cancel_bg = req_cancel.clone();
    let entered_fut = oracle.entered.notified();
    let task1 = tokio::spawn(async move {
        call_infer(&gw_bg, "tok-1", json!({ "prompt": "slow" }), &cancel_bg).await
    });
    entered_fut.await;
    assert_eq!(oracle.last_max_tokens.load(Ordering::SeqCst), 777);

    let concurrent = call_infer(gw, "tok-1", json!({ "prompt": "dup" }), &CancelToken::new()).await;
    assert!(!concurrent.ok && concurrent.payload["code"] == "guardrail_exceeded");

    req_cancel.cancel();
    let res1 = task1.await?;
    assert!(!res1.ok && res1.payload["code"] == "cancelled");
    assert!(oracle.saw_cancel.load(Ordering::SeqCst));

    // 2. Bearer token revocation cancels in-flight call immediately.
    oracle.saw_cancel.store(false, Ordering::SeqCst);
    let gw_bg2 = Arc::clone(gw);
    let entered_fut2 = oracle.entered.notified();
    let task2 = tokio::spawn(async move {
        call_infer(
            &gw_bg2,
            "tok-1",
            json!({ "prompt": "revoke-me" }),
            &CancelToken::new(),
        )
        .await
    });
    entered_fut2.await;
    assert!(gw.revoke_memory_token("tok-1"));
    let res2 = task2.await?;
    assert!(!res2.ok && res2.payload["code"] == "cancelled");
    assert!(oracle.saw_cancel.load(Ordering::SeqCst));

    // 3. Extension session disconnect cancels in-flight call immediately.
    oracle.saw_cancel.store(false, Ordering::SeqCst);
    gw.set_memory_token("tok-2", ext_infer_policy("worker", &[])?)?;
    let (session, _rx, _obs) = gw
        .connect_extension(
            "tok-2",
            ExtensionRegistration::new(Source::new(SourceId::new("ext:worker")?, "extension")),
        )
        .await?;
    let gw_bg3 = Arc::clone(gw);
    let entered_fut3 = oracle.entered.notified();
    let task3 = tokio::spawn(async move {
        call_infer(
            &gw_bg3,
            "tok-2",
            json!({ "prompt": "disconnect-me" }),
            &CancelToken::new(),
        )
        .await
    });
    entered_fut3.await;
    session.disconnect();
    let res3 = task3.await?;
    assert!(!res3.ok && res3.payload["code"] == "cancelled");
    assert!(oracle.saw_cancel.load(Ordering::SeqCst));
    Ok(())
}
