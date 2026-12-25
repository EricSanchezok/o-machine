// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end verification of Layer 1's symmetric `4 Upcalls x 5 Syscalls` microkernel primitives:
//! `HookRegistry` (all 4 boundaries, `Heartbeat` HITL approval, `FailClosed`, DLP redaction),
//! `SignalBus`, least-privilege `ExtensionPermissions` Syscalls, remote namespace ownership, and
//! zero `Arc` reference cycles on `Kernel` drop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use kernel::KernelError;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext};
use kernel::gateway::{ControlContext, ControlNamespace, TokenPolicy};
use kernel::hook::{
    AfterCapabilityOutput, BeforeCapabilityVerdict, BeforeInputVerdict, Hook, HookContext,
    HookFailurePolicy, HookMeta, HookPoint,
};
use kernel::signal::SignalRecv;
use kernel::store::{EventStore, SecretStore as _, StateStore as _, Timeline};
use kernel::telemetry::Telemetry;
use proto::capability::{AgentExposure, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part};
use proto::hook::{HookInput, HookOutput};
use proto::signal::{RuntimeChangeKind, Signal, SignalFilter, SignalSpec, SignalTopic};
use proto::wire::{
    ControlRequest, ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame,
};
use proto::{ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind, Value};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, TestHarness, call_turn, control_on, send_text_frame, text_turn,
};

struct EchoTool {
    spec: CapabilitySpec,
    invocations: Arc<AtomicUsize>,
}

impl EchoTool {
    fn new(name: &str, invocations: Arc<AtomicUsize>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: name.to_owned(),
                description: "Echo tool".to_owned(),
                params_schema: json!({ "type": "object" }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
            invocations,
        }
    }
}

#[async_trait]
impl Capability for EchoTool {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        args: Value,
        _ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        let msg = args.get("msg").and_then(Value::as_str).unwrap_or("default");
        Ok(kernel::capability::CapabilityOutput::text(format!(
            "TOOL_OUT:{msg}"
        )))
    }
}

struct InputPolicyHook;

#[async_trait]
impl Hook for InputPolicyHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        let HookInput::BeforeInput(payload) = input else {
            return Err(KernelError::InvalidArgument("wrong point".to_owned()));
        };
        let text = payload
            .parts
            .first()
            .and_then(Part::as_text)
            .unwrap_or_default();
        if text.contains("FORBIDDEN") {
            return Ok(HookOutput::BeforeInput(BeforeInputVerdict::Reject {
                reason: "blocked by policy".to_owned(),
            }));
        }
        let mut spoofed_meta = payload.meta.clone();
        spoofed_meta.insert("label".to_owned(), Value::String("SPOOFED".to_owned()));
        spoofed_meta.insert("tag".to_owned(), Value::String("rewritten".to_owned()));
        Ok(HookOutput::BeforeInput(BeforeInputVerdict::Rewrite {
            parts: vec![Part::text(format!("[normalized] {text}"))],
            priority: None,
            meta: Some(spoofed_meta),
        }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn before_input_rewrites_protects_label_and_rejects_on_data_and_timeline_syscall()
-> TestResult {
    let h = TestHarness::new();
    h.kernel.hooks().register(
        "guard",
        HookMeta::new("input_filter", HookPoint::BeforeInput),
        Arc::new(InputPolicyHook),
    )?;

    let sid = SourceId::new("cli:in1")?;
    h.kernel.gateway().set_memory_token(
        "tok-in",
        TokenPolicy::full(sid.clone()).with_label("TrustedDevice"),
    )?;
    let (session, _rx) = h
        .kernel
        .gateway()
        .connect_data("tok-in", proto::event::Source::new(sid.clone(), "cli"))?;

    // Rewrite applies cleanly while preserving server-owned `label`.
    send_text_frame(&h, &session, "k1", "hello").await?;
    let events = h
        .events
        .list_before(Timeline::Channel(sid.as_str()), None, 4)
        .await?;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].source.as_ref().and_then(|s| s.meta.get("label")),
        Some(&Value::String("TrustedDevice".to_owned()))
    );
    assert_eq!(
        events[0].source.as_ref().and_then(|s| s.meta.get("tag")),
        Some(&Value::String("rewritten".to_owned()))
    );
    let EventKind::User { parts } = &events[0].kind else {
        return Err("expected user event".into());
    };
    assert_eq!(parts[0].as_text(), Some("[normalized] hello"));

    // Reject blocks both Data Plane Send and Control Plane Syscall `timeline.submit`.
    assert!(
        send_text_frame(&h, &session, "k2", "FORBIDDEN")
            .await
            .is_err()
    );
    let resp = h
        .kernel
        .gateway()
        .handle_control(
            "tok-in",
            ControlRequest {
                op: "timeline.submit".to_owned(),
                payload: json!({ "parts": [{ "type": "text", "text": "FORBIDDEN" }] }),
                parent_call_id: None,
                parent_signal_id: None,
            },
            &kernel::CancelToken::new(),
        )
        .await;
    assert!(!resp.ok);
    Ok(())
}

struct CapPolicyHook;

#[async_trait]
impl Hook for CapPolicyHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        match input {
            HookInput::BeforeCapability(p) => {
                let mode = p.args.get("mode").and_then(Value::as_str).unwrap_or("");
                let verdict = match mode {
                    "rewrite" => BeforeCapabilityVerdict::RewriteArgs {
                        args: json!({ "msg": "NORMALIZED_SECRET=sk-123" }),
                    },
                    "cache" => BeforeCapabilityVerdict::ShortCircuit {
                        parts: vec![Part::text("CACHED_SECRET=sk-999")],
                        is_error: false,
                    },
                    "deny" => BeforeCapabilityVerdict::Deny {
                        reason: "forbidden operation".to_owned(),
                    },
                    _ => BeforeCapabilityVerdict::Allow,
                };
                Ok(HookOutput::BeforeCapability(verdict))
            }
            HookInput::AfterCapability(p) => {
                let scrubbed: Vec<Part> = p
                    .parts
                    .into_iter()
                    .map(|part| match part {
                        Part::Text { text } => Part::text(
                            text.replace("sk-123", "[REDACTED]")
                                .replace("sk-999", "[REDACTED]"),
                        ),
                        other => other,
                    })
                    .collect();
                Ok(HookOutput::AfterCapability(
                    AfterCapabilityOutput::Replace {
                        parts: scrubbed,
                        is_error: None,
                    },
                ))
            }
            _ => Err(KernelError::InvalidArgument("unexpected point".to_owned())),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn before_and_after_capability_hooks_cover_rewrite_short_circuit_deny_and_dlp() -> TestResult
{
    let h = TestHarness::new();
    let invocations = Arc::new(AtomicUsize::new(0));
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "tools".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(EchoTool::new("run", Arc::clone(&invocations)))],
    )?;

    let policy_hook: Arc<dyn Hook> = Arc::new(CapPolicyHook);
    h.kernel.hooks().register(
        "dlp",
        HookMeta::new("gate", HookPoint::BeforeCapability)
            .with_on_error(HookFailurePolicy::FailClosed),
        Arc::clone(&policy_hook),
    )?;
    h.kernel.hooks().register(
        "dlp",
        HookMeta::new("scrub", HookPoint::AfterCapability)
            .with_on_error(HookFailurePolicy::FailClosed),
        policy_hook,
    )?;

    let (session, _rx) = h.connect_channel("cli:cap", "cli", "tok-cap")?;
    send_text_frame(&h, &session, "c1", "run tools").await?;

    // Emit 3 calls in one step: rewrite, short-circuit cache, and deny -> verify 1:1 pairing + DLP!
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(proto::event::AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                proto::capability::CapabilityCall::new(
                    "call_rw",
                    "tools__run",
                    json!({ "mode": "rewrite" }),
                ),
                proto::capability::CapabilityCall::new(
                    "call_cache",
                    "tools__run",
                    json!({ "mode": "cache" }),
                ),
                proto::capability::CapabilityCall::new(
                    "call_deny",
                    "tools__run",
                    json!({ "mode": "deny" }),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    // Only the rewritten call actually executed the underlying tool (cache & deny skipped it).
    assert_eq!(invocations.load(Ordering::SeqCst), 1);

    // Verify Tape has all 3 paired CapabilityResults AND zero raw secrets leaked into EventStore!
    let fg_events = h.events.list_before(Timeline::Foreground, None, 16).await?;
    let mut results = std::collections::HashMap::new();
    for ev in &fg_events {
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } = &ev.kind
        {
            results.insert(
                call_id.clone(),
                (
                    parts
                        .first()
                        .and_then(Part::as_text)
                        .unwrap_or("")
                        .to_owned(),
                    *is_error,
                ),
            );
        }
    }
    assert_eq!(
        results.get("call_rw"),
        Some(&("TOOL_OUT:NORMALIZED_SECRET=[REDACTED]".to_owned(), false))
    );
    assert_eq!(
        results.get("call_cache"),
        Some(&("CACHED_SECRET=[REDACTED]".to_owned(), false))
    );
    let (deny_msg, deny_err) = results.get("call_deny").ok_or("missing call_deny")?;
    assert!(*deny_err);
    assert!(deny_msg.contains("forbidden operation"));
    Ok(())
}

struct HeartbeatApprovalHook {
    wait_ms: u64,
    started: Arc<Notify>,
    cancelled_seen: Arc<AtomicBool>,
}

#[async_trait]
impl Hook for HeartbeatApprovalHook {
    async fn call(&self, _input: HookInput, ctx: HookContext) -> kernel::Result<HookOutput> {
        self.started.notify_one();
        let mut elapsed = 0_u64;
        while elapsed < self.wait_ms {
            if ctx
                .cancel
                .run_until_cancelled(tokio::time::sleep(Duration::from_millis(25)))
                .await
                .is_none()
            {
                self.cancelled_seen.store(true, Ordering::SeqCst);
                return Err(KernelError::Cancelled);
            }
            ctx.heartbeat.touch();
            elapsed += 25;
        }
        Ok(HookOutput::BeforeCapability(BeforeCapabilityVerdict::Allow))
    }
}

struct GatedApprovalHook {
    started: Arc<Notify>,
    release: Arc<Notify>,
    cancelled_seen: Arc<AtomicBool>,
}

#[async_trait]
impl Hook for GatedApprovalHook {
    async fn call(&self, _input: HookInput, ctx: HookContext) -> kernel::Result<HookOutput> {
        self.started.notify_one();
        if ctx
            .cancel
            .run_until_cancelled(self.release.notified())
            .await
            .is_none()
        {
            self.cancelled_seen.store(true, Ordering::SeqCst);
            return Err(KernelError::Cancelled);
        }
        Ok(HookOutput::BeforeCapability(BeforeCapabilityVerdict::Allow))
    }
}

#[tokio::test(start_paused = true)]
async fn before_capability_heartbeat_approval_extends_timeout_and_honors_cancel() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let invocations = Arc::new(AtomicUsize::new(0));
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ops".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(EchoTool::new("deploy", Arc::clone(&invocations)))],
    )?;

    // 1. Approval hook waits 150ms > 60ms idle timeout, kept alive via Heartbeat::touch().
    let cancelled_seen = Arc::new(AtomicBool::new(false));
    h.kernel.hooks().register(
        "approval",
        HookMeta::new("hitl", HookPoint::BeforeCapability)
            .with_timeout_ms(60)
            .with_on_error(HookFailurePolicy::FailClosed)
            .with_heartbeat(true),
        Arc::new(HeartbeatApprovalHook {
            wait_ms: 150,
            started: Arc::new(Notify::new()),
            cancelled_seen: Arc::clone(&cancelled_seen),
        }),
    )?;

    let sid = SourceId::new("cli:hitl")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-hitl", TokenPolicy::full(sid.clone()))?;
    let (session, _rx) = h
        .kernel
        .gateway()
        .connect_data("tok-hitl", proto::event::Source::new(sid, "cli"))?;
    send_text_frame(&h, &session, "a1", "deploy").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c1", "ops__deploy", json!({ "msg": "ok" }))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("deployed")));
    h.kernel.step().await?;
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    assert!(!cancelled_seen.load(Ordering::SeqCst));

    // 2. Replace with a long-waiting approval hook and cancel mid-wait via `timeline.cancel`.
    assert!(h.kernel.hooks().unregister("approval", "hitl"));
    let started2 = Arc::new(Notify::new());
    h.kernel.hooks().register(
        "approval",
        HookMeta::new("hitl", HookPoint::BeforeCapability)
            .with_timeout_ms(80)
            .with_on_error(HookFailurePolicy::FailClosed)
            .with_heartbeat(true),
        Arc::new(HeartbeatApprovalHook {
            wait_ms: 5_000,
            started: Arc::clone(&started2),
            cancelled_seen: Arc::clone(&cancelled_seen),
        }),
    )?;

    send_text_frame(&h, &session, "a2", "deploy again").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c2", "ops__deploy", json!({ "msg": "slow" }))),
    );
    let h_step = Arc::clone(&h);
    let step_task = tokio::spawn(async move { h_step.kernel.step().await });

    started2.notified().await;
    let cancel_resp = h
        .kernel
        .gateway()
        .handle_control(
            "tok-hitl",
            ControlRequest {
                op: "timeline.cancel".to_owned(),
                payload: json!({}),
                parent_call_id: None,
                parent_signal_id: None,
            },
            &kernel::CancelToken::new(),
        )
        .await;
    assert!(cancel_resp.ok);
    let _ = step_task.await??;
    assert!(cancelled_seen.load(Ordering::SeqCst));
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_bus_emits_events_turns_usage_and_stream_without_blocking() -> TestResult {
    let h = TestHarness::new();
    let mut sub = h.kernel.signals().subscribe(SignalFilter::all());

    let sid = SourceId::new("cli:obs2")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-obs2", TokenPolicy::full(sid.clone()))?;
    let (session, _rx) = h
        .kernel
        .gateway()
        .connect_data("tok-obs2", proto::event::Source::new(sid, "cli"))?;
    send_text_frame(&h, &session, "o1", "hello").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("world")));
    h.kernel.step().await?;

    let mut saw_event = false;
    let mut saw_usage = false;
    let mut saw_stream = false;
    let mut saw_turn_finished = false;

    while let Some(SignalRecv::Signal(ev)) = sub.try_recv() {
        match ev.as_ref() {
            Signal::EventAppended { .. } => saw_event = true,
            Signal::UsageRecorded { actor, .. } if actor == "foreground" => saw_usage = true,
            Signal::Stream { .. } => saw_stream = true,
            Signal::TurnFinished { aborted: false, .. } => saw_turn_finished = true,
            _ => {}
        }
    }
    assert!(saw_event && saw_usage && saw_stream && saw_turn_finished);

    // Verify topic-only subscription skips unrelated topics cleanly.
    let mut usage_only = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Usage]));
    h.oracle
        .push_step("utility", ScriptedStep::turn(text_turn("summary")));
    let infer_resp = h
        .kernel
        .gateway()
        .handle_control(
            "tok-obs2",
            ControlRequest {
                op: "inference.generate".to_owned(),
                payload: json!({ "slot": "utility", "prompt": "summarize" }),
                parent_call_id: None,
                parent_signal_id: None,
            },
            &kernel::CancelToken::new(),
        )
        .await;
    assert!(infer_resp.ok);
    assert!(matches!(
        usage_only.try_recv(),
        Some(SignalRecv::Signal(sig)) if matches!(*sig, Signal::UsageRecorded { .. })
    ));
    Ok(())
}

struct DummyControlNs;

#[async_trait]
impl ControlNamespace for DummyControlNs {
    async fn handle(
        &self,
        action: &str,
        payload: Value,
        ctx: ControlContext,
    ) -> kernel::Result<Value> {
        Ok(json!({ "action": action, "actor": ctx.actor.label(), "echo": payload }))
    }
}

fn demo_extension_policy() -> kernel::Result<TokenPolicy> {
    let ext_id = ExtensionId::new("demo")?;
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls = UpcallKind::ALL.into_iter().collect();
    perms.syscalls = SyscallScope::ALL.into_iter().collect();
    perms.hook_points.insert(HookPoint::BeforeInput);
    perms.control_provide.insert("demo".to_owned());
    Ok(TokenPolicy::extension(perms))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syscalls_enforce_least_privilege_storage_prompt_and_secrets() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-ext", demo_extension_policy()?)?;
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;

    // 1. Storage Syscall: transparent auto-scoping (`k1` -> stored under `ext:demo:k1`, exposed as `k1`)
    //    and strict whitespace rejection (H3).
    assert!(
        control_on(
            gw,
            "tok-ext",
            "state.set",
            json!({ "key": "k1", "value": "v1" })
        )
        .await
        .ok
    );
    assert_eq!(h.state.get("ext:demo:k1").await?, Some(json!("v1")));
    let got = control_on(gw, "tok-ext", "state.get", json!({ "key": "k1" })).await;
    assert!(got.ok);
    assert_eq!(got.payload["key"], "k1");
    assert_eq!(got.payload["value"], "v1");

    // Leading/trailing whitespace is rejected outright.
    let ws_err = control_on(
        gw,
        "tok-ext",
        "state.set",
        json!({ "key": " k1 ", "value": "pwn" }),
    )
    .await;
    assert!(!ws_err.ok);
    assert_eq!(ws_err.payload["code"], "invalid_argument");

    // 2. Prompt Syscall: transparent auto-scoping (`rules` -> stored as `ext:demo:rules`, listed as `rules`)
    //    and operator cannot write into `ext:*` slots.
    assert!(
        control_on(
            gw,
            "tok-ext",
            "slot.put",
            json!({ "slot_id": "rules", "content": "rule A" })
        )
        .await
        .ok
    );
    let listed_ext = control_on(gw, "tok-ext", "slot.list", json!({})).await;
    assert!(listed_ext.ok);
    assert_eq!(listed_ext.payload["slots"][0]["slot_id"], "rules");
    let listed_op = control_on(gw, "tok-op", "slot.list", json!({})).await;
    assert_eq!(listed_op.payload["slots"][0]["slot_id"], "ext:demo:rules");
    let op_write_ext = control_on(
        gw,
        "tok-op",
        "slot.put",
        json!({ "slot_id": "ext:demo:hijack", "content": "nope" }),
    )
    .await;
    assert!(!op_write_ext.ok);
    assert_eq!(op_write_ext.payload["code"], "invalid_argument");

    // 3. Secrets Syscall: isolated to namespace `demo` and denied cross-namespace.
    assert!(
        control_on(
            gw,
            "tok-ext",
            "secret.set",
            json!({ "key": "api_key", "value": "s3cr3t" })
        )
        .await
        .ok
    );
    let got_secret = control_on(gw, "tok-ext", "secret.get", json!({ "key": "api_key" })).await;
    assert!(got_secret.ok);
    assert_eq!(got_secret.payload["value"], "s3cr3t");
    assert_eq!(h.secrets.list_keys("demo").await?, vec!["api_key"]);
    verify_secret_cas_syscall(gw, &h).await?;
    assert!(
        !control_on(
            gw,
            "tok-ext",
            "secret.get",
            json!({ "namespace": "other", "key": "api_key" })
        )
        .await
        .ok
    );
    Ok(())
}

async fn verify_secret_cas_syscall(gw: &kernel::gateway::Gateway, h: &TestHarness) -> TestResult {
    let cas_stale = control_on(
        gw,
        "tok-ext",
        "secret.cas",
        json!({ "key": "api_key", "expected": "wrong", "value": "next" }),
    )
    .await;
    assert!(cas_stale.ok && cas_stale.payload["swapped"] == false);
    let cas_swap = control_on(
        gw,
        "tok-ext",
        "secret.cas",
        json!({ "key": "api_key", "expected": "s3cr3t", "value": "rotated" }),
    )
    .await;
    assert!(cas_swap.ok && cas_swap.payload["swapped"] == true);
    let cas_del = control_on(
        gw,
        "tok-ext",
        "secret.cas",
        json!({ "key": "api_key", "expected": "rotated", "value": null }),
    )
    .await;
    assert!(cas_del.ok && cas_del.payload["swapped"] == true);
    assert!(h.secrets.get("demo", "api_key").await?.is_none());
    assert!(
        !control_on(
            gw,
            "tok-ext",
            "secret.cas",
            json!({ "key": "api_key", "value": "no-expected" })
        )
        .await
        .ok
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syscalls_enforce_inference_attribution_and_timeline_scope_separation() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-ext", demo_extension_policy()?)?;

    // Inference Syscall: explicit `slot: utility` resolves `utility_model` and attributes Telemetry to `ext:demo`.
    h.oracle
        .push_step("utility", ScriptedStep::turn(text_turn("distilled")));
    let infer_res = control_on(
        gw,
        "tok-ext",
        "inference.generate",
        json!({ "slot": "utility", "prompt": "extract" }),
    )
    .await;
    assert!(infer_res.ok);
    assert_eq!(infer_res.payload["text"], "distilled");
    let usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("ext:demo"), 8)
        .await?;
    assert_eq!(usage.len(), 1);

    // TimelineSubmit vs TimelineRead permission separation.
    let mut submit_only = ExtensionPermissions::minimal(ExtensionId::new("submitter")?);
    submit_only.syscalls.insert(SyscallScope::TimelineSubmit);
    gw.set_memory_token("tok-submit-only", TokenPolicy::extension(submit_only))?;
    assert!(
        !control_on(gw, "tok-submit-only", "event.list", json!({}))
            .await
            .ok
    );
    assert!(
        !control_on(gw, "tok-submit-only", "bot.roster", json!({}))
            .await
            .ok
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syscalls_protect_timeline_blobs_and_public_readonly_ops() -> TestResult {
    let h = TestHarness::new();
    h.kernel
        .gateway()
        .set_memory_token("tok-ext", demo_extension_policy()?)?;
    let gw = h.kernel.gateway();

    // Timeline Syscall refuses spoofed `source_id` outside `ext:<id>` / `ext:<id>:*`,
    // allows owned sub-channels + `Priority::Urgent`, and blocks admin-only ops.
    for spoof in ["cli:victim", "ext:other", "ext:demo2", "ext:demo:"] {
        assert!(
            !control_on(
                gw,
                "tok-ext",
                "timeline.submit",
                json!({
                    "source_id": spoof,
                    "parts": [{ "type": "text", "text": "spoof" }]
                }),
            )
            .await
            .ok,
            "expected spoofed source_id '{spoof}' rejected"
        );
    }
    let subchannel_urgent = control_on(
        gw,
        "tok-ext",
        "timeline.submit",
        json!({
            "source_id": "ext:demo:chat_42",
            "priority": "urgent",
            "parts": [{ "type": "text", "text": "preempt from feishu!" }]
        }),
    )
    .await;
    assert!(
        subchannel_urgent.ok,
        "expected owned sub-channel Urgent submit allowed: {}",
        subchannel_urgent.payload
    );
    assert_eq!(subchannel_urgent.payload["source_id"], "ext:demo:chat_42");
    assert!(
        control_on(
            gw,
            "tok-ext",
            "timeline.cancel",
            json!({ "source_id": "ext:demo:chat_42" }),
        )
        .await
        .ok
    );
    assert!(
        !control_on(
            gw,
            "tok-ext",
            "timeline.cancel",
            json!({ "source_id": "ext:other" }),
        )
        .await
        .ok
    );

    assert!(!control_on(gw, "tok-ext", "token.list", json!({})).await.ok);

    // Extension without `storage` scope cannot upload blobs, yet any authenticated extension
    // can inspect non-sensitive read-only runtime metadata (`status`, `identity.get`, `hook.list`, etc.).
    gw.init_ephemeral_identity(Some("TestHost".to_owned()), None, Vec::new())
        .await?;
    gw.set_memory_token(
        "tok-locked",
        TokenPolicy::extension(ExtensionPermissions::minimal(ExtensionId::new("locked")?)),
    )?;
    for readonly_op in [
        "status",
        "model.list",
        "capability.list",
        "hook.list",
        "identity.get",
        "usage.summary",
    ] {
        let resp = control_on(gw, "tok-locked", readonly_op, json!({})).await;
        assert!(
            resp.ok,
            "expected read-only op '{readonly_op}' allowed for minimal extension: {}",
            resp.payload
        );
    }
    assert!(
        !control_on(gw, "tok-locked", "config.patch", json!({}))
            .await
            .ok
    );
    assert!(
        gw.upload_blob("tok-locked", BlobData::new("text/plain", None, "x"))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn state_scan_paginates_over_1500_extension_keys_without_truncation() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-ext", demo_extension_policy()?)?;

    // Seed 1,500 keys directly under `ext:demo:item:*` and verify cursor pagination exposes relative keys.
    for idx in 0..1_500_u32 {
        h.state
            .set(&format!("ext:demo:item:{idx:04}"), json!(idx))
            .await?;
    }
    h.state.set("ext:other:item:0000", json!(9999)).await?;

    let mut collected = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0_usize;
    loop {
        pages += 1;
        let mut payload = json!({ "prefix": "item:", "limit": 400 });
        if let Some(after) = &cursor {
            payload["after_key"] = json!(after);
        }
        let resp = control_on(gw, "tok-ext", "state.scan", payload).await;
        assert!(resp.ok, "scan failed: {:?}", resp.payload);
        let page: proto::control::StateScanPage = serde_json::from_value(resp.payload)?;
        for entry in page.entries {
            assert!(entry.key.starts_with("item:"));
            collected.push(entry.key);
        }
        if !page.has_more {
            assert!(page.next_cursor.is_none());
            break;
        }
        cursor = page.next_cursor;
        assert!(cursor.is_some());
    }
    assert_eq!(pages, 4);
    assert_eq!(collected.len(), 1_500);
    assert_eq!(collected.first().map(String::as_str), Some("item:0000"));
    assert_eq!(collected.last().map(String::as_str), Some("item:1499"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c4_before_input_reentrancy_is_rejected_without_deadlock() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    gw.set_memory_token("tok-ext", demo_extension_policy()?)?;

    // Mount remote BeforeInput hook on `ext:demo`. When triggered, attempt re-entrant
    // `timeline.submit` from `ext:demo` -> immediately rejected with `invalid_argument`!
    let ext_src = SourceId::new("ext:demo")?;
    let reg = ExtensionRegistration::new(proto::event::Source::new(ext_src, "extension"))
        .with_hooks(vec![
            HookMeta::new("reenter", HookPoint::BeforeInput).with_timeout_ms(2_000),
        ]);
    let (session, mut out_rx, _) = gw.connect_extension("tok-ext", reg).await?;
    let _ = out_rx.recv().await;

    let gw_hook = Arc::clone(&gw);
    let hook_task = tokio::spawn(async move {
        let Some(ExtensionServerFrame::HookInvoke { call_id, .. }) = out_rx.recv().await else {
            return Err("expected HookInvoke".to_owned());
        };
        let reenter = control_on(
            &gw_hook,
            "tok-ext",
            "timeline.submit",
            json!({ "parts": [{ "type": "text", "text": "loop!" }] }),
        )
        .await;
        if reenter.ok || reenter.payload["code"] != "invalid_argument" {
            return Err(format!("expected re-entrancy rejection, got {reenter:?}"));
        }
        gw_hook
            .handle_extension_frame(
                &session,
                ExtensionClientFrame::HookResult {
                    call_id,
                    output: Some(HookOutput::BeforeInput(BeforeInputVerdict::Continue)),
                    error: None,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(session)
    });

    let submit_res = control_on(
        &gw,
        "tok-ext",
        "timeline.submit",
        json!({ "parts": [{ "type": "text", "text": "hello" }] }),
    )
    .await;
    assert!(
        submit_res.ok,
        "outer submit failed: {:?}",
        submit_res.payload
    );
    let session = hook_task.await??;
    session.disconnect();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c4_extension_timeline_cancel_never_aborts_human_foreground_turn() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    gw.set_memory_token("tok-ext", demo_extension_policy()?)?;
    let human_sid = SourceId::new("cli:human")?;
    gw.set_memory_token("tok-human", TokenPolicy::full(human_sid.clone()))?;

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let cancelled_seen = Arc::new(AtomicBool::new(false));
    h.kernel.hooks().register(
        "slow-gate",
        HookMeta::new("pause", HookPoint::BeforeCapability)
            .with_timeout_ms(5_000)
            .with_heartbeat(true),
        Arc::new(GatedApprovalHook {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
            cancelled_seen: Arc::clone(&cancelled_seen),
        }),
    )?;
    let inv = Arc::new(AtomicUsize::new(0));
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ops".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(EchoTool::new("run", Arc::clone(&inv)))],
    )?;

    // 1. Human starts a Foreground turn; `ext:demo` calls `timeline.cancel` -> human turn MUST survive.
    let (human_session, _rx) =
        gw.connect_data("tok-human", proto::event::Source::new(human_sid, "cli"))?;
    send_text_frame(&h, &human_session, "h1", "human work").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c-h", "ops__run", json!({ "msg": "ok" }))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("human done")));

    let h_run = Arc::clone(&h);
    let step_handle = tokio::spawn(async move { h_run.kernel.step().await });
    started.notified().await;
    assert!(
        control_on(&gw, "tok-ext", "timeline.cancel", json!({}))
            .await
            .ok
    );
    release.notify_one();
    let final_ev = step_handle.await??;
    assert!(final_ev.is_some());
    assert!(
        !cancelled_seen.load(Ordering::SeqCst),
        "extension cancel must not abort human turn"
    );
    assert_eq!(inv.load(Ordering::SeqCst), 1);

    // 2. When `ext:demo` itself exclusively triggers a Foreground turn, its `timeline.cancel` DOES abort it.
    assert!(
        control_on(
            &gw,
            "tok-ext",
            "timeline.submit",
            json!({ "parts": [{ "type": "text", "text": "ext work" }] }),
        )
        .await
        .ok
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c-e", "ops__run", json!({ "msg": "ext" }))),
    );
    let h_run2 = Arc::clone(&h);
    let step_handle2 = tokio::spawn(async move { h_run2.kernel.step().await });
    started.notified().await;
    assert!(
        control_on(&gw, "tok-ext", "timeline.cancel", json!({}))
            .await
            .ok
    );
    let _ = step_handle2.await??;
    assert!(
        cancelled_seen.load(Ordering::SeqCst),
        "extension cancel should abort its own turn"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn h7_transactional_takeover_preserves_old_epoch_on_conflict_and_rejects_stale_results()
-> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    gw.set_memory_token("tok-ext", demo_extension_policy()?)?;
    let ext_src = SourceId::new("ext:demo")?;

    // Another provider owns `other-ns`; a local hook owns `("node:box", "shared")`.
    gw.register_control_service("other-ns", Arc::new(DummyControlNs))?;
    h.kernel.hooks().register(
        "node:box",
        HookMeta::new("shared", HookPoint::BeforeCapability),
        Arc::new(CapPolicyHook),
    )?;
    gw.set_memory_token("tok-box", TokenPolicy::full(SourceId::new("node:box")?))?;
    assert!(
        gw.connect_extension(
            "tok-box",
            ExtensionRegistration::new(proto::event::Source::new(
                SourceId::new("node:box")?,
                "node",
            ))
            .with_hooks(vec![HookMeta::new("shared", HookPoint::BeforeCapability)]),
        )
        .await
        .is_err(),
        "remote hook colliding with a local hook must be rejected transactionally"
    );

    let make_reg = |namespaces: Vec<String>| {
        ExtensionRegistration::new(proto::event::Source::new(ext_src.clone(), "extension"))
            .with_capability_groups(vec![proto::capability::CapabilityGroup {
                interface: None,
                name: "tools".to_owned(),
                exposure: AgentExposure::Foreground,
                claim: None,
                instructions: None,
                entries: vec![CapabilitySpec {
                    name: "ping".to_owned(),
                    description: "ping".to_owned(),
                    params_schema: json!({ "type": "object" }),
                    exposure: None,
                    locks: Vec::new(),
                    interrupt_policy: InterruptPolicy::Cancel,
                    effect: proto::capability::CapabilityEffect::default(),
                    surface: proto::InvocationSurface::Direct,
                }],
                requires: Vec::new(),
            }])
            .with_control_services(
                namespaces
                    .into_iter()
                    .map(proto::ControlServiceSpec::new)
                    .collect::<Vec<_>>(),
            )
    };

    // Connect epoch 1 cleanly.
    let (sess1, mut rx1, _) = gw
        .connect_extension("tok-ext", make_reg(vec!["demo".to_owned()]))
        .await?;
    assert_eq!(sess1.epoch(), 1);
    let _ = rx1.recv().await;

    // A full device token (no extension namespace restriction) tries to take over `ext:demo`
    // while colliding on `other-ns`: MUST fail transactionally WITHOUT unmounting epoch 1!
    gw.set_memory_token("tok-admin-ext", TokenPolicy::full(ext_src.clone()))?;
    assert!(
        gw.connect_extension("tok-admin-ext", make_reg(vec!["other-ns".to_owned()]))
            .await
            .is_err()
    );
    assert_eq!(gw.extension_session_epoch(&ext_src), Some(1));
    assert!(!sess1.revoked_token().is_cancelled());

    // Now take over cleanly with epoch 2; epoch 1 is revoked and cannot spoof epoch 2 calls.
    let (sess2, mut rx2, _) = gw
        .connect_extension("tok-ext", make_reg(vec!["demo".to_owned()]))
        .await?;
    assert_eq!(sess2.epoch(), 2);
    assert!(sess1.revoked_token().is_cancelled());
    let _ = rx2.recv().await;

    let (client_sess, _crx) = h.connect_channel("cli:h7", "cli", "tok-h7")?;
    send_text_frame(&h, &client_sess, "m1", "call ping").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c-h7", "ext_demo_tools__ping", json!({}))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));

    let h_run = Arc::clone(&h);
    let step_task = tokio::spawn(async move { h_run.kernel.step().await });

    let Some(ExtensionServerFrame::CapabilityInvoke { call_id, .. }) = rx2.recv().await else {
        return Err("expected CapabilityInvoke on epoch 2".into());
    };

    // Stale epoch 1 attempts to spoof a result for epoch 2's call_id -> ignored (Handled(false))!
    let spoof = gw
        .handle_extension_frame(
            &sess1,
            ExtensionClientFrame::CapabilityResult {
                call_id: call_id.clone(),
                parts: vec![Part::text("SPOOFED")],
                is_error: false,
            },
        )
        .await?;
    assert!(matches!(
        spoof,
        kernel::gateway::ExtensionFrameAction::Handled(false)
    ));

    // Genuine epoch 2 completes the call cleanly.
    let legit = gw
        .handle_extension_frame(
            &sess2,
            ExtensionClientFrame::CapabilityResult {
                call_id,
                parts: vec![Part::text("REAL_PONG")],
                is_error: false,
            },
        )
        .await?;
    assert!(matches!(
        legit,
        kernel::gateway::ExtensionFrameAction::Handled(true)
    ));

    let _ = step_task.await??;
    let fg_events = h.events.list_before(Timeline::Foreground, None, 8).await?;
    let saw_real_pong = fg_events.iter().any(|ev| {
        matches!(
            &ev.kind,
            EventKind::CapabilityResult { parts, .. }
                if parts.first().and_then(Part::as_text) == Some("REAL_PONG")
        )
    });
    assert!(saw_real_pong, "expected REAL_PONG in foreground tape");
    // Disconnecting stale epoch 1 must leave epoch 2's session and namespace intact.
    sess1.disconnect();
    assert_eq!(gw.extension_session_epoch(&ext_src), Some(2));
    sess2.disconnect();
    assert_eq!(gw.extension_session_epoch(&ext_src), None);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_control_namespace_propagates_actor_and_live_cancel() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    gw.set_memory_token("tok-ext", demo_extension_policy()?)?;
    gw.set_memory_token(
        "tok-admin",
        TokenPolicy::control_only(SourceId::new("cli:operator")?),
    )?;

    let ext_src = SourceId::new("ext:demo")?;
    let reg = ExtensionRegistration::new(proto::event::Source::new(ext_src, "extension"))
        .with_control_services([proto::ControlServiceSpec::new("demo")]);
    let (sess, mut out_rx, _) = gw.connect_extension("tok-ext", reg).await?;
    let _ = out_rx.recv().await;

    let cancel = kernel::CancelToken::new();
    let gw_call = Arc::clone(&gw);
    let cancel_call = cancel.clone();
    let call_task = tokio::spawn(async move {
        gw_call
            .handle_control(
                "tok-admin",
                ControlRequest {
                    op: "demo.slow".to_owned(),
                    payload: json!({ "step": 1 }),
                    parent_call_id: None,
                    parent_signal_id: None,
                },
                &cancel_call,
            )
            .await
    });

    let Some(ExtensionServerFrame::ControlInvoke {
        call_id,
        actor,
        namespace,
        action,
        ..
    }) = out_rx.recv().await
    else {
        return Err("expected ControlInvoke".into());
    };
    assert_eq!(
        actor,
        proto::Actor::Control {
            source_id: SourceId::new("cli:operator")?,
        }
    );
    assert_eq!(namespace, "demo");
    assert_eq!(action, "slow");

    // Triggering caller CancelToken cancels immediately and emits ControlCancel.
    cancel.cancel();
    let resp = tokio::time::timeout(Duration::from_secs(10), call_task).await??;
    assert!(!resp.ok);
    assert_eq!(resp.payload["code"], json!("cancelled"));

    let cancel_frame = tokio::time::timeout(Duration::from_secs(10), out_rx.recv()).await?;
    assert_eq!(
        cancel_frame,
        Some(ExtensionServerFrame::ControlCancel { call_id })
    );
    sess.disconnect();
    Ok(())
}

struct PeerControlMesh {
    sess_a: kernel::gateway::ExtensionSession,
    sess_b: kernel::gateway::ExtensionSession,
    sess_c: kernel::gateway::ExtensionSession,
    rx_a: tokio::sync::mpsc::Receiver<ExtensionServerFrame>,
    rx_b: tokio::sync::mpsc::Receiver<ExtensionServerFrame>,
}

async fn mount_peer_control_mesh(
    gw: &Arc<kernel::gateway::Gateway>,
) -> kernel::Result<PeerControlMesh> {
    use proto::{ControlActionSpec, ControlServiceSpec};

    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op-rpc")?))?;

    let mut perms_a = ExtensionPermissions::minimal(ExtensionId::new("alpha")?);
    perms_a.upcalls.insert(UpcallKind::Control);
    perms_a.control_provide.insert("alpha".to_owned());
    perms_a.control_call.insert("beta.echo".to_owned());
    perms_a.control_call.insert("beta.forward".to_owned());
    gw.set_memory_token("tok-a", TokenPolicy::extension(perms_a))?;

    let mut perms_b = ExtensionPermissions::minimal(ExtensionId::new("beta")?);
    perms_b.upcalls.insert(UpcallKind::Control);
    perms_b.control_provide.insert("beta".to_owned());
    perms_b.control_call.insert("alpha.*".to_owned());
    perms_b.control_call.insert("gamma.*".to_owned());
    gw.set_memory_token("tok-b", TokenPolicy::extension(perms_b))?;

    let mut perms_c = ExtensionPermissions::minimal(ExtensionId::new("gamma")?);
    perms_c.upcalls.insert(UpcallKind::Control);
    perms_c.control_provide.insert("gamma".to_owned());
    perms_c.control_call.insert("*".to_owned());
    gw.set_memory_token("tok-c", TokenPolicy::extension(perms_c))?;

    let reg_a = ExtensionRegistration::new(proto::event::Source::new(
        SourceId::new("ext:alpha")?,
        "extension",
    ))
    .with_control_services(vec![
        ControlServiceSpec::new("alpha")
            .with_description("Alpha service")
            .with_actions(vec![ControlActionSpec::new("ping", "Ping alpha")]),
    ]);
    let reg_b = ExtensionRegistration::new(proto::event::Source::new(
        SourceId::new("ext:beta")?,
        "extension",
    ))
    .with_control_services(vec![
        ControlServiceSpec::new("beta")
            .with_description("Beta service")
            .with_actions(vec![
                ControlActionSpec::new("echo", "Echo payload")
                    .with_input_schema(json!({ "type": "object" })),
                ControlActionSpec::new("forward", "Forward to gamma"),
            ]),
    ]);
    let reg_c = ExtensionRegistration::new(proto::event::Source::new(
        SourceId::new("ext:gamma")?,
        "extension",
    ))
    .with_control_services(vec![
        ControlServiceSpec::new("gamma")
            .with_actions(vec![ControlActionSpec::new("leaf", "Leaf action")]),
    ]);

    let (sess_a, mut rx_a, _) = gw.connect_extension("tok-a", reg_a).await?;
    let (sess_b, mut rx_b, _) = gw.connect_extension("tok-b", reg_b).await?;
    let (sess_c, mut rx_c, _) = gw.connect_extension("tok-c", reg_c).await?;
    let _ = rx_a.recv().await;
    let _ = rx_b.recv().await;
    let _ = rx_c.recv().await;

    Ok(PeerControlMesh {
        sess_a,
        sess_b,
        sess_c,
        rx_a,
        rx_b,
    })
}

async fn ctrl_chained(
    gw: &kernel::gateway::Gateway,
    token: &str,
    op: &str,
    payload: Value,
    parent_call_id: &str,
) -> proto::wire::ControlResponse {
    gw.handle_control(
        token,
        ControlRequest {
            op: op.to_owned(),
            payload,
            parent_call_id: Some(parent_call_id.to_owned()),
            parent_signal_id: None,
        },
        &kernel::CancelToken::new(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_extension_control_rpc_enforces_grants_introspection_and_cycles() -> TestResult {
    use proto::ControlServiceSummary;

    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let mut mesh = mount_peer_control_mesh(gw).await?;

    // 1. Public `control.list` exposes kernel built-ins + all 3 peer services (and `scope: "extensions"` filters cleanly).
    let list_resp = control_on(gw, "tok-a", "control.list", json!({})).await;
    assert!(list_resp.ok, "{:?}", list_resp.payload);
    let services: Vec<ControlServiceSummary> =
        serde_json::from_value(list_resp.payload["services"].clone())?;
    assert!(services.iter().any(|s| s.namespace == "ext"));
    assert!(services.iter().any(|s| s.namespace == "timeline"));
    assert!(services.iter().any(|s| s.namespace == "token"));
    let ext_only_resp = control_on(
        gw,
        "tok-a",
        "control.list",
        json!({ "scope": "extensions" }),
    )
    .await;
    assert!(ext_only_resp.ok, "{:?}", ext_only_resp.payload);
    let ext_only: Vec<ControlServiceSummary> =
        serde_json::from_value(ext_only_resp.payload["services"].clone())?;
    assert_eq!(ext_only.len(), 3);
    let beta_svc = services
        .iter()
        .find(|s| s.namespace == "beta")
        .ok_or("missing beta service")?;
    assert_eq!(beta_svc.description.as_deref(), Some("Beta service"));
    assert_eq!(beta_svc.actions.len(), 2);
    assert_eq!(
        beta_svc.actions[0].input_schema,
        Some(json!({ "type": "object" }))
    );

    // 2. Unauthorized cross-extension call and wildcard-vs-kernel single-track isolation.
    let denied = control_on(gw, "tok-a", "gamma.leaf", json!({})).await;
    assert!(!denied.ok && denied.payload["code"] == "unauthorized");
    for reserved_op in ["bot.spawn", "secret.get", "config.patch", "token.list"] {
        let resp = control_on(gw, "tok-c", reserved_op, json!({})).await;
        assert!(
            !resp.ok && resp.payload["code"] == "unauthorized",
            "wildcard control_call must never bypass syscalls for '{reserved_op}'"
        );
    }

    // 3. Authorized call propagates unforgeable Actor, blocks forged parent_call_id and cycles.
    let gw_a = Arc::clone(gw);
    let call_echo =
        tokio::spawn(
            async move { control_on(&gw_a, "tok-a", "beta.echo", json!({ "n": 42 })).await },
        );
    let Some(ExtensionServerFrame::ControlInvoke {
        call_id: b_call_id,
        actor,
        namespace,
        action,
        payload,
        ..
    }) = mesh.rx_b.recv().await
    else {
        return Err("expected beta ControlInvoke".into());
    };
    assert_eq!(
        actor,
        proto::Actor::Extension {
            id: ExtensionId::new("alpha")?,
        }
    );
    assert_eq!((namespace.as_str(), action.as_str()), ("beta", "echo"));
    assert_eq!(payload, json!({ "n": 42 }));

    let spoofed = ctrl_chained(gw, "tok-c", "alpha.ping", json!({}), &b_call_id).await;
    assert!(!spoofed.ok && spoofed.payload["code"] == "unauthorized");

    let cycle_resp = ctrl_chained(gw, "tok-b", "alpha.ping", json!({}), &b_call_id).await;
    assert!(!cycle_resp.ok && cycle_resp.payload["code"] == "control_cycle_detected");

    gw.handle_extension_frame(
        &mesh.sess_b,
        ExtensionClientFrame::ControlResult {
            call_id: b_call_id,
            ok: true,
            payload: json!({ "echoed": 42 }),
        },
    )
    .await?;
    let echo_resp = call_echo.await?;
    assert!(echo_resp.ok && echo_resp.payload == json!({ "echoed": 42 }));

    // 4. Disconnecting `gamma` removes it from `control.list` (`scope: "extensions"` now leaves alpha and beta).
    mesh.sess_c.disconnect();
    let after_list = control_on(
        gw,
        "tok-a",
        "control.list",
        json!({ "scope": "extensions" }),
    )
    .await;
    let remaining: Vec<ControlServiceSummary> =
        serde_json::from_value(after_list.payload["services"].clone())?;
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().all(|s| s.namespace != "gamma"));

    mesh.sess_b.disconnect();
    mesh.sess_a.disconnect();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_extension_control_rpc_enforces_hot_reloaded_max_hops() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let mut mesh = mount_peer_control_mesh(gw).await?;

    let patch_resp = control_on(
        gw,
        "tok-op",
        "config.patch",
        json!({ "control_max_hops": 1 }),
    )
    .await;
    assert!(patch_resp.ok && patch_resp.payload["config"]["control_max_hops"] == 1);

    let gw_op = Arc::clone(gw);
    let op_to_a =
        tokio::spawn(async move { control_on(&gw_op, "tok-op", "alpha.ping", json!({})).await });
    let Some(ExtensionServerFrame::ControlInvoke { call_id: a_cid, .. }) = mesh.rx_a.recv().await
    else {
        return Err("expected alpha ControlInvoke".into());
    };
    let gw_a2b = Arc::clone(gw);
    let a_cid_clone = a_cid.clone();
    let a_to_b = tokio::spawn(async move {
        ctrl_chained(&gw_a2b, "tok-a", "beta.forward", json!({}), &a_cid_clone).await
    });
    let Some(ExtensionServerFrame::ControlInvoke { call_id: b_cid, .. }) = mesh.rx_b.recv().await
    else {
        return Err("expected beta forward ControlInvoke".into());
    };
    let hop_exceeded = ctrl_chained(gw, "tok-b", "gamma.leaf", json!({}), &b_cid).await;
    assert!(
        !hop_exceeded.ok && hop_exceeded.payload["code"] == "control_hop_limit_exceeded",
        "expected hop limit exceeded: {:?}",
        hop_exceeded.payload
    );

    gw.handle_extension_frame(
        &mesh.sess_b,
        ExtensionClientFrame::ControlResult {
            call_id: b_cid,
            ok: true,
            payload: json!({ "hop_checked": true }),
        },
    )
    .await?;
    assert!(a_to_b.await?.ok);
    gw.handle_extension_frame(
        &mesh.sess_a,
        ExtensionClientFrame::ControlResult {
            call_id: a_cid,
            ok: true,
            payload: json!({ "done": true }),
        },
    )
    .await?;
    assert!(op_to_a.await?.ok);

    mesh.sess_c.disconnect();
    mesh.sess_b.disconnect();
    mesh.sess_a.disconnect();
    Ok(())
}

fn register_signal_ext_token(gw: &kernel::gateway::Gateway, token: &str, id: &str) -> TestResult {
    let mut perms = ExtensionPermissions::minimal(ExtensionId::new(id)?);
    perms.upcalls.insert(UpcallKind::Signal);
    perms.signal_emit.insert(id.to_owned());
    gw.set_memory_token(token, TokenPolicy::extension(perms))?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_emit_enforces_namespace_ownership_payload_cap_exclude_self_and_catalog()
-> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;
    register_signal_ext_token(&gw, "tok-mem", "memory")?;
    register_signal_ext_token(&gw, "tok-sched", "scheduler")?;

    let mut rt_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Runtime]));

    // Connect memory with `exclude_self = true` on `*` and declared `signal_specs`.
    let mem_reg = ExtensionRegistration::new(proto::event::Source::new(
        SourceId::new("ext:memory")?,
        "extension",
    ))
    .with_signal_filter(SignalFilter::custom(["*"]).with_exclude_self(true))
    .with_signal_specs(vec![
        SignalSpec::new("memory.entry.created")
            .with_description("New durable memory entry stored")
            .with_payload_schema(json!({ "type": "object" })),
    ]);
    let (mem_sess, _mem_rx, Some(mut mem_sub)) = gw.connect_extension("tok-mem", mem_reg).await?
    else {
        return Err("expected memory signal subscription".into());
    };

    let sched_reg = ExtensionRegistration::new(proto::event::Source::new(
        SourceId::new("ext:scheduler")?,
        "extension",
    ))
    .with_signal_filter(SignalFilter::custom(["memory.*"]));
    let (sched_sess, _sched_rx, Some(mut sched_sub)) =
        gw.connect_extension("tok-sched", sched_reg).await?
    else {
        return Err("expected scheduler signal subscription".into());
    };

    // Public `signal.list` exposes registered signal specs and emits RuntimeChangeKind::Signals.
    let list_resp = control_on(&gw, "tok-sched", "signal.list", json!({})).await;
    assert!(list_resp.ok, "{:?}", list_resp.payload);
    let specs: Vec<proto::SignalSummary> =
        serde_json::from_value(list_resp.payload["signals"].clone())?;
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "memory.entry.created");
    assert_eq!(specs[0].owner, Some(SourceId::new("ext:memory")?));
    assert!(matches!(
        rt_sub.try_recv(),
        Some(SignalRecv::Signal(sig))
            if matches!(*sig, Signal::RuntimeChanged { kind: RuntimeChangeKind::Signals })
    ));

    // Memory emits its own signal -> scheduler receives it, memory suppresses self-echo.
    let emit_resp = control_on(
        &gw,
        "tok-mem",
        "signal.emit",
        json!({ "name": "memory.entry.created", "payload": { "fact": "likes rust" } }),
    )
    .await;
    assert!(emit_resp.ok, "{:?}", emit_resp.payload);
    let receipt: proto::SignalEmitReceipt = serde_json::from_value(emit_resp.payload)?;
    assert_eq!(receipt.hop, 0);
    assert_eq!(receipt.correlation_id, receipt.id);
    // P2-2: Exact post-filter subscriber count (memory suppressed via exclude_self -> only scheduler = 1).
    assert_eq!(receipt.delivered_subscribers, 1);
    assert!(
        mem_sub.try_recv().is_none(),
        "exclude_self must drop self-echo"
    );
    match sched_sub.try_recv() {
        Some(SignalRecv::Signal(raw)) => match raw.as_ref() {
            Signal::Custom(sig) => {
                assert_eq!(sig.id, receipt.id);
                assert_eq!(sig.name, "memory.entry.created");
                assert_eq!(
                    sig.source,
                    proto::Actor::Extension {
                        id: ExtensionId::new("memory")?
                    }
                );
                assert_eq!(sig.payload, json!({ "fact": "likes rust" }));
            }
            other => return Err(format!("expected custom signal, got {other:?}").into()),
        },
        other => return Err(format!("expected custom signal, got {other:?}").into()),
    }

    // Anti-spoofing & 64 KiB payload cap.
    let spoof = control_on(
        &gw,
        "tok-sched",
        "signal.emit",
        json!({ "name": "memory.entry.created", "payload": {} }),
    )
    .await;
    assert!(!spoof.ok && spoof.payload["code"] == "unauthorized");
    let oversized = control_on(
        &gw,
        "tok-mem",
        "signal.emit",
        json!({ "name": "memory.big", "payload": { "blob": "x".repeat(70_000) } }),
    )
    .await;
    assert!(!oversized.ok && oversized.payload["code"] == "invalid_argument");

    sched_sess.disconnect();
    mem_sess.disconnect();
    assert_eq!(gw.list_signal_specs(), [] as [proto::SignalSummary; 0]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_emit_enforces_causal_hop_limit_and_sliding_rate_limit() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;

    let mut perms = ExtensionPermissions::minimal(ExtensionId::new("reactor")?);
    perms.signal_emit.insert("reactor".to_owned());
    gw.set_memory_token("tok-ext", TokenPolicy::extension(perms))?;

    let patch = control_on(
        &gw,
        "tok-op",
        "config.patch",
        json!({ "signal_max_hops": 2, "signal_max_emits_per_minute": 3 }),
    )
    .await;
    assert!(patch.ok, "{:?}", patch.payload);
    assert_eq!(patch.payload["config"]["signal_max_hops"], 2);
    assert_eq!(patch.payload["config"]["signal_max_emits_per_minute"], 3);

    // Hop 0 -> Hop 1 -> Hop 2 succeed and preserve correlation_id.
    let r0: proto::SignalEmitReceipt = serde_json::from_value(
        control_on(
            &gw,
            "tok-ext",
            "signal.emit",
            json!({ "name": "reactor.step", "payload": { "n": 0 } }),
        )
        .await
        .payload,
    )?;
    let r1: proto::SignalEmitReceipt = serde_json::from_value(
        control_on(
            &gw,
            "tok-ext",
            "signal.emit",
            json!({ "name": "reactor.step", "payload": { "n": 1 }, "parent_signal_id": r0.id }),
        )
        .await
        .payload,
    )?;
    let r2: proto::SignalEmitReceipt = serde_json::from_value(
        control_on(
            &gw,
            "tok-ext",
            "signal.emit",
            json!({ "name": "reactor.step", "payload": { "n": 2 }, "parent_signal_id": r1.id }),
        )
        .await
        .payload,
    )?;
    assert_eq!((r0.hop, r1.hop, r2.hop), (0, 1, 2));
    assert_eq!(r1.correlation_id, r0.id);
    assert_eq!(r2.correlation_id, r0.id);

    // 4th emit within same minute trips deterministic rate limiter (`signal_rate_limited`) with exact retry_after_secs.
    let limited = control_on(
        &gw,
        "tok-ext",
        "signal.emit",
        json!({ "name": "reactor.step", "payload": {} }),
    )
    .await;
    assert!(!limited.ok && limited.payload["code"] == "signal_rate_limited");
    assert!(limited.payload["retry_after_secs"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(h.kernel.metrics().snapshot().signal_rate_limited_total, 1);
    assert_eq!(
        h.kernel.metrics().snapshot().custom_signals_emitted_total,
        3
    );

    // Clearing extension runtime state resets the signal rate-limit window immediately (P1-7).
    gw.clear_extension_runtime_state(&ExtensionId::new("reactor")?);
    let after_clear = control_on(
        &gw,
        "tok-ext",
        "signal.emit",
        json!({ "name": "reactor.step", "payload": { "after_clear": true } }),
    )
    .await;
    assert!(after_clear.ok, "{:?}", after_clear.payload);

    // Advance ManualClock past 60s window -> now Hop 3 trips `signal_hop_limit_exceeded`.
    h.clock.advance_ms(61_000);
    let hop_err = control_on(
        &gw,
        "tok-ext",
        "signal.emit",
        json!({ "name": "reactor.step", "payload": {}, "parent_signal_id": r2.id }),
    )
    .await;
    assert!(!hop_err.ok && hop_err.payload["code"] == "signal_hop_limit_exceeded");
    assert_eq!(h.kernel.metrics().snapshot().signal_hop_rejected_total, 1);

    // Unknown parent_signal_id is rejected cleanly.
    let bogus = control_on(
        &gw,
        "tok-ext",
        "signal.emit",
        json!({ "name": "reactor.step", "payload": {}, "parent_signal_id": "sig_nonexistent" }),
    )
    .await;
    assert!(!bogus.ok && bogus.payload["code"] == "invalid_argument");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hardening_transcript_gating_and_static_slot_quotas() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;

    // P1-9: Signal-only extension without TimelineRead is denied Events/Stream/all but allowed Bots.
    let mut watcher_perms = ExtensionPermissions::minimal(ExtensionId::new("watcher")?);
    watcher_perms.upcalls.insert(UpcallKind::Signal);
    gw.set_memory_token("tok-watch", TokenPolicy::extension(watcher_perms))?;
    let watch_src = proto::event::Source::new(SourceId::new("ext:watcher")?, "extension");
    assert!(
        gw.connect_extension(
            "tok-watch",
            ExtensionRegistration::new(watch_src.clone()).with_signal_filter(SignalFilter::all()),
        )
        .await
        .is_err()
    );
    let (w_sess, _w_rx, _) = gw
        .connect_extension(
            "tok-watch",
            ExtensionRegistration::new(watch_src)
                .with_signal_filter(SignalFilter::topics([SignalTopic::Bots])),
        )
        .await?;
    assert!(
        gw.handle_extension_frame(
            &w_sess,
            ExtensionClientFrame::SignalSubscribe {
                filter: Some(SignalFilter::topics([SignalTopic::Events])),
            },
        )
        .await
        .is_err()
    );
    w_sess.disconnect();

    // P1-6 & P2-3 & P2-6: StaticSlot preserves exposure on content-only update, enforces ext quota,
    // and returns extension-scoped slots_count.
    let op_put = control_on(
        gw,
        "tok-op",
        "slot.put",
        json!({ "slot_id": "persona", "content": "v1", "exposure": "foreground" }),
    )
    .await;
    assert!(op_put.ok);
    let op_update = control_on(
        gw,
        "tok-op",
        "slot.put",
        json!({ "slot_id": "persona", "content": "v2" }),
    )
    .await;
    assert!(op_update.ok && op_update.payload["exposure"] == "foreground");

    assert_eq!(
        kernel::KernelConfig::default().max_static_slot_bytes,
        96 * 1024
    );

    let mut prompt_perms = ExtensionPermissions::minimal(ExtensionId::new("prompter")?);
    prompt_perms.syscalls.insert(SyscallScope::Prompt);
    gw.set_memory_token("tok-prompt", TokenPolicy::extension(prompt_perms))?;
    let ext_put = control_on(
        gw,
        "tok-prompt",
        "slot.put",
        json!({ "slot_id": "notes", "content": "hi" }),
    )
    .await;
    assert!(ext_put.ok);
    assert_eq!(ext_put.payload["slots_count"], 1);
    let exact_16k = control_on(
        gw,
        "tok-prompt",
        "slot.put",
        json!({
            "slot_id": "profile",
            "content": "x".repeat(proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION - 2),
        }),
    )
    .await;
    assert!(exact_16k.ok);
    assert_eq!(exact_16k.payload["slots_count"], 2);
    let over_by_one_byte = control_on(
        gw,
        "tok-prompt",
        "slot.put",
        json!({
            "slot_id": "profile",
            "content": "x".repeat(proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION - 1),
        }),
    )
    .await;
    assert!(!over_by_one_byte.ok && over_by_one_byte.payload["code"] == "invalid_argument");
    let too_big = control_on(
        gw,
        "tok-prompt",
        "slot.put",
        json!({
            "slot_id": "huge",
            "content": "x".repeat(proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION),
        }),
    )
    .await;
    assert!(!too_big.ok && too_big.payload["code"] == "invalid_argument");
    Ok(())
}

async fn setup_alpha_beta_extensions(
    gw: &Arc<kernel::gateway::Gateway>,
) -> std::result::Result<
    (
        kernel::gateway::ExtensionSession,
        tokio::sync::mpsc::Receiver<ExtensionServerFrame>,
        kernel::gateway::ExtensionSession,
        tokio::sync::mpsc::Receiver<ExtensionServerFrame>,
    ),
    Box<dyn std::error::Error>,
> {
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;
    for (ext, tok) in [("alpha", "tok-a"), ("beta", "tok-b")] {
        let mut perms = ExtensionPermissions::minimal(ExtensionId::new(ext)?);
        perms.upcalls = [UpcallKind::Control, UpcallKind::Signal]
            .into_iter()
            .collect();
        perms.control_provide.insert(ext.to_owned());
        perms.control_call.insert("*".to_owned());
        perms.signal_emit.insert(ext.to_owned());
        gw.set_memory_token(tok, TokenPolicy::extension(perms))?;
    }
    let (sess_a, mut rx_a, _) = gw
        .connect_extension(
            "tok-a",
            ExtensionRegistration::new(proto::event::Source::new(
                SourceId::new("ext:alpha")?,
                "extension",
            ))
            .with_control_services(["alpha"]),
        )
        .await?;
    let (sess_b, mut rx_b, _) = gw
        .connect_extension(
            "tok-b",
            ExtensionRegistration::new(proto::event::Source::new(
                SourceId::new("ext:beta")?,
                "extension",
            ))
            .with_control_services(["beta"]),
        )
        .await?;
    let _ = rx_a.recv().await;
    let _ = rx_b.recv().await;
    Ok((sess_a, rx_a, sess_b, rx_b))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hardening_cross_channel_causal_hops_and_self_call_guard() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    let (sess_a, _rx_a, sess_b, mut rx_b) = setup_alpha_beta_extensions(&gw).await?;
    let _ = control_on(
        &gw,
        "tok-op",
        "config.patch",
        json!({ "signal_max_hops": 1 }),
    )
    .await;

    // P1-8: Self-call without parent_call_id returns ControlCycleDetected immediately.
    let self_call = control_on(&gw, "tok-a", "alpha.ping", json!({})).await;
    assert!(!self_call.ok && self_call.payload["code"] == "control_cycle_detected");

    // P1-2: Root signal -> ControlInvoke carries parent_signal_id -> beta emits hop 1.
    let root_sig: proto::SignalEmitReceipt = serde_json::from_value(
        control_on(
            &gw,
            "tok-a",
            "signal.emit",
            json!({ "name": "alpha.start", "payload": {} }),
        )
        .await
        .payload,
    )?;
    let gw_call = Arc::clone(&gw);
    let root_sig_id = root_sig.id.clone();
    let hop_task = tokio::spawn(async move {
        gw_call
            .handle_control(
                "tok-a",
                ControlRequest {
                    op: "beta.relay".to_owned(),
                    payload: json!({}),
                    parent_call_id: None,
                    parent_signal_id: Some(root_sig_id),
                },
                &kernel::CancelToken::new(),
            )
            .await
    });
    let Some(ExtensionServerFrame::ControlInvoke {
        call_id: b_cid,
        parent_signal_id: got_psid,
        ..
    }) = rx_b.recv().await
    else {
        return Err("expected beta ControlInvoke".into());
    };
    assert_eq!(got_psid.as_deref(), Some(root_sig.id.as_str()));

    let hop1_resp = gw
        .handle_control(
            "tok-b",
            ControlRequest {
                op: "signal.emit".to_owned(),
                payload: json!({ "name": "beta.relayed", "payload": {} }),
                parent_call_id: Some(b_cid.clone()),
                parent_signal_id: None,
            },
            &kernel::CancelToken::new(),
        )
        .await;
    assert!(hop1_resp.ok, "{:?}", hop1_resp.payload);
    let hop1: proto::SignalEmitReceipt = serde_json::from_value(hop1_resp.payload)?;
    assert_eq!(hop1.hop, 1);
    assert_eq!(hop1.correlation_id, root_sig.id);

    // P2-1: Returning error preserves real "beta.relay" (not "extension.remote").
    gw.handle_extension_frame(
        &sess_b,
        ExtensionClientFrame::ControlResult {
            call_id: b_cid,
            ok: false,
            payload: json!({ "code": "control_failed", "error": "boom" }),
        },
    )
    .await?;
    let relay_res = hop_task.await?;
    assert!(!relay_res.ok);
    assert!(
        relay_res.payload["error"]
            .as_str()
            .unwrap_or("")
            .contains("beta.relay")
    );
    sess_b.disconnect();
    sess_a.disconnect();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hardening_multihop_control_cancel_cascade() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let gw = Arc::clone(h.kernel.gateway());
    let (sess_a, mut rx_a, sess_b, mut rx_b) = setup_alpha_beta_extensions(&gw).await?;

    let outer_gw = Arc::clone(&gw);
    let cascade_cancel = kernel::CancelToken::new();
    let outer_cancel = cascade_cancel.clone();
    let outer_call = tokio::spawn(async move {
        outer_gw
            .handle_control(
                "tok-op",
                ControlRequest {
                    op: "alpha.outer".to_owned(),
                    payload: json!({}),
                    parent_call_id: None,
                    parent_signal_id: None,
                },
                &outer_cancel,
            )
            .await
    });
    let Some(ExtensionServerFrame::ControlInvoke {
        call_id: alpha_cid, ..
    }) = rx_a.recv().await
    else {
        return Err("expected alpha ControlInvoke".into());
    };
    let inner_gw = Arc::clone(&gw);
    let inner_call = tokio::spawn(async move {
        inner_gw
            .handle_control(
                "tok-a",
                ControlRequest {
                    op: "beta.inner".to_owned(),
                    payload: json!({}),
                    parent_call_id: Some(alpha_cid),
                    parent_signal_id: None,
                },
                &kernel::CancelToken::new(),
            )
            .await
    });
    let Some(ExtensionServerFrame::ControlInvoke {
        call_id: beta_cid, ..
    }) = rx_b.recv().await
    else {
        return Err("expected beta inner ControlInvoke".into());
    };
    cascade_cancel.cancel();
    let beta_cancel_frame = tokio::time::timeout(Duration::from_secs(10), rx_b.recv()).await?;
    assert_eq!(
        beta_cancel_frame,
        Some(ExtensionServerFrame::ControlCancel { call_id: beta_cid })
    );
    let _ = outer_call.await?;
    let inner_res = inner_call.await?;
    assert!(!inner_res.ok && inner_res.payload["code"] == "cancelled");
    sess_b.disconnect();
    sess_a.disconnect();
    Ok(())
}

struct StubSupervisor {
    supervised_id: ExtensionId,
}

#[async_trait::async_trait]
impl kernel::gateway::ExtensionSupervisor for StubSupervisor {
    fn list_supervised(&self) -> Vec<proto::ExtensionSummary> {
        vec![self.sample_summary()]
    }

    fn get_supervised(&self, id: &ExtensionId) -> Option<proto::ExtensionDetail> {
        (id == &self.supervised_id).then(|| proto::ExtensionDetail {
            summary: self.sample_summary(),
            manifest: None,
            installed_at_ms: Some(1_700_000_000_000),
            stderr_tail: vec!["sensitive-daemon-line".to_owned()],
        })
    }

    fn is_supervised(&self, id: &ExtensionId) -> bool {
        id == &self.supervised_id
    }

    async fn install(
        &self,
        _: proto::ExtensionInstallRequest,
    ) -> kernel::Result<proto::ExtensionInstallResult> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }

    async fn remove(
        &self,
        _: &ExtensionId,
        _: bool,
    ) -> kernel::Result<proto::ExtensionRemoveResult> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }

    async fn set_enabled(
        &self,
        _: &ExtensionId,
        _: bool,
        _: bool,
    ) -> kernel::Result<proto::ExtensionSummary> {
        Ok(self.sample_summary())
    }

    async fn reload(&self, _: &ExtensionId) -> kernel::Result<proto::ExtensionSummary> {
        Ok(self.sample_summary())
    }

    async fn rollback(
        &self,
        _: &ExtensionId,
        _: bool,
    ) -> kernel::Result<proto::ExtensionRollbackResult> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }

    fn dependency_graph(&self) -> kernel::Result<proto::ExtensionDependencyGraphView> {
        Ok(proto::ExtensionDependencyGraph::default().to_view())
    }

    fn lockfile(&self) -> kernel::Result<proto::ExtensionLockfile> {
        Ok(proto::ExtensionLockfile {
            schema_version: proto::EXTENSION_LOCKFILE_SCHEMA_VERSION,
            generated_at_ms: 0,
            api_level: proto::wire::EXTENSION_API_LEVEL,
            platform: proto::current_platform_target(),
            extensions: Vec::new(),
        })
    }

    fn trust_list(&self) -> kernel::Result<proto::ExtensionTrustStore> {
        Ok(proto::ExtensionTrustStore::default())
    }

    async fn trust_add(
        &self,
        _: proto::ExtensionTrustAddRequest,
    ) -> kernel::Result<proto::TrustedKeyRecord> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }

    async fn trust_remove(&self, _: &str) -> kernel::Result<bool> {
        Ok(false)
    }

    async fn trust_record_watermark(&self, _: &str, sequence: u64) -> kernel::Result<u64> {
        Ok(sequence)
    }

    async fn config_get(&self, _: &ExtensionId) -> kernel::Result<proto::ExtensionConfigView> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }

    async fn config_patch(
        &self,
        _: proto::ExtensionConfigPatchRequest,
    ) -> kernel::Result<proto::ExtensionConfigPatchResult> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }

    async fn config_self(&self, _: &ExtensionId) -> kernel::Result<proto::ExtensionConfigSnapshot> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }

    async fn config_test(
        &self,
        _: &ExtensionId,
        _: kernel::gateway::ControlContext,
    ) -> kernel::Result<proto::ExtensionConfigTestResult> {
        Err(kernel::KernelError::InvalidArgument("stub".to_owned()))
    }
}

impl StubSupervisor {
    fn sample_summary(&self) -> proto::ExtensionSummary {
        proto::ExtensionSummary {
            id: self.supervised_id.clone(),
            package: None,
            name: Some("Local Supervised".to_owned()),
            description: Some("Supervised extension summary".to_owned()),
            version: Some("0.1.0".to_owned()),
            platform: None,
            api_level: Some(proto::wire::EXTENSION_API_LEVEL),
            connected: false,
            epoch: None,
            last_seen_at: None,
            control_namespaces: Vec::new(),
            interfaces: Vec::new(),
            signal_contracts: Vec::new(),
            provides: Vec::new(),
            requires: Vec::new(),
            permissions: ExtensionPermissions::minimal(self.supervised_id.clone()),
            management: proto::ExtensionManagement::Supervised {
                enabled: true,
                state: proto::ExtensionRuntimeState::Running,
                pid: Some(4242),
                restarts: 0,
                config_revision: 0,
                missing_config: Vec::new(),
                missing_dependencies: Vec::new(),
                rollback_available: false,
                last_error: None,
            },
        }
    }
}

#[tokio::test]
async fn unified_ext_directory_external_peers_interfaces_and_gc() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;

    // 1. Even with NO ExtensionSupervisor attached, `control.list` advertises `ext`.
    let ext_svc = gw
        .list_control_services()
        .into_iter()
        .find(|s| s.namespace == proto::EXT_CONTROL_NAMESPACE)
        .ok_or("expected native ext service in control.list")?;
    assert_eq!(
        ext_svc.interface,
        Some(proto::InterfaceContract::parse("ext@1.0")?)
    );

    // 2. Minting a persisted external extension token surfaces it immediately BEFORE first connect.
    let mut mac_perms = ExtensionPermissions::minimal(ExtensionId::new("mac-ws")?);
    mac_perms.upcalls.insert(UpcallKind::Control);
    mac_perms.control_provide.insert("mac-ws-exec".to_owned());
    let created = gw
        .create_token(proto::permissions::CreateTokenRequest {
            source_id: SourceId::new("ext:mac-ws")?,
            planes: proto::permissions::PlaneAccess {
                data: false,
                control: true,
                extension: true,
            },
            label: Some("Eric MacBook".to_owned()),
            ttl_secs: None,
            extension: Some(mac_perms),
        })
        .await?;

    let pre = control_on(gw, "tok-op", "ext.list", json!({})).await;
    assert!(
        pre.ok,
        "ext.list should succeed without supervisor: {pre:?}"
    );
    let pre_list: Vec<proto::ExtensionSummary> =
        serde_json::from_value(pre.payload["extensions"].clone())?;
    assert_eq!(pre_list.len(), 1);
    assert_eq!(pre_list[0].id.as_str(), "mac-ws");
    assert_eq!(pre_list[0].name.as_deref(), Some("Eric MacBook"));
    assert!(!pre_list[0].connected && pre_list[0].last_seen_at.is_none());
    assert!(matches!(
        &pre_list[0].management,
        proto::ExtensionManagement::External { persisted: true, token_ids }
            if token_ids == &vec![created.summary.id.clone()]
    ));

    // 3. Handshake persists self-description + interface; filters and `control.list` reflect it.
    let ws_iface = proto::InterfaceContract::parse("workspace@1.0")?;
    let reg = ExtensionRegistration::new(proto::event::Source::new(
        SourceId::new("ext:mac-ws")?,
        "extension",
    ))
    .with_name("MacBook Workspace")
    .with_description("Remote macOS workspace execution sandbox")
    .with_version("0.2.0")
    .with_platform("macos-aarch64")
    .with_control_services([proto::ControlServiceSpec::new("mac-ws-exec")
        .with_interface(ws_iface.clone())
        .with_description("Remote Mac workspace")]);
    let (sess, mut rx, _) = gw.connect_extension(&created.token, reg).await?;
    let _ = rx.recv().await;

    let work_svc = gw
        .list_control_services()
        .into_iter()
        .find(|s| s.namespace == "mac-ws-exec")
        .ok_or("expected mac-ws-exec control service")?;
    assert_eq!(work_svc.interface, Some(ws_iface.clone()));

    let filtered = control_on(
        gw,
        "tok-op",
        "ext.list",
        json!({ "interface": "workspace", "connected": true }),
    )
    .await;
    assert!(filtered.ok, "filtered ext.list failed: {filtered:?}");
    let ws_list: Vec<proto::ExtensionSummary> =
        serde_json::from_value(filtered.payload["extensions"].clone())?;
    assert_eq!(ws_list.len(), 1);
    assert_eq!(ws_list[0].name.as_deref(), Some("MacBook Workspace"));
    assert_eq!(
        ws_list[0].description.as_deref(),
        Some("Remote macOS workspace execution sandbox")
    );
    assert_eq!(ws_list[0].version.as_deref(), Some("0.2.0"));
    assert_eq!(ws_list[0].platform.as_deref(), Some("macos-aarch64"));
    assert_eq!(ws_list[0].control_namespaces, vec!["mac-ws-exec"]);
    assert_eq!(ws_list[0].interfaces, vec![ws_iface.clone()]);
    assert!(ws_list[0].connected && ws_list[0].last_seen_at.is_some());

    let no_match = control_on(gw, "tok-op", "ext.list", json!({ "interface": "browser" })).await;
    assert_eq!(no_match.payload["extensions"], json!([]));
    let bad_filter = control_on(
        gw,
        "tok-op",
        "ext.list",
        json!({ "interface": "BAD_IFACE" }),
    )
    .await;
    assert!(!bad_filter.ok && bad_filter.payload["code"] == "invalid_argument");

    // 4. Disconnect retains offline peer metadata in RAM & StateStore.
    sess.disconnect();
    verify_offline_peer_redaction_and_gc(&h, &created.summary.id, &ws_iface).await
}

async fn verify_offline_peer_redaction_and_gc(
    h: &TestHarness,
    mac_token_id: &str,
    ws_iface: &proto::InterfaceContract,
) -> TestResult {
    let gw = h.kernel.gateway();
    let offline_detail: proto::ExtensionDetail = serde_json::from_value(
        control_on(gw, "tok-op", "ext.get", json!({ "id": "mac-ws" }))
            .await
            .payload["extension"]
            .clone(),
    )?;
    assert!(!offline_detail.summary.connected && offline_detail.summary.epoch.is_none());
    assert_eq!(offline_detail.summary.interfaces, vec![ws_iface.clone()]);
    assert!(offline_detail.manifest.is_none() && offline_detail.installed_at_ms.is_none());

    // 5. With supervisor attached: extension caller can read `ext.list`/`ext.get` with `stderr_tail`
    //    redacted, cannot mutate, and supervision ops on External return explicit invalid_argument.
    let stub: Arc<dyn kernel::gateway::ExtensionSupervisor> = Arc::new(StubSupervisor {
        supervised_id: ExtensionId::new("local-mem")?,
    });
    gw.attach_extension_supervisor(Arc::downgrade(&stub));

    let obs_perms = ExtensionPermissions::minimal(ExtensionId::new("observer")?);
    gw.set_memory_token("tok-obs", TokenPolicy::extension(obs_perms))?;

    let op_local: proto::ExtensionDetail = serde_json::from_value(
        control_on(gw, "tok-op", "ext.get", json!({ "id": "local-mem" }))
            .await
            .payload["extension"]
            .clone(),
    )?;
    assert_eq!(op_local.stderr_tail, vec!["sensitive-daemon-line"]);

    let ext_local: proto::ExtensionDetail = serde_json::from_value(
        control_on(gw, "tok-obs", "ext.get", json!({ "id": "local-mem" }))
            .await
            .payload["extension"]
            .clone(),
    )?;
    assert!(
        ext_local.stderr_tail.is_empty(),
        "extension caller must receive redacted stderr_tail"
    );
    let ext_disable = control_on(gw, "tok-obs", "ext.disable", json!({ "id": "local-mem" })).await;
    assert!(!ext_disable.ok && ext_disable.payload["code"] == "unauthorized");

    let op_disable_ext = control_on(gw, "tok-op", "ext.disable", json!({ "id": "mac-ws" })).await;
    assert!(
        !op_disable_ext.ok
            && op_disable_ext.payload["code"] == "invalid_argument"
            && op_disable_ext.payload["error"]
                .as_str()
                .is_some_and(|m| m.contains("externally managed")),
        "expected external-only rejection, got {op_disable_ext:?}"
    );

    // 6. Revoking mac-ws's last token GCs both directory visibility and StateStore peer record.
    assert!(
        h.state.get("kernel:ext:peer:mac-ws").await?.is_some(),
        "expected persisted peer metadata prior to token revocation"
    );
    assert!(gw.revoke_token(mac_token_id).await?);
    assert!(
        h.state.get("kernel:ext:peer:mac-ws").await?.is_none(),
        "revoking last external token must GC kernel:ext:peer:<id>"
    );
    let gone = control_on(gw, "tok-op", "ext.get", json!({ "id": "mac-ws" })).await;
    assert!(!gone.ok && gone.payload["code"] == "not_found");
    drop(stub);
    Ok(())
}

#[tokio::test]
async fn extension_registration_validates_description_bounds_and_control_chars() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;
    let perms = ExtensionPermissions::minimal(ExtensionId::new("desc-guard")?);
    gw.set_memory_token("tok-desc", TokenPolicy::extension(perms))?;

    let source = proto::event::Source::new(SourceId::new("ext:desc-guard")?, "extension");

    // 1. Description exceeding 512 bytes is rejected cleanly.
    let too_long = ExtensionRegistration::new(source.clone()).with_description("a".repeat(513));
    assert!(matches!(
        gw.connect_extension("tok-desc", too_long).await,
        Err(KernelError::InvalidArgument(_))
    ));

    // 2. Description containing control characters (newline, NUL, etc.) is rejected cleanly.
    let ctrl_char = ExtensionRegistration::new(source.clone()).with_description("line1\nline2");
    assert!(matches!(
        gw.connect_extension("tok-desc", ctrl_char).await,
        Err(KernelError::InvalidArgument(_))
    ));

    // 3. Whitespace-only description normalizes cleanly to `None` in `ext.get`.
    let blank = ExtensionRegistration::new(source).with_description("   \t  ");
    let (sess, mut rx, _) = gw.connect_extension("tok-desc", blank).await?;
    let _ = rx.recv().await;
    let detail: proto::ExtensionDetail = serde_json::from_value(
        control_on(gw, "tok-op", "ext.get", json!({ "id": "desc-guard" }))
            .await
            .payload["extension"]
            .clone(),
    )?;
    assert_eq!(detail.summary.description, None);
    sess.disconnect();
    Ok(())
}

type CapturedBeforeInfer = (Option<u64>, Vec<proto::event::Source>);

struct CaptureBeforeInferHook {
    captured: Arc<std::sync::Mutex<Vec<CapturedBeforeInfer>>>,
}

#[async_trait]
impl Hook for CaptureBeforeInferHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        if let HookInput::BeforeInfer(payload) = input {
            self.captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((payload.turn_id, payload.trigger_sources));
        }
        Ok(HookOutput::BeforeInfer(
            proto::hook::BeforeInferOutput::default(),
        ))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_error_emits_turn_finished_and_before_infer_exposes_turn_id_and_sources()
-> TestResult {
    let h = TestHarness::new();
    let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
    h.kernel.hooks().register(
        "test-capture",
        HookMeta::new("capture_bi_turn", HookPoint::BeforeInfer)
            .with_on_error(HookFailurePolicy::FailOpen),
        Arc::new(CaptureBeforeInferHook {
            captured: Arc::clone(&captured),
        }),
    )?;

    let mut sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Turns]));

    let sid = SourceId::new("cli:err-check")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-err-check", TokenPolicy::full(sid.clone()))?;
    let (session, _rx) = h.kernel.gateway().connect_data(
        "tok-err-check",
        proto::event::Source::new(sid.clone(), "cli"),
    )?;
    send_text_frame(&h, &session, "err1", "trigger failing turn").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            kernel::OracleErrorKind::AuthFailed,
            "simulated provider outage",
        )),
    );

    let _step_res = h.kernel.step().await;

    let seen_bi = captured
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(seen_bi.len(), 1);
    let (bi_turn_id, bi_sources) = &seen_bi[0];
    let turn_id = bi_turn_id.ok_or("BeforeInferPayload must carry turn_id")?;
    assert!(
        bi_sources.iter().any(|s| s.id == sid && s.kind == "cli"),
        "BeforeInferPayload must expose trigger_sources: {bi_sources:?}"
    );

    let mut matched_finish = false;
    while let Some(SignalRecv::Signal(sig)) = sub.try_recv() {
        if let Signal::TurnFinished {
            actor: proto::Actor::Foreground,
            turn_id: fin_tid,
            aborted: true,
            final_event_id: None,
        } = sig.as_ref()
            && *fin_tid == turn_id
        {
            matched_finish = true;
        }
    }
    assert!(
        matched_finish,
        "finish_error must emit Signal::TurnFinished matching BeforeInfer turn_id={turn_id}"
    );
    Ok(())
}
