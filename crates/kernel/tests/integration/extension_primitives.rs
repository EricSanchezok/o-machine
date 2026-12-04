// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end verification of Layer 1's symmetric `4 Upcalls x 5 Syscalls` microkernel primitives:
//! `HookRegistry` (all 4 boundaries, `Heartbeat` HITL approval, `FailClosed`, DLP redaction),
//! `ObserveBus`, least-privilege `ExtensionPermissions` Syscalls, remote namespace ownership, and
//! zero `Arc` reference cycles on `Kernel` drop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use kernel::KernelError;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext};
use kernel::gateway::{ControlNamespace, TokenPolicy};
use kernel::hook::{
    AfterCapabilityOutput, BeforeCapabilityVerdict, BeforeInputVerdict, Hook, HookContext,
    HookFailurePolicy, HookMeta, HookPoint,
};
use kernel::observe::ObserveRecv;
use kernel::store::{EventStore, SecretStore as _, Timeline};
use kernel::telemetry::Telemetry;
use proto::capability::{CapabilityExposure, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part};
use proto::hook::{HookInput, HookOutput};
use proto::observe::{ObserveEvent, ObserveFilter, ObserveTopic};
use proto::wire::ControlRequest;
use proto::{ExtensionPermissions, SourceId, SyscallAccess, UpcallAccess, Value};
use serde_json::json;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, call_turn, send_text_frame, text_turn};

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
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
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

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> kernel::Result<Vec<Part>> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        let msg = args.get("msg").and_then(Value::as_str).unwrap_or("default");
        Ok(vec![Part::text(format!("TOOL_OUT:{msg}"))])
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
    let events = h.events.tail(Timeline::Channel(sid.as_str()), 4).await?;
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
            },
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
            exposure: CapabilityExposure::Foreground,
            claim: None,
            instructions: None,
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
                proto::capability::CapabilityCall {
                    call_id: "call_rw".to_owned(),
                    name: "tools__run".to_owned(),
                    args: json!({ "mode": "rewrite" }),
                },
                proto::capability::CapabilityCall {
                    call_id: "call_cache".to_owned(),
                    name: "tools__run".to_owned(),
                    args: json!({ "mode": "cache" }),
                },
                proto::capability::CapabilityCall {
                    call_id: "call_deny".to_owned(),
                    name: "tools__run".to_owned(),
                    args: json!({ "mode": "deny" }),
                },
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    // Only the rewritten call actually executed the underlying tool (cache & deny skipped it).
    assert_eq!(invocations.load(Ordering::SeqCst), 1);

    // Verify Tape has all 3 paired CapabilityResults AND zero raw secrets leaked into EventStore!
    let fg_events = h.events.tail(Timeline::Foreground, 16).await?;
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
    cancelled_seen: Arc<AtomicBool>,
}

#[async_trait]
impl Hook for HeartbeatApprovalHook {
    async fn call(&self, _input: HookInput, ctx: HookContext) -> kernel::Result<HookOutput> {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn before_capability_heartbeat_approval_extends_timeout_and_honors_cancel() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let invocations = Arc::new(AtomicUsize::new(0));
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ops".to_owned(),
            exposure: CapabilityExposure::Foreground,
            claim: None,
            instructions: None,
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
    h.kernel.hooks().register(
        "approval",
        HookMeta::new("hitl", HookPoint::BeforeCapability)
            .with_timeout_ms(80)
            .with_on_error(HookFailurePolicy::FailClosed)
            .with_heartbeat(true),
        Arc::new(HeartbeatApprovalHook {
            wait_ms: 5_000,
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

    tokio::time::sleep(Duration::from_millis(70)).await;
    let cancel_resp = h
        .kernel
        .gateway()
        .handle_control(
            "tok-hitl",
            ControlRequest {
                op: "timeline.cancel".to_owned(),
                payload: json!({}),
            },
        )
        .await;
    assert!(cancel_resp.ok);
    let _ = step_task.await??;
    assert!(cancelled_seen.load(Ordering::SeqCst));
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observe_bus_emits_events_turns_usage_and_stream_without_blocking() -> TestResult {
    let h = TestHarness::new();
    let mut sub = h.kernel.observe().subscribe(ObserveFilter::all());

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

    while let Some(ObserveRecv::Event(ev)) = sub.try_recv() {
        match ev {
            ObserveEvent::EventAppended { .. } => saw_event = true,
            ObserveEvent::UsageRecorded { actor, .. } if actor == "foreground" => saw_usage = true,
            ObserveEvent::Stream { .. } => saw_stream = true,
            ObserveEvent::TurnFinished { aborted: false, .. } => saw_turn_finished = true,
            _ => {}
        }
    }
    assert!(saw_event && saw_usage && saw_stream && saw_turn_finished);

    // Verify topic-only subscription skips unrelated topics cleanly.
    let mut usage_only = h
        .kernel
        .observe()
        .subscribe(ObserveFilter::topics([ObserveTopic::Usage]));
    h.oracle
        .push_step("utility", ScriptedStep::turn(text_turn("summary")));
    let infer_resp = h
        .kernel
        .gateway()
        .handle_control(
            "tok-obs2",
            ControlRequest {
                op: "inference.generate".to_owned(),
                payload: json!({ "prompt": "summarize" }),
            },
        )
        .await;
    assert!(infer_resp.ok);
    assert!(matches!(
        usage_only.try_recv(),
        Some(ObserveRecv::Event(ObserveEvent::UsageRecorded { .. }))
    ));
    Ok(())
}

struct DummyControlNs;

#[async_trait]
impl ControlNamespace for DummyControlNs {
    async fn handle(&self, action: &str, payload: Value) -> kernel::Result<Value> {
        Ok(json!({ "action": action, "echo": payload }))
    }
}

async fn ctrl(
    gw: &kernel::gateway::Gateway,
    token: &str,
    op: &str,
    payload: Value,
) -> proto::wire::ControlResponse {
    gw.handle_control(
        token,
        ControlRequest {
            op: op.to_owned(),
            payload,
        },
    )
    .await
}

fn demo_extension_policy(ext_src: SourceId) -> TokenPolicy {
    let mut perms = ExtensionPermissions::minimal("demo");
    perms.upcalls = UpcallAccess::FULL;
    perms.syscalls = SyscallAccess::FULL;
    perms.control_namespaces = vec!["demo".to_owned()];
    TokenPolicy::extension(ext_src, perms)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syscalls_enforce_least_privilege_storage_prompt_secrets_and_inference() -> TestResult {
    let h = TestHarness::new();
    let ext_src = SourceId::new("ext:demo")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-ext", demo_extension_policy(ext_src))?;
    let gw = h.kernel.gateway();

    // 1. Storage Syscall: allowed under `ext:demo:*`, denied outside prefix.
    assert!(
        ctrl(
            gw,
            "tok-ext",
            "state.set",
            json!({ "key": "ext:demo:k1", "value": "v1" })
        )
        .await
        .ok
    );
    let bad_set = ctrl(
        gw,
        "tok-ext",
        "state.set",
        json!({ "key": "kernel:auth:token:x", "value": "pwn" }),
    )
    .await;
    assert!(!bad_set.ok);
    assert_eq!(bad_set.payload["code"], "unauthorized");

    // 2. Prompt Syscall: isolated `ext:demo:*` static slot.
    assert!(
        ctrl(
            gw,
            "tok-ext",
            "slot.put",
            json!({ "slot_id": "ext:demo:rules", "content": "rule A" })
        )
        .await
        .ok
    );
    assert!(
        !ctrl(
            gw,
            "tok-ext",
            "slot.put",
            json!({ "slot_id": "other:rules", "content": "pwn" })
        )
        .await
        .ok
    );

    // 3. Secrets Syscall: isolated to namespace `demo` and denied cross-namespace.
    assert!(
        ctrl(
            gw,
            "tok-ext",
            "secret.set",
            json!({ "key": "api_key", "value": "s3cr3t" })
        )
        .await
        .ok
    );
    let got_secret = ctrl(gw, "tok-ext", "secret.get", json!({ "key": "api_key" })).await;
    assert!(got_secret.ok);
    assert_eq!(got_secret.payload["value"], "s3cr3t");
    assert_eq!(h.secrets.list_keys("demo").await?, vec!["api_key"]);
    assert!(
        !ctrl(
            gw,
            "tok-ext",
            "secret.get",
            json!({ "namespace": "other", "key": "api_key" })
        )
        .await
        .ok
    );

    // 4. Inference Syscall: defaults to `utility_model` and attributes Telemetry to `ext:demo`.
    h.oracle
        .push_step("utility", ScriptedStep::turn(text_turn("distilled")));
    let infer_res = ctrl(
        gw,
        "tok-ext",
        "inference.generate",
        json!({ "prompt": "extract" }),
    )
    .await;
    assert!(infer_res.ok);
    assert_eq!(infer_res.payload["text"], "distilled");
    let usage = h
        .telemetry
        .query_usage(0, i64::MAX, Some("ext:demo"), 8)
        .await?;
    assert_eq!(usage.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syscalls_protect_timeline_blobs_remote_namespaces_and_drop_without_arc_cycles()
-> TestResult {
    let h = TestHarness::new();
    let ext_src = SourceId::new("ext:demo")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-ext", demo_extension_policy(ext_src.clone()))?;
    let gw = h.kernel.gateway();

    // Timeline Syscall refuses spoofed `source_id` and blocks admin-only ops.
    assert!(
        !gw.handle_control(
            "tok-ext",
            ControlRequest {
                op: "timeline.submit".to_owned(),
                payload: json!({
                    "source_id": "cli:victim",
                    "parts": [{ "type": "text", "text": "spoof" }]
                }),
            },
        )
        .await
        .ok
    );
    assert!(
        !gw.handle_control(
            "tok-ext",
            ControlRequest {
                op: "token.list".to_owned(),
                payload: json!({}),
            },
        )
        .await
        .ok
    );

    // Extension without `storage` bit cannot upload blobs.
    gw.set_memory_token(
        "tok-locked",
        TokenPolicy::extension(
            SourceId::new("ext:locked")?,
            ExtensionPermissions::minimal("locked"),
        ),
    )?;
    assert!(
        gw.upload_blob("tok-locked", BlobData::new("text/plain", None, "x"))
            .await
            .is_err()
    );

    // Remote ControlNamespace ownership & epoch teardown + zero Arc leaks on Kernel drop.
    gw.register_remote_control_namespace(ext_src.clone(), 1, "demo", Arc::new(DummyControlNs))?;
    let ns_res = gw
        .handle_control(
            "tok-ext",
            ControlRequest {
                op: "demo.ping".to_owned(),
                payload: json!({ "ok": true }),
            },
        )
        .await;
    assert!(ns_res.ok);
    assert_eq!(gw.unregister_remote_control_namespaces(&ext_src, 99), 0);
    assert_eq!(gw.unregister_remote_control_namespaces(&ext_src, 1), 1);

    let weak_hooks = Arc::downgrade(h.kernel.hooks());
    let weak_observe = Arc::downgrade(h.kernel.observe());
    let weak_gw = Arc::downgrade(h.kernel.gateway());
    drop(h);
    assert!(weak_hooks.upgrade().is_none());
    assert!(weak_observe.upgrade().is_none());
    assert!(weak_gw.upgrade().is_none());
    Ok(())
}
