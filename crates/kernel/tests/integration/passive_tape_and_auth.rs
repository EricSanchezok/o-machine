// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for passive tape persistence (`event.append`, `SyscallScope::TimelineAppend`,
//! Turn-boundary `foreground_tape_lock`, Foreground upcall re-entrancy guards) and the unified
//! auth revocation signal funnel (`SignalTopic::Auth` / `Signal::TokenRevoked`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::capability::{Capability, CapabilityGroupMeta, InvokeContext};
use kernel::gateway::TokenPolicy;
use kernel::signal::{SignalRecv, SignalSubscription};
use kernel::store::{BlobStore as _, EventStore as _, Timeline};
use kernel::{CancelToken, KernelError};
use proto::capability::{AgentExposure, CapabilitySpec, InterruptPolicy};
use proto::control::{EventAppendReceipt, EventAppendRequest, EventAppendRole};
use proto::event::{BlobData, EventKind, EventStream, Part, Source};
use proto::hook::{BeforeInferOutput, HookMeta, HookOutput, HookPoint};
use proto::permissions::{
    CreateTokenRequest, ExtensionPermissions, PlaneAccess, RotateTokenRequest, SyscallScope,
    UpcallKind,
};
use proto::signal::{Signal, SignalFilter, SignalTopic, TokenRevocationReason};
use proto::wire::{
    ControlRequest, ControlResponse, DataServerFrame, EXTENSION_PROTOCOL_VERSION,
    ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame,
};
use proto::{ExtensionId, Map, SourceId, Value};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, call_turn, text_turn};

fn scoped_ext_policy(
    ext_id: &str,
    label: Option<&str>,
    upcalls: &[UpcallKind],
    syscalls: &[SyscallScope],
    hook_points: &[HookPoint],
) -> Result<TokenPolicy, Box<dyn std::error::Error>> {
    let mut perms = ExtensionPermissions::minimal(ExtensionId::new(ext_id)?);
    perms.upcalls.extend(upcalls.iter().copied());
    perms.syscalls.extend(syscalls.iter().copied());
    perms.hook_points.extend(hook_points.iter().copied());
    let mut policy = TokenPolicy::extension(perms);
    policy.label = label.map(str::to_owned);
    Ok(policy)
}

async fn call_control(h: &TestHarness, token: &str, op: &str, payload: Value) -> ControlResponse {
    h.kernel
        .gateway()
        .handle_control(
            token,
            ControlRequest {
                op: op.to_owned(),
                payload,
                parent_call_id: None,
                parent_signal_id: None,
            },
            &CancelToken::new(),
        )
        .await
}

fn err_code(resp: &ControlResponse) -> Option<&str> {
    resp.payload.get("code").and_then(Value::as_str)
}

async fn expect_standalone_event_signal(sub: &mut SignalSubscription, expected_id: u64) {
    match sub.recv().await {
        SignalRecv::Signal(sig) => match sig.as_ref() {
            Signal::EventAppended { event, standalone } => {
                assert_eq!(event.id, expected_id);
                assert!(*standalone);
            }
            other => panic!("unexpected signal: {other:?}"),
        },
        other => panic!("unexpected recv: {other:?}"),
    }
}

async fn append_ok(
    h: &TestHarness,
    token: &str,
    payload: Value,
) -> Result<EventAppendReceipt, Box<dyn std::error::Error>> {
    let resp = call_control(h, token, "event.append", payload).await;
    assert!(resp.ok, "unexpected error: {:?}", resp.payload);
    Ok(serde_json::from_value(resp.payload)?)
}

fn register_append_ext(
    h: &TestHarness,
    token: &str,
    ext_id: &str,
    label: Option<&str>,
    syscalls: &[SyscallScope],
) -> TestResult {
    h.kernel
        .gateway()
        .set_memory_token(token, scoped_ext_policy(ext_id, label, &[], syscalls, &[])?)?;
    Ok(())
}

#[tokio::test]
async fn event_append_channel_persists_pins_and_broadcasts_without_waking_foreground() -> TestResult
{
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    register_append_ext(
        &h,
        "tok-voice",
        "voice",
        Some("Voice Bridge"),
        &[SyscallScope::TimelineAppend, SyscallScope::Storage],
    )?;
    gw.set_memory_token(
        "tok-voice-viewer",
        TokenPolicy::data_only(SourceId::new("ext:voice")?),
    )?;
    let (_session, mut data_rx) = gw.connect_data(
        "tok-voice-viewer",
        Source::new(SourceId::new("ext:voice")?, "voice"),
    )?;
    let mut sig_sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Events]));

    let blob_id = h
        .blobs
        .put(BlobData::new(
            "audio/ogg",
            Some("clip.ogg".to_owned()),
            b"ogg".as_slice(),
        ))
        .await?;
    let u_receipt = append_ok(
        &h,
        "tok-voice",
        json!({
            "timeline": "channel:ext:voice",
            "role": "user",
            "parts": [
                { "type": "text", "text": "Reschedule Friday flight to Saturday" },
                { "type": "blob", "id": blob_id, "mime": "audio/ogg", "name": "clip.ogg" }
            ],
            "source_kind": "voice",
            "idempotency_key": "voice-u1"
        }),
    )
    .await?;
    let a_receipt = append_ok(
        &h,
        "tok-voice",
        json!({
            "timeline": "channel:ext:voice",
            "role": "assistant",
            "parts": [{ "type": "text", "text": "Sure, switching your flight—" }],
            "source_kind": "voice",
            "interrupted": true,
            "idempotency_key": "voice-a1"
        }),
    )
    .await?;
    let dup_receipt = append_ok(
        &h,
        "tok-voice",
        json!({
            "timeline": "channel:ext:voice",
            "role": "assistant",
            "parts": [{ "type": "text", "text": "duplicate ignored" }],
            "interrupted": true,
            "idempotency_key": "voice-a1"
        }),
    )
    .await?;
    assert!(u_receipt.created && a_receipt.created && a_receipt.event_id > u_receipt.event_id);
    assert!(!dup_receipt.created && dup_receipt.event_id == a_receipt.event_id);
    assert_eq!(h.kernel.foreground_inbox().len(), 0);
    assert_eq!(h.oracle.recorded_requests().len(), 0);
    assert_eq!(
        h.events.list_since(Timeline::Foreground, 0, 10).await?,
        Vec::new()
    );

    match (data_rx.try_recv()?, data_rx.try_recv()?) {
        (DataServerFrame::Event { event: e1 }, DataServerFrame::Event { event: e2 }) => {
            assert!(matches!(e1.kind, EventKind::User { .. }) && !e1.interrupted);
            assert!(matches!(e2.kind, EventKind::Assistant(_)) && e2.interrupted);
        }
        other => panic!("expected two Event frames, got {other:?}"),
    }
    assert!(data_rx.try_recv().is_err());

    expect_standalone_event_signal(&mut sig_sub, u_receipt.event_id).await;
    expect_standalone_event_signal(&mut sig_sub, a_receipt.event_id).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), sig_sub.recv())
            .await
            .is_err()
    );

    h.clock.advance_ms(100_000_000);
    assert_eq!(h.kernel.sweep_expired_blobs().await?, 0);
    assert_eq!(h.blobs.get(&blob_id).await?.bytes.as_ref(), b"ogg");
    Ok(())
}

#[tokio::test]
async fn event_append_enforces_scope_ownership_and_payload_invariants() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token(
        "tok-voice",
        scoped_ext_policy("voice", None, &[], &[SyscallScope::TimelineAppend], &[])?,
    )?;
    gw.set_memory_token(
        "tok-submit-only",
        scoped_ext_policy("cron", None, &[], &[SyscallScope::TimelineSubmit], &[])?,
    )?;

    let denied = call_control(
        &h,
        "tok-submit-only",
        "event.append",
        json!({ "timeline": "channel:ext:cron", "role": "user", "parts": [{ "type": "text", "text": "x" }] }),
    )
    .await;
    assert_eq!(err_code(&denied), Some("unauthorized"));

    let foreign = call_control(
        &h,
        "tok-voice",
        "event.append",
        json!({ "timeline": "channel:cli:mac", "role": "user", "parts": [{ "type": "text", "text": "x" }] }),
    )
    .await;
    assert_eq!(err_code(&foreign), Some("unauthorized"));

    for bad in [
        json!({ "timeline": "bot:bot_1", "role": "user", "parts": [{ "type": "text", "text": "x" }] }),
        json!({ "timeline": "channel:ext:voice", "role": "user", "interrupted": true, "parts": [{ "type": "text", "text": "x" }] }),
        json!({ "timeline": "channel:ext:voice", "role": "user", "parts": [{ "type": "text", "text": "   " }] }),
        json!({ "timeline": "channel:ext:voice", "source_id": "ext:voice:room1", "role": "user", "parts": [{ "type": "text", "text": "x" }] }),
        json!({ "timeline": "foreground", "role": "assistant", "parts": [{ "type": "text", "text": "forged" }] }),
        json!({ "timeline": "foreground", "role": "user", "interrupted": true, "parts": [{ "type": "text", "text": "x" }] }),
    ] {
        let r = call_control(&h, "tok-voice", "event.append", bad).await;
        assert_eq!(err_code(&r), Some("invalid_argument"));
    }
    Ok(())
}

fn recorded_user_texts(h: &TestHarness) -> Vec<String> {
    h.oracle.recorded_requests()[0]
        .items
        .iter()
        .filter_map(|item| match item {
            EventKind::User { parts } => parts.first().and_then(Part::as_text).map(str::to_owned),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn event_append_foreground_records_attributed_context_and_isolates_idempotency() -> TestResult
{
    let h = TestHarness::new();
    register_append_ext(
        &h,
        "tok-voice",
        "voice",
        Some("Voice Bridge"),
        &[SyscallScope::TimelineAppend],
    )?;
    register_append_ext(
        &h,
        "tok-browser",
        "browser",
        Some("Browser"),
        &[SyscallScope::TimelineAppend],
    )?;
    h.kernel
        .gateway()
        .set_memory_token("tok-cli", TokenPolicy::full(SourceId::new("cli:mac")?))?;

    let rec1 = append_ok(
        &h,
        "tok-voice",
        json!({
            "timeline": "foreground",
            "role": "user",
            "parts": [{ "type": "text", "text": "User: Never book aisle seats." }],
            "source_kind": "voice",
            "idempotency_key": "shared-key-1",
            "meta": { "label": "Spoofed Label" }
        }),
    )
    .await?;
    let rec2 = append_ok(
        &h,
        "tok-browser",
        json!({
            "timeline": "foreground",
            "role": "user",
            "parts": [{ "type": "text", "text": "Human completed 2FA login in Live View." }],
            "source_kind": "browser",
            "idempotency_key": "shared-key-1"
        }),
    )
    .await?;
    let rec1_dup = append_ok(
        &h,
        "tok-voice",
        json!({
            "timeline": "foreground",
            "role": "user",
            "parts": [{ "type": "text", "text": "ignored" }],
            "idempotency_key": "shared-key-1"
        }),
    )
    .await?;
    assert!(rec1.created && rec2.created && rec1.event_id != rec2.event_id);
    assert!(!rec1_dup.created && rec1_dup.event_id == rec1.event_id);

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 10).await?;
    assert_eq!(fg_events.len(), 2);
    let src = fg_events[0].source.as_ref().ok_or("missing source")?;
    assert_eq!(
        src.meta.get("label").and_then(Value::as_str),
        Some("Voice Bridge")
    );
    let EventKind::User { parts } = &fg_events[0].kind else {
        panic!("expected User event");
    };
    assert!(
        parts[0]
            .as_text()
            .ok_or("expected text")?
            .starts_with("[source: ext:voice (voice, \"Voice Bridge\", recorded)]\n")
    );
    assert_eq!(h.oracle.recorded_requests().len(), 0);

    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("Noted.")));
    let _ = call_control(
        &h,
        "tok-cli",
        "timeline.submit",
        json!({ "parts": [{ "type": "text", "text": "What seat do I prefer?" }] }),
    )
    .await;
    let _ = h.kernel.step().await?;

    let rendered = recorded_user_texts(&h);
    assert!(
        rendered
            .iter()
            .any(|s| s.contains("Never book aisle seats."))
    );
    assert!(
        rendered
            .iter()
            .any(|s| s.contains("2FA login in Live View"))
    );
    Ok(())
}

struct BarrierCapability {
    spec: CapabilitySpec,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl Capability for BarrierCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        _args: Value,
        _ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(kernel::capability::CapabilityOutput::text("barrier-done"))
    }
}

fn register_barrier_capability(
    h: &TestHarness,
    entered: &Arc<Notify>,
    release: &Arc<Notify>,
) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "barrier".to_owned(),
            exposure: AgentExposure::Foreground,
            claim: Some("barrier test".to_owned()),
            instructions: None,
        },
        vec![Arc::new(BarrierCapability {
            spec: CapabilitySpec {
                name: "wait".to_owned(),
                description: "block until released".to_owned(),
                params_schema: json!({ "type": "object" }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            entered: Arc::clone(entered),
            release: Arc::clone(release),
        })],
    )?;
    Ok(())
}

#[tokio::test]
async fn event_append_foreground_serializes_at_turn_boundary_and_cancels_cleanly() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    register_barrier_capability(&h, &entered, &release)?;

    gw.set_memory_token("tok-cli", TokenPolicy::full(SourceId::new("cli:mac")?))?;
    gw.set_memory_token(
        "tok-voice",
        scoped_ext_policy("voice", None, &[], &[SyscallScope::TimelineAppend], &[])?,
    )?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("call_barrier_1", "barrier__wait", json!({}))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("turn finished")));

    let _ = call_control(
        &h,
        "tok-cli",
        "timeline.submit",
        json!({ "parts": [{ "type": "text", "text": "run barrier" }] }),
    )
    .await;
    let kernel_bg = Arc::clone(&h.kernel);
    let turn_task = tokio::spawn(async move { kernel_bg.step().await });
    entered.notified().await;

    let abort_token = CancelToken::new();
    let gw_cancel = Arc::clone(gw);
    let abort_clone = abort_token.clone();
    let voice_source = Source::new(SourceId::new("ext:voice")?, "voice");
    let cancelled_append = tokio::spawn(async move {
        gw_cancel
            .append_event(
                EventStream::Foreground,
                EventAppendRequest {
                    timeline: "foreground".to_owned(),
                    role: EventAppendRole::User,
                    parts: vec![Part::text("should cancel")],
                    source_kind: Some("voice".to_owned()),
                    source_id: None,
                    interrupted: false,
                    idempotency_key: None,
                    meta: Map::new(),
                },
                voice_source,
                &abort_clone,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    abort_token.cancel();
    assert!(matches!(
        cancelled_append.await?,
        Err(KernelError::Cancelled)
    ));

    let gw_append = Arc::clone(gw);
    let append_task = tokio::spawn(async move {
        gw_append
            .handle_control(
                "tok-voice",
                ControlRequest {
                    op: "event.append".to_owned(),
                    payload: json!({
                        "timeline": "foreground",
                        "role": "user",
                        "parts": [{ "type": "text", "text": "after-turn passive note" }],
                        "source_kind": "voice"
                    }),
                    parent_call_id: None,
                    parent_signal_id: None,
                },
                &CancelToken::new(),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(!append_task.is_finished());

    release.notify_one();
    let _ = turn_task.await??;
    assert!(append_task.await?.ok);

    let tape = h.events.list_since(Timeline::Foreground, 0, 20).await?;
    assert_eq!(tape.len(), 5);
    assert!(matches!(tape[1].kind, EventKind::Assistant(ref t) if !t.calls.is_empty()));
    assert!(matches!(tape[2].kind, EventKind::CapabilityResult { .. }));
    assert!(matches!(tape[3].kind, EventKind::Assistant(ref t) if t.calls.is_empty()));
    assert!(matches!(tape[4].kind, EventKind::User { .. }));
    Ok(())
}

#[tokio::test]
async fn event_append_foreground_rejects_reentrant_hook_call_immediately() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-cli", TokenPolicy::full(SourceId::new("cli:mac")?))?;
    gw.set_memory_token(
        "tok-reentrant",
        scoped_ext_policy(
            "reentrant",
            None,
            &[UpcallKind::Hook],
            &[SyscallScope::TimelineAppend],
            &[HookPoint::BeforeInfer],
        )?,
    )?;
    let reg = ExtensionRegistration {
        protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
        source: Source::new(SourceId::new("ext:reentrant")?, "extension"),
        capability_groups: Vec::new(),
        skills: Vec::new(),
        hooks: vec![HookMeta::new("reentrant_hook", HookPoint::BeforeInfer)],
        control_services: Vec::new(),
        signal_specs: Vec::new(),
        signal_filter: None,
    };
    let (ext_session, mut ext_rx, _) = gw.connect_extension("tok-reentrant", reg).await?;
    let _registered = ext_rx.recv().await;

    let gw_hook = Arc::clone(gw);
    let captured_err = Arc::new(tokio::sync::Mutex::new(None::<String>));
    let err_slot = Arc::clone(&captured_err);
    let ext_driver = tokio::spawn(async move {
        while let Some(frame) = ext_rx.recv().await {
            if let ExtensionServerFrame::HookInvoke { call_id, .. } = frame {
                let re_resp = gw_hook
                    .handle_control(
                        "tok-reentrant",
                        ControlRequest {
                            op: "event.append".to_owned(),
                            payload: json!({
                                "timeline": "foreground",
                                "role": "user",
                                "parts": [{ "type": "text", "text": "deadlock attempt" }]
                            }),
                            parent_call_id: None,
                            parent_signal_id: None,
                        },
                        &CancelToken::new(),
                    )
                    .await;
                if !re_resp.ok {
                    let code = err_code(&re_resp).unwrap_or("unknown");
                    let msg = re_resp
                        .payload
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    *err_slot.lock().await = Some(format!("{code}: {msg}"));
                }
                let _ = gw_hook
                    .handle_extension_frame(
                        &ext_session,
                        ExtensionClientFrame::HookResult {
                            call_id,
                            output: Some(HookOutput::BeforeInfer(BeforeInferOutput::default())),
                            error: None,
                        },
                    )
                    .await;
                break;
            }
        }
    });

    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("hook done")));
    let _ = call_control(
        &h,
        "tok-cli",
        "timeline.submit",
        json!({ "parts": [{ "type": "text", "text": "trigger hook" }] }),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(3), h.kernel.step()).await??;
    ext_driver.await?;
    let captured = captured_err.lock().await.clone();
    assert!(
        captured
            .as_deref()
            .is_some_and(|m| m.starts_with("invalid_argument:") && m.contains("re-entrant")),
        "expected immediate re-entrancy rejection, got {captured:?}"
    );
    Ok(())
}

async fn next_auth_signal(
    sub: &mut SignalSubscription,
) -> Result<(String, SourceId, TokenRevocationReason, bool), Box<dyn std::error::Error>> {
    let recv = tokio::time::timeout(Duration::from_secs(2), sub.recv()).await?;
    match recv {
        SignalRecv::Signal(sig) => match sig.as_ref() {
            Signal::TokenRevoked {
                token_id,
                source_id,
                reason,
                has_other_active_tokens,
            } => Ok((
                token_id.clone(),
                source_id.clone(),
                *reason,
                *has_other_active_tokens,
            )),
            other => Err(format!("expected TokenRevoked, got {other:?}").into()),
        },
        other => Err(format!("expected Signal, got {other:?}").into()),
    }
}

async fn connect_auth_watcher(
    h: &TestHarness,
) -> Result<(kernel::gateway::ExtensionSession, SignalSubscription), Box<dyn std::error::Error>> {
    let gw = h.kernel.gateway();
    gw.set_memory_token(
        "tok-realtime-ext",
        scoped_ext_policy("realtime", None, &[UpcallKind::Signal], &[], &[])?,
    )?;
    let reg = ExtensionRegistration {
        protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
        source: Source::new(SourceId::new("ext:realtime")?, "extension"),
        capability_groups: Vec::new(),
        skills: Vec::new(),
        hooks: Vec::new(),
        control_services: Vec::new(),
        signal_specs: Vec::new(),
        signal_filter: Some(SignalFilter::topics([SignalTopic::Auth])),
    };
    let (session, mut rx, sig_sub) = gw.connect_extension("tok-realtime-ext", reg).await?;
    let _registered = rx.recv().await;
    Ok((session, sig_sub.ok_or("expected Auth signal subscription")?))
}

#[tokio::test]
async fn token_revocation_funnel_covers_revoke_rotate_and_grace_expiry() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let (_session, mut sub) = connect_auth_watcher(&h).await?;
    let iphone = SourceId::new("dev:iphone")?;

    let t1 = gw
        .create_token(CreateTokenRequest {
            source_id: iphone.clone(),
            planes: PlaneAccess::FULL,
            label: None,
            ttl_secs: None,
            extension: None,
        })
        .await?;
    let t2 = gw
        .create_token(CreateTokenRequest {
            source_id: iphone.clone(),
            planes: PlaneAccess::FULL,
            label: None,
            ttl_secs: None,
            extension: None,
        })
        .await?;

    assert!(gw.revoke_token(&t1.summary.id).await?);
    assert_eq!(
        next_auth_signal(&mut sub).await?,
        (
            t1.summary.id.clone(),
            iphone.clone(),
            TokenRevocationReason::Revoked,
            true
        )
    );

    let rotated = gw
        .rotate_token(
            &t2.summary.id,
            RotateTokenRequest {
                id: Some(t2.summary.id.clone()),
                ttl_secs: None,
                grace_secs: Some(0),
            },
        )
        .await?;
    assert_eq!(
        next_auth_signal(&mut sub).await?,
        (
            t2.summary.id.clone(),
            iphone.clone(),
            TokenRevocationReason::Rotated,
            true
        )
    );

    let rotated_grace = gw
        .rotate_token(
            &rotated.summary.id,
            RotateTokenRequest {
                id: Some(rotated.summary.id.clone()),
                ttl_secs: None,
                grace_secs: Some(10),
            },
        )
        .await?;
    h.clock.advance_ms(11_000);
    assert_eq!(gw.purge_expired_tokens().await?, 1);
    assert_eq!(
        next_auth_signal(&mut sub).await?,
        (
            rotated.summary.id.clone(),
            iphone.clone(),
            TokenRevocationReason::Expired,
            true
        )
    );

    assert!(gw.revoke_token(&rotated_grace.summary.id).await?);
    assert_eq!(
        next_auth_signal(&mut sub).await?,
        (
            rotated_grace.summary.id.clone(),
            iphone,
            TokenRevocationReason::Revoked,
            false
        )
    );
    Ok(())
}

#[tokio::test]
async fn token_revocation_funnel_covers_replace_memory_and_ttl_expiry() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let (_session, mut sub) = connect_auth_watcher(&h).await?;

    let ipad = SourceId::new("dev:ipad")?;
    gw.put_token("dev_ipad", "secret-v1", TokenPolicy::full(ipad.clone()))
        .await?;
    gw.put_token("dev_ipad", "secret-v2", TokenPolicy::full(ipad.clone()))
        .await?;
    assert_eq!(
        next_auth_signal(&mut sub).await?,
        (
            "dev_ipad".to_owned(),
            ipad,
            TokenRevocationReason::Replaced,
            true
        )
    );

    let sensor = SourceId::new("dev:sensor")?;
    gw.set_memory_token("mem-secret-1", TokenPolicy::data_only(sensor.clone()))?;
    gw.set_memory_token("mem-secret-1", TokenPolicy::full(sensor.clone()))?;
    let (mem_id, mem_src, mem_reason, mem_other) = next_auth_signal(&mut sub).await?;
    assert!(mem_id.starts_with("mem:") && mem_src == sensor && mem_other);
    assert_eq!(mem_reason, TokenRevocationReason::Replaced);

    assert!(gw.revoke_memory_token("mem-secret-1"));
    assert_eq!(
        next_auth_signal(&mut sub).await?,
        (mem_id, sensor, TokenRevocationReason::Revoked, false)
    );

    let watch = SourceId::new("dev:watch")?;
    let exp_tok = gw
        .create_token(CreateTokenRequest {
            source_id: watch.clone(),
            planes: PlaneAccess::DATA_ONLY,
            label: None,
            ttl_secs: Some(60),
            extension: None,
        })
        .await?;
    h.clock.advance_ms(61_000);
    assert_eq!(gw.purge_expired_tokens().await?, 1);
    assert_eq!(
        next_auth_signal(&mut sub).await?,
        (
            exp_tok.summary.id.clone(),
            watch,
            TokenRevocationReason::Expired,
            false
        )
    );
    Ok(())
}
