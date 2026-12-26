// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for `CapabilityGroup` Stage-1 exposure gates, `<group>__<tool>` encoding,
//! `Zone 0B` claims / `Zone B0C` instructions, remote epoch superseding, sliding `Heartbeat`,
//! and oversized output offloading via `read_blob`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use kernel::KernelError;
use kernel::capability::{
    Caller, Capability, CapabilityGroupMeta, CapabilityOutput, InvokeContext,
};
use kernel::store::{BlobStore, EventStore, Timeline};
use proto::Value;
use proto::capability::{
    AgentExposure, CapabilityCall, CapabilityGroup, CapabilitySpec, InterruptPolicy,
    decode_capability_name, is_valid_group_name,
};
use proto::event::{AssistantTurn, EventKind, Part, Priority, Source};
use proto::wire::{ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, concat_parts_text, send_priority_frame,
    send_text_frame, text_turn,
};

fn simple_spec(name: &str) -> CapabilitySpec {
    CapabilitySpec {
        name: name.to_owned(),
        description: format!("{name} tool"),
        params_schema: json!({"type": "object"}),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    }
}

fn register_test_exposure_groups(h: &TestHarness) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ui-prefs".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: simple_spec("theme"),
            output: "dark".to_owned(),
        })],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "minecraft".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("3D voxel building and mining".to_owned()),
            instructions: Some("Always check inventory before mining.".to_owned()),
            requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: simple_spec("mine"),
            output: "mined diamond".to_owned(),
        })],
    )?;
    Ok(())
}

fn spawn_remote_shell_worker(
    gw: Arc<kernel::gateway::Gateway>,
    live_sess: kernel::gateway::ExtensionSession,
    mut live_rx: tokio::sync::mpsc::Receiver<ExtensionServerFrame>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Consume initial Registered handshake confirmation frame.
        let _ = live_rx.recv().await;
        if let Some(ExtensionServerFrame::CapabilityInvoke { call_id, .. }) = live_rx.recv().await {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let _ = gw
                    .handle_extension_frame(
                        &live_sess,
                        ExtensionClientFrame::CapabilityProgress {
                            call_id: call_id.clone(),
                            message: Some("compiling...".to_owned()),
                        },
                    )
                    .await;
            }
            let big = "LINE_DATA_0123456789\n".repeat(10);
            let _ = gw
                .handle_extension_frame(
                    &live_sess,
                    ExtensionClientFrame::CapabilityResult {
                        call_id,
                        parts: vec![Part::text(big)],
                        is_error: false,
                    },
                )
                .await;
        }
    })
}

#[tokio::test]
async fn stage1_exposure_isolates_tools_injects_claims_and_rejects_unauthorized_calls() -> TestResult
{
    let h = TestHarness::new();
    register_test_exposure_groups(&h)?;

    let (session, _rx) = h.connect_channel("cli:a", "cli", "tok-a")?;
    send_text_frame(&h, &session, "k1", "start mc").await?;

    // Foreground tries hallucinating a Bot-only tool (`minecraft__mine`), gets unauthorized error,
    // then spawns a Bot properly.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("bad_1", "minecraft__mine", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "sp_1",
            "spawn",
            json!({
                "name": "mc-bot",
                "role": "Minecraft builder",
                "text": "mine 1 block"
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("spawned")));
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("b_1", "minecraft__mine", json!({}))),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("mined")));

    h.kernel.step().await?;
    h.wait_until_bots_idle().await;

    let reqs = h.oracle.recorded_requests();
    let fg_first = reqs
        .iter()
        .find(|r| r.model == "foreground")
        .ok_or("missing fg req")?;
    assert!(
        fg_first
            .capability_names
            .contains(&"ui-prefs__theme".to_owned())
    );
    assert!(fg_first.capability_names.contains(&"spawn".to_owned()));
    assert!(fg_first.capability_names.contains(&"send".to_owned()));
    assert!(
        !fg_first
            .capability_names
            .contains(&"minecraft__mine".to_owned())
    );

    let fg_sys = concat_parts_text(&fg_first.system);
    assert!(fg_sys.contains("one brief update per request"));
    assert!(fg_sys.contains("status: staged") && fg_sys.contains("<revocation_note>"));
    assert!(fg_sys.contains("only if the latest request still needs it"));
    assert!(fg_sys.contains("minecraft"));
    assert!(fg_sys.contains("3D voxel building and mining"));
    assert!(!fg_sys.contains("Always check inventory before mining."));

    // Second Foreground step saw `is_error: true` on the unauthorized `minecraft__mine` call.
    let fg_second = reqs
        .iter()
        .filter(|r| r.model == "foreground")
        .nth(1)
        .ok_or("missing fg step 2")?;
    assert!(fg_second.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "bad_1"
    )));

    let bot_first = reqs
        .iter()
        .find(|r| r.model == "bot")
        .ok_or("missing bot req")?;
    assert!(
        bot_first
            .capability_names
            .contains(&"minecraft__mine".to_owned())
    );
    assert!(bot_first.capability_names.contains(&"talk".to_owned()));
    assert!(!bot_first.capability_names.contains(&"send".to_owned()));
    assert!(
        !bot_first
            .capability_names
            .contains(&"ui-prefs__theme".to_owned())
    );
    let bot_sys = concat_parts_text(&bot_first.system);
    assert!(bot_sys.contains("Honor requested notifications"));
    assert!(bot_sys.contains("one unsolicited update per assignment"));
    assert!(!bot_sys.contains("status: staged") && !bot_sys.contains("`send`"));
    assert!(bot_sys.contains("Always check inventory before mining."));
    Ok(())
}

#[tokio::test]
async fn bot_without_talk_keeps_notification_discipline_without_report_instructions() -> TestResult
{
    use kernel::bot::BotSender;
    use proto::policy::{BotPolicy, BotPolicyLayer, PolicyRule};

    let h = TestHarness::new();
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("done")));
    let policy = BotPolicy {
        layers: [(
            "isolated".to_owned(),
            BotPolicyLayer {
                capabilities: Some(PolicyRule::deny_all()),
                ..BotPolicyLayer::default()
            },
        )]
        .into(),
        ..BotPolicy::default()
    };
    h.kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("isolated", "Local review")
                .with_parts(vec![Part::text("review")])
                .with_policy(policy),
        )
        .await?;
    h.wait_until_bots_idle().await;
    let requests = h.oracle.recorded_requests();
    let request = requests.first().ok_or("missing bot request")?;
    let system = concat_parts_text(&request.system);
    assert!(!request.capability_names.iter().any(|name| name == "talk"));
    assert!(!system.contains("`talk`") && !system.contains("to: \"foreground\""));
    assert!(system.contains("Honor requested notifications"));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn remote_epoch_superseding_heartbeat_progress_and_blob_offload_work() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.capability_idle_timeout = Duration::from_millis(60);
    cfg.max_inline_result_bytes = 64;
    let h = Arc::new(TestHarness::with_config(cfg));

    let ext_id = proto::ExtensionId::new("lab")?;
    let node_id = ext_id.source_id();
    let node_src = Source::new(node_id, "extension");
    let mut perms = proto::ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel
        .gateway()
        .set_memory_token("tok-node", kernel::gateway::TokenPolicy::extension(perms))?;

    let group = CapabilityGroup {
        interface: None,
        name: "shell".to_owned(),
        exposure: AgentExposure::Both,
        claim: Some("Remote lab shell".to_owned()),
        instructions: None,
        entries: vec![simple_spec("exec")],
        requires: Vec::new(),
    };
    let (stale_sess, _stale_rx, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-node",
            ExtensionRegistration::new(node_src.clone())
                .with_capability_groups(vec![group.clone()]),
        )
        .await?;
    let (live_sess, live_rx, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-node",
            ExtensionRegistration::new(node_src).with_capability_groups(vec![group]),
        )
        .await?;
    // Dropping stale epoch session must NOT unregister `ext_lab_shell__exec` owned by `live_sess`.
    stale_sess.disconnect();
    assert!(
        h.kernel
            .capabilities()
            .online_capabilities()
            .iter()
            .any(|s| s.name == "ext_lab_shell__exec")
    );

    let worker = spawn_remote_shell_worker(Arc::clone(h.kernel.gateway()), live_sess, live_rx);

    let (session, _rx) = h.connect_channel("cli:a", "cli", "tok-a")?;
    send_text_frame(&h, &session, "k1", "run build").await?;

    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c1", "ext_lab_shell__exec", json!({}))),
    );
    // Step 2 inspects the offloaded Blob ID from Step 1's preview notice and calls `read_blob`.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let notice = ctx
                .items
                .iter()
                .rev()
                .find_map(|i| match i {
                    EventKind::CapabilityResult { parts, .. } => Some(concat_parts_text(parts)),
                    _ => None,
                })
                .unwrap_or_default();
            let blob_id = notice
                .split("ephemeral blob id=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("missing")
                .to_owned();
            call_turn(
                "c2",
                "read_blob",
                json!({ "id": blob_id, "offset": 0, "limit": 20 }),
            )
        })),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("inspected")));

    h.kernel.step().await?;
    worker.await?;

    let reqs = h.oracle.recorded_requests();
    let final_req = reqs.last().ok_or("missing final req")?;
    let read_out = final_req
        .items
        .iter()
        .rev()
        .find_map(|i| match i {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "c2" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing read_blob output")?;
    assert!(read_out.contains("LINE_DATA_0123456789"));
    Ok(())
}

struct GatedLocalCap {
    spec: CapabilitySpec,
    started: Arc<Notify>,
    release: Arc<Notify>,
    finished: Arc<AtomicBool>,
    output: String,
}

#[async_trait]
impl Capability for GatedLocalCap {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        _args: Value,
        ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        self.started.notify_one();
        if ctx
            .cancel
            .run_until_cancelled(self.release.notified())
            .await
            .is_none()
        {
            return Err(KernelError::Cancelled);
        }
        self.finished.store(true, Ordering::Release);
        Ok(kernel::capability::CapabilityOutput::text(
            self.output.clone(),
        ))
    }
}

struct PanicInLocksCap {
    spec: CapabilitySpec,
    about_to_panic: Arc<Notify>,
}

#[async_trait]
impl Capability for PanicInLocksCap {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    fn locks(&self, _args: &Value) -> Vec<String> {
        self.about_to_panic.notify_one();
        panic!("simulated lock interpolation panic");
    }

    async fn invoke(
        &self,
        _args: Value,
        _ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        Ok(kernel::capability::CapabilityOutput::text("unreachable"))
    }
}

struct DataPayloadCap {
    spec: CapabilitySpec,
    value: Value,
}

#[async_trait]
impl Capability for DataPayloadCap {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        _args: Value,
        _ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        Ok(kernel::capability::CapabilityOutput::ok(vec![Part::Data {
            kind: "json_rows".to_owned(),
            payload: self.value.clone(),
        }]))
    }
}

struct DetachableLocalCap {
    spec: CapabilitySpec,
    started: Arc<Notify>,
    release: Arc<Notify>,
    detach_seen: Arc<AtomicBool>,
    detach_notified: Arc<Notify>,
    cancel_seen: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    normal_output: String,
    detached_output: String,
    /// When set, waits for this notify after observing `ctx.detach` so tests can verify
    /// `turn_abort` still escalates to `ctx.cancel` mid-detach.
    hold_after_detach: Option<Arc<Notify>>,
}

#[async_trait]
impl Capability for DetachableLocalCap {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(
        &self,
        _args: Value,
        ctx: InvokeContext,
    ) -> kernel::Result<kernel::capability::CapabilityOutput> {
        self.started.notify_one();
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => {
                self.cancel_seen.store(true, Ordering::Release);
                Err(KernelError::Cancelled)
            }
            () = ctx.detach.cancelled() => {
                self.detach_seen.store(true, Ordering::Release);
                self.detach_notified.notify_one();
                if let Some(ref gate) = self.hold_after_detach {
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => {
                            self.cancel_seen.store(true, Ordering::Release);
                            return Err(KernelError::Cancelled);
                        }
                        () = gate.notified() => {}
                    }
                }
                Ok(kernel::capability::CapabilityOutput::text(
                    self.detached_output.clone(),
                ))
            }
            () = self.release.notified() => {
                self.finished.store(true, Ordering::Release);
                Ok(kernel::capability::CapabilityOutput::text(
                    self.normal_output.clone(),
                ))
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn remote_cooperative_detach_and_legacy_v010_fallback() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let ext_id = proto::ExtensionId::new("ci-runner")?;
    let node_id = ext_id.source_id();
    let node_src = Source::new(node_id, "extension");
    let mut perms = proto::ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel
        .gateway()
        .set_memory_token("tok-ci", kernel::gateway::TokenPolicy::extension(perms))?;
    let mut detach_spec = simple_spec("deploy");
    detach_spec.interrupt_policy = InterruptPolicy::Detach;
    let group = CapabilityGroup {
        interface: None,
        name: "build".to_owned(),
        exposure: AgentExposure::Both,
        claim: None,
        instructions: None,
        entries: vec![detach_spec],
        requires: Vec::new(),
    };
    let (cap_sess, mut cap_rx, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-ci",
            ExtensionRegistration::new(node_src.clone())
                .with_capability_groups(vec![group.clone()]),
        )
        .await?;
    let Some(ExtensionServerFrame::Registered { features, .. }) = cap_rx.recv().await else {
        return Err("expected Registered handshake frame".into());
    };
    assert!(
        features.contains(proto::ExtensionFeature::CapabilityDetach.as_str()),
        "modern extension must negotiate capability_detach"
    );

    let (session, _rx) = h.connect_channel("cli:det", "cli", "tok-det")?;

    // 1. Normal run (no interrupt): remote Detach waits and delivers real output.
    send_text_frame(&h, &session, "d1", "deploy v1").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("r1", "ext_ci-runner_build__deploy", json!({}))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("v1 deployed")));

    let gw = Arc::clone(h.kernel.gateway());
    let h_step = Arc::clone(&h);
    let step1 = tokio::spawn(async move { h_step.kernel.step().await });
    let Some(ExtensionServerFrame::CapabilityInvoke { call_id, .. }) = cap_rx.recv().await else {
        return Err("expected first remote CapabilityInvoke".into());
    };
    gw.handle_extension_frame(
        &cap_sess,
        ExtensionClientFrame::CapabilityResult {
            call_id,
            parts: vec![Part::text("deploy-v1-ok")],
            is_error: false,
        },
    )
    .await?;
    step1.await??;

    let step2_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .nth(1)
        .ok_or("missing second fg request")?;
    assert!(step2_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "r1" && concat_parts_text(parts) == "deploy-v1-ok"
    )));

    // 2. Modern extension interrupted via Urgent: receives CapabilityDetach (never Cancel) and
    //    returns its real structured background handle payload!
    send_text_frame(&h, &session, "d2", "deploy v2").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("r2", "ext_ci-runner_build__deploy", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("switched focus with handle")),
    );

    let h_step2 = Arc::clone(&h);
    let step2 = tokio::spawn(async move { h_step2.kernel.step().await });
    let Some(ExtensionServerFrame::CapabilityInvoke { call_id: cid2, .. }) = cap_rx.recv().await
    else {
        return Err("expected second remote CapabilityInvoke".into());
    };
    send_priority_frame(&h, &session, "d2-urg", "pivot now", Priority::Urgent).await?;
    let Some(ExtensionServerFrame::CapabilityDetach { call_id: det_id }) =
        tokio::time::timeout(Duration::from_secs(10), cap_rx.recv()).await?
    else {
        return Err("expected CapabilityDetach frame for negotiated extension".into());
    };
    assert_eq!(det_id, cid2);
    gw.handle_extension_frame(
        &cap_sess,
        ExtensionClientFrame::CapabilityResult {
            call_id: cid2,
            parts: vec![Part::text("state=running job_id=j2 handoff=detached")],
            is_error: false,
        },
    )
    .await?;
    step2.await??;

    let req_after_modern = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing post-detach fg request")?;
    assert!(req_after_modern.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "r2" && concat_parts_text(parts) == "state=running job_id=j2 handoff=detached"
    )));

    // 3. Hard turn_abort (Bot::stop) escalates from CapabilityDetach to CapabilityCancel!
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("rb1", "ext_ci-runner_build__deploy", json!({}))),
    );
    let bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new("ci-bot", "Run deploy")
                .with_parts(vec![Part::text("start deploy")]),
        )
        .await?;
    let Some(ExtensionServerFrame::CapabilityInvoke { call_id: cid_b, .. }) =
        tokio::time::timeout(Duration::from_secs(10), cap_rx.recv()).await?
    else {
        return Err("expected bot remote CapabilityInvoke".into());
    };
    // High triggers CapabilityDetach first...
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("status check")],
            Priority::High,
            None,
        )
        .await?;
    let Some(ExtensionServerFrame::CapabilityDetach { call_id: det_b }) =
        tokio::time::timeout(Duration::from_secs(10), cap_rx.recv()).await?
    else {
        return Err("expected CapabilityDetach on Bot Priority::High".into());
    };
    assert_eq!(det_b, cid_b);
    // ...then explicit Bot::stop escalates to hard CapabilityCancel while awaiting detach reply!
    h.kernel.bots().stop(&bot.id).await?;
    let Some(ExtensionServerFrame::CapabilityCancel { call_id: can_b }) =
        tokio::time::timeout(Duration::from_secs(10), cap_rx.recv()).await?
    else {
        return Err("expected CapabilityCancel escalation on Bot::stop".into());
    };
    assert_eq!(can_b, cid_b);
    drop(cap_sess);

    // 4. Legacy v0.1.0 extension omitting `capability_detach`: receives NO CapabilityDetach or
    //    CapabilityCancel frame on Urgent and falls back cleanly to `[detached]`.
    let (legacy_sess, mut legacy_rx, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-ci",
            ExtensionRegistration::new(node_src)
                .with_features(std::collections::BTreeSet::new())
                .with_capability_groups(vec![group]),
        )
        .await?;
    let Some(ExtensionServerFrame::Registered {
        features: legacy_features,
        ..
    }) = legacy_rx.recv().await
    else {
        return Err("expected legacy Registered frame".into());
    };
    assert!(!legacy_features.contains(proto::ExtensionFeature::CapabilityDetach.as_str()));

    send_text_frame(&h, &session, "d3", "deploy legacy").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("r3", "ext_ci-runner_build__deploy", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("handled legacy detach")),
    );
    let h_step3 = Arc::clone(&h);
    let step3 = tokio::spawn(async move { h_step3.kernel.step().await });
    let Some(ExtensionServerFrame::CapabilityInvoke { .. }) = legacy_rx.recv().await else {
        return Err("expected legacy CapabilityInvoke".into());
    };
    send_priority_frame(&h, &session, "d3-urg", "pivot legacy", Priority::Urgent).await?;
    step3.await??;

    assert!(
        legacy_rx.try_recv().is_err(),
        "legacy v0.1.0 extension must not receive CapabilityDetach or CapabilityCancel"
    );
    let final_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing final legacy fg request")?;
    assert!(final_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: true }
            if call_id == "r3" && concat_parts_text(parts).starts_with("[detached]")
    )));
    drop(legacy_sess);
    Ok(())
}

struct SuffixAfterHook;

#[async_trait]
impl kernel::hook::Hook for SuffixAfterHook {
    async fn call(
        &self,
        input: proto::hook::HookInput,
        _ctx: kernel::hook::HookContext,
    ) -> kernel::Result<proto::hook::HookOutput> {
        let proto::hook::HookInput::AfterCapability(mut payload) = input else {
            return Ok(proto::hook::HookOutput::AfterCapability(
                proto::hook::AfterCapabilityOutput::Keep,
            ));
        };
        if payload.is_error {
            return Ok(proto::hook::HookOutput::AfterCapability(
                proto::hook::AfterCapabilityOutput::Keep,
            ));
        }
        payload.parts.push(Part::text("after_ok"));
        Ok(proto::hook::HookOutput::AfterCapability(
            proto::hook::AfterCapabilityOutput::Replace {
                parts: payload.parts,
                is_error: Some(false),
            },
        ))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn local_cooperative_detach_priority_ladder_and_after_hook() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let atomic_started = Arc::new(Notify::new());
    let atomic_release = Arc::new(Notify::new());
    let atomic_done = Arc::new(AtomicBool::new(false));
    let cancel_started = Arc::new(Notify::new());
    let cancel_release = Arc::new(Notify::new());
    let cancel_done = Arc::new(AtomicBool::new(false));
    let detach_started = Arc::new(Notify::new());
    let detach_release = Arc::new(Notify::new());
    let detach_seen = Arc::new(AtomicBool::new(false));
    let detach_notified = Arc::new(Notify::new());
    let detach_cancel_seen = Arc::new(AtomicBool::new(false));
    let detach_done = Arc::new(AtomicBool::new(false));

    let mut atomic_spec = simple_spec("commit");
    atomic_spec.interrupt_policy = InterruptPolicy::Atomic;
    let mut cancel_spec = simple_spec("query");
    cancel_spec.interrupt_policy = InterruptPolicy::Cancel;
    let mut detach_spec = simple_spec("bg_job");
    detach_spec.interrupt_policy = InterruptPolicy::Detach;

    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ops".to_owned(),
            exposure: AgentExposure::Both,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(GatedLocalCap {
                spec: atomic_spec,
                started: Arc::clone(&atomic_started),
                release: Arc::clone(&atomic_release),
                finished: Arc::clone(&atomic_done),
                output: "atomic-committed".to_owned(),
            }),
            Arc::new(GatedLocalCap {
                spec: cancel_spec,
                started: Arc::clone(&cancel_started),
                release: Arc::clone(&cancel_release),
                finished: Arc::clone(&cancel_done),
                output: "query-completed".to_owned(),
            }),
            Arc::new(DetachableLocalCap {
                spec: detach_spec,
                started: Arc::clone(&detach_started),
                release: Arc::clone(&detach_release),
                detach_seen: Arc::clone(&detach_seen),
                detach_notified: Arc::clone(&detach_notified),
                cancel_seen: Arc::clone(&detach_cancel_seen),
                finished: Arc::clone(&detach_done),
                normal_output: "bg-finished".to_owned(),
                detached_output: "bg-detached-handle".to_owned(),
                hold_after_detach: None,
            }),
        ],
    )?;

    // Register an AfterCapability hook to prove cooperative Detach & Atomic outputs still
    // survive finalization even when Urgent cancelled `step_cancel`!
    h.kernel.hooks().register(
        "test",
        proto::hook::HookMeta::new("suffix_after", proto::hook::HookPoint::AfterCapability),
        Arc::new(SuffixAfterHook),
    )?;

    // --- Part A: Bot Priority::Normal does NOT detach; Priority::High detaches ONLY Detach
    //     without disturbing Cancel or Atomic! ---
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("c_atomic", "ops__commit", json!({})),
                CapabilityCall::new("c_cancel", "ops__query", json!({})),
                CapabilityCall::new("c_detach", "ops__bg_job", json!({})),
            ],
        }),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("answered high chat")));

    let bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            proto::control::BotSpawnRequest::new("ladder-bot", "Verify 4-tier priority ladder")
                .with_parts(vec![Part::text("start batch")]),
        )
        .await?;
    tokio::join!(
        atomic_started.notified(),
        cancel_started.notified(),
        detach_started.notified()
    );

    // Normal arrival must NOT trigger detach or cancel.
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("low-urgency fyi")],
            Priority::Normal,
            None,
        )
        .await?;
    tokio::task::yield_now().await;
    assert!(
        !detach_seen.load(Ordering::Acquire),
        "Priority::Normal must never trigger ctx.detach"
    );

    // High arrival triggers ONLY `ops__bg_job`'s ctx.detach; Cancel & Atomic keep running.
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("hey player question")],
            Priority::High,
            None,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(10), detach_notified.notified()).await?;
    assert!(detach_seen.load(Ordering::Acquire));
    assert!(!detach_cancel_seen.load(Ordering::Acquire));
    assert_eq!(h.kernel.metrics().snapshot().preempted_steps_total, 0);

    // Release Cancel and Atomic -> both complete normally!
    cancel_release.notify_one();
    atomic_release.notify_one();
    h.wait_until_bots_idle().await;
    assert!(atomic_done.load(Ordering::Acquire));
    assert!(cancel_done.load(Ordering::Acquire));
    assert!(!detach_done.load(Ordering::Acquire));

    let bot_reqs = h.oracle.recorded_requests();
    let second_bot_req = bot_reqs.last().ok_or("missing second bot step")?;
    assert!(second_bot_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "c_detach" && concat_parts_text(parts) == "bg-detached-handle\nafter_ok"
    )));
    assert!(second_bot_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "c_cancel" && concat_parts_text(parts) == "query-completed\nafter_ok"
    )));
    assert!(second_bot_req.items.iter().any(|item| matches!(
        item,
        EventKind::User { parts } if concat_parts_text(parts).contains("hey player question")
    )));

    // --- Part B: Priority::Urgent cancels Cancel, cooperatively detaches Detach (with
    //     AfterCapability preserved!), and lets Atomic finish! ---
    atomic_done.store(false, Ordering::Release);
    cancel_done.store(false, Ordering::Release);
    detach_seen.store(false, Ordering::Release);
    detach_cancel_seen.store(false, Ordering::Release);

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("u_atomic", "ops__commit", json!({})),
                CapabilityCall::new("u_cancel", "ops__query", json!({})),
                CapabilityCall::new("u_detach", "ops__bg_job", json!({})),
            ],
        }),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("handled urgent")));
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("start batch 2")],
            Priority::Normal,
            None,
        )
        .await?;
    tokio::join!(
        atomic_started.notified(),
        cancel_started.notified(),
        detach_started.notified()
    );

    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("urgent emergency")],
            Priority::Urgent,
            None,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(10), detach_notified.notified()).await?;
    assert!(detach_seen.load(Ordering::Acquire));
    atomic_release.notify_one();
    h.wait_until_bots_idle().await;

    assert!(atomic_done.load(Ordering::Acquire));
    assert!(!cancel_done.load(Ordering::Acquire));
    assert!(!detach_cancel_seen.load(Ordering::Acquire));

    let final_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing post-urgent bot step")?;
    assert!(final_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "u_atomic" && concat_parts_text(parts) == "atomic-committed\nafter_ok"
    )));
    assert!(final_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "u_cancel"
    )));
    assert!(final_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "u_detach" && concat_parts_text(parts) == "bg-detached-handle\nafter_ok"
    )));

    // --- Part C: Priority::High must NOT interrupt an in-flight `Oracle::infer` call! ---
    let preempted_before_llm = h.kernel.metrics().snapshot().preempted_steps_total;
    let infer_started = Arc::new(Notify::new());
    let infer_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&infer_started)),
            release: Arc::clone(&infer_release),
            turn: text_turn("llm-finished-uninterrupted"),
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("answered-queued-high")));
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("start llm generation")],
            Priority::Normal,
            None,
        )
        .await?;
    infer_started.notified().await;
    // Deliver Priority::High while LLM inference is mid-flight -> must NOT cancel infer!
    h.kernel
        .bots()
        .talk(
            &kernel::bot::BotSender::Agent(Caller::Foreground),
            &bot.id,
            vec![Part::text("follow-up during llm")],
            Priority::High,
            None,
        )
        .await?;
    tokio::task::yield_now().await;
    assert_eq!(
        h.kernel.metrics().snapshot().preempted_steps_total,
        preempted_before_llm,
        "Priority::High must not preempt Oracle::infer"
    );
    infer_release.notify_one();
    h.wait_until_bots_idle().await;

    let bot_events = h.events.list_since(Timeline::Bot(&bot.id), 0, 256).await?;
    assert!(
        bot_events.iter().any(|ev| !ev.interrupted
            && matches!(&ev.kind, EventKind::Assistant(t) if concat_parts_text(&t.parts) == "llm-finished-uninterrupted")),
        "in-flight LLM step must complete uninterrupted under Priority::High"
    );
    assert!(
        bot_events.iter().any(|ev| !ev.interrupted
            && matches!(&ev.kind, EventKind::Assistant(t) if concat_parts_text(&t.parts) == "answered-queued-high")),
        "queued Priority::High message must be answered immediately on the following step"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execute_batch_maps_panicking_task_to_exact_call_id_slot() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let slow_started = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());
    let slow_done = Arc::new(AtomicBool::new(false));
    let panic_entered = Arc::new(Notify::new());

    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "batch".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(GatedLocalCap {
                spec: simple_spec("slow_ok"),
                started: Arc::clone(&slow_started),
                release: Arc::clone(&slow_release),
                finished: Arc::clone(&slow_done),
                output: "slow-succeeded".to_owned(),
            }),
            Arc::new(PanicInLocksCap {
                spec: simple_spec("panic_locks"),
                about_to_panic: Arc::clone(&panic_entered),
            }),
        ],
    )?;

    let (session, _rx) = h.connect_channel("cli:pan", "cli", "tok-pan")?;
    send_text_frame(&h, &session, "pan-1", "run batch").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("c_slow", "batch__slow_ok", json!({})),
                CapabilityCall::new("c_panic", "batch__panic_locks", json!({})),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("recovered")));

    let h_step = Arc::clone(&h);
    let step_task = tokio::spawn(async move { h_step.kernel.step().await });
    tokio::join!(slow_started.notified(), panic_entered.notified());
    slow_release.notify_one();
    step_task.await??;

    let last_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing follow-up req")?;
    assert!(last_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "c_slow" && concat_parts_text(parts) == "slow-succeeded"
    )));
    assert!(last_req.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: true }
            if call_id == "c_panic"
                && concat_parts_text(parts).contains("[internal_error]")
                && concat_parts_text(parts).contains("crashed unexpectedly")
    )));
    Ok(())
}

fn register_local_static_group(
    h: &TestHarness,
    group_name: &str,
    tool_names: &[&str],
) -> kernel::Result<()> {
    let entries: Vec<Arc<dyn Capability>> = tool_names
        .iter()
        .map(|name| {
            Arc::new(StaticCapability {
                spec: simple_spec(name),
                output: (*name).to_owned(),
            }) as Arc<dyn Capability>
        })
        .collect();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: group_name.to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        entries,
    )
}

#[tokio::test]
async fn registry_prevents_namespace_truncation_collision_and_cross_owner_overwrite() -> TestResult
{
    let h = TestHarness::new();
    let ext_a = proto::ExtensionId::new("macbook-pro-m4-max-studio-1")?;
    let ext_b = proto::ExtensionId::new("macbook-pro-m4-max-studio-2")?;
    let long_a = ext_a.source_id();
    let long_b = ext_b.source_id();
    let mut perms_a = proto::ExtensionPermissions::minimal(ext_a);
    perms_a.upcalls.insert(proto::UpcallKind::Capability);
    let mut perms_b = proto::ExtensionPermissions::minimal(ext_b);
    perms_b.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel
        .gateway()
        .set_memory_token("tok-a", kernel::gateway::TokenPolicy::extension(perms_a))?;
    h.kernel
        .gateway()
        .set_memory_token("tok-b", kernel::gateway::TokenPolicy::extension(perms_b))?;

    let shell_group = CapabilityGroup {
        interface: None,
        name: "shell".to_owned(),
        exposure: AgentExposure::Bot,
        claim: Some("Shell".to_owned()),
        instructions: None,
        entries: vec![simple_spec("exec")],
        requires: Vec::new(),
    };
    let (_sa, _rxa, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-a",
            ExtensionRegistration::new(Source::new(long_a, "node"))
                .with_capability_groups(vec![shell_group.clone()]),
        )
        .await?;
    let (_sb, _rxb, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-b",
            ExtensionRegistration::new(Source::new(long_b, "node"))
                .with_capability_groups(vec![shell_group.clone()]),
        )
        .await?;

    let exec_names: Vec<String> = h
        .kernel
        .capabilities()
        .online_capabilities()
        .iter()
        .filter(|s| s.name.ends_with("__exec"))
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(exec_names.len(), 2);
    assert_ne!(exec_names[0], exec_names[1]);
    for name in &exec_names {
        let (group_part, _) = decode_capability_name(name);
        assert!(is_valid_group_name(group_part));
    }

    // Remote registration colliding with an existing local group name is rejected transactionally.
    register_local_static_group(&h, "ext_lab_shell", &["local_cmd"])?;
    let lab_ext = proto::ExtensionId::new("lab")?;
    let lab_id = lab_ext.source_id();
    let mut lab_perms = proto::ExtensionPermissions::minimal(lab_ext);
    lab_perms.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel.gateway().set_memory_token(
        "tok-lab",
        kernel::gateway::TokenPolicy::extension(lab_perms),
    )?;
    let remote_collision = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-lab",
            ExtensionRegistration::new(Source::new(lab_id, "extension"))
                .with_capability_groups(vec![shell_group]),
        )
        .await;
    assert!(matches!(
        remote_collision,
        Err(KernelError::InvalidArgument(_))
    ));
    assert!(
        h.kernel
            .capabilities()
            .online_capabilities()
            .iter()
            .any(|s| s.name == "ext_lab_shell__local_cmd")
    );

    // Local registration colliding with an existing remote group name is rejected.
    let (remote_group_name, _) = decode_capability_name(&exec_names[0]);
    assert!(matches!(
        register_local_static_group(&h, remote_group_name, &["hijack"]),
        Err(KernelError::InvalidArgument(_))
    ));

    // Duplicate capability name within a local group is rejected.
    assert!(matches!(
        register_local_static_group(&h, "dup-test", &["same", "same"]),
        Err(KernelError::InvalidArgument(_))
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_part_data_offloads_to_json_blob_and_reads_via_read_blob() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.max_inline_result_bytes = 64;
    let h = TestHarness::with_config(cfg);

    let big_json = json!({
        "rows": (0..25).map(|i| format!("record_item_{i:02}")).collect::<Vec<_>>()
    });
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "jsonapi".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(DataPayloadCap {
            spec: simple_spec("fetch"),
            value: big_json,
        })],
    )?;

    let (session, _rx) = h.connect_channel("cli:json", "cli", "tok-json")?;
    send_text_frame(&h, &session, "j1", "fetch rows").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("j_call", "jsonapi__fetch", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Dynamic(Box::new(|ctx| {
            let notice = ctx
                .items
                .iter()
                .rev()
                .find_map(|i| match i {
                    EventKind::CapabilityResult { parts, .. } => Some(concat_parts_text(parts)),
                    _ => None,
                })
                .unwrap_or_default();
            assert!(notice.contains("mime=application/json"));
            let blob_id = notice
                .split("ephemeral blob id=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("missing")
                .to_owned();
            call_turn(
                "j_read",
                "read_blob",
                json!({ "id": blob_id, "offset": 0, "limit": 64 }),
            )
        })),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));

    h.kernel.step().await?;
    let final_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing final json req")?;
    let read_out = final_req
        .items
        .iter()
        .rev()
        .find_map(|i| match i {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "j_read" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing read_blob output for json data")?;
    assert!(read_out.starts_with("[blob "));
    assert!(!read_out.contains("offloaded to ephemeral blob"));
    assert!(read_out.contains("record_item_00"));
    Ok(())
}

#[tokio::test]
async fn read_blob_at_or_past_eof_returns_clean_eof_without_panicking() -> TestResult {
    use kernel::store::BlobStore as _;
    use proto::event::BlobData;

    let h = TestHarness::new();
    let payload = "hello 世界!".as_bytes();
    let total_bytes = payload.len();
    let blob_id = h
        .blobs
        .put(BlobData::new(
            "text/plain",
            Some("eof.txt".to_owned()),
            payload,
        ))
        .await?;

    let (session, _rx) = h.connect_channel("cli:eof", "cli", "tok-eof")?;
    send_text_frame(&h, &session, "eof-1", "read at and past eof").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "at_eof",
                    "read_blob",
                    json!({ "id": blob_id.as_ref(), "offset": total_bytes, "limit": 64 }),
                ),
                CapabilityCall::new(
                    "past_eof",
                    "read_blob",
                    json!({ "id": blob_id.as_ref(), "offset": total_bytes + 500, "limit": 64 }),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));

    h.kernel.step().await?;
    let final_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing final request")?;

    for cid in ["at_eof", "past_eof"] {
        let out = final_req
            .items
            .iter()
            .find_map(|item| match item {
                EventKind::CapabilityResult {
                    call_id,
                    parts,
                    is_error: false,
                } if call_id == cid => Some(concat_parts_text(parts)),
                _ => None,
            })
            .ok_or_else(|| format!("missing non-error read_blob result for {cid}"))?;
        assert!(
            out.contains("eof=true"),
            "expected eof=true for {cid}: {out}"
        );
    }
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn remote_reconnect_disconnect_of_old_epoch_never_releases_new_epoch_lease() -> TestResult {
    let h = Arc::new(TestHarness::new());
    let ext_id = proto::ExtensionId::new("lease-race")?;
    let node_id = ext_id.source_id();
    let node_src = Source::new(node_id, "extension");
    let mut perms = proto::ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel.gateway().set_memory_token(
        "tok-lease-node",
        kernel::gateway::TokenPolicy::extension(perms),
    )?;

    let mut locked_spec = simple_spec("build");
    locked_spec.locks = vec!["cargo_target".to_owned()];
    let group = CapabilityGroup {
        interface: None,
        name: "ci".to_owned(),
        exposure: AgentExposure::Both,
        claim: None,
        instructions: None,
        entries: vec![locked_spec],
        requires: Vec::new(),
    };

    // Epoch 1 connects and registers.
    let (sess1, _rx1, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-lease-node",
            ExtensionRegistration::new(node_src.clone())
                .with_capability_groups(vec![group.clone()]),
        )
        .await?;

    // Epoch 2 supersedes Epoch 1 BEFORE Epoch 1 drops.
    let (sess2, mut rx2, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-lease-node",
            ExtensionRegistration::new(node_src).with_capability_groups(vec![group]),
        )
        .await?;
    let Some(ExtensionServerFrame::Registered { .. }) = rx2.recv().await else {
        return Err("expected Registered on epoch 2".into());
    };

    // Start a locked tool invocation on Epoch 2 (holds `cargo_target` lease under Epoch 2).
    let (data_sess, _data_rx) = h.connect_channel("cli:lease", "cli", "tok-lease-cli")?;
    send_text_frame(&h, &data_sess, "lease-1", "run build").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("inv_e2", "ext_lease-race_ci__build", json!({}))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("built")));

    let h_step = Arc::clone(&h);
    let step_task = tokio::spawn(async move { h_step.kernel.step().await });

    let Some(ExtensionServerFrame::CapabilityInvoke { call_id, .. }) = rx2.recv().await else {
        return Err("expected CapabilityInvoke on epoch 2".into());
    };

    // Now drop stale Epoch 1! Its cleanup MUST NOT wipe Epoch 2's active `cargo_target` lease.
    drop(sess1);

    // Spawn a competing Bot that tries to invoke the same locked tool on Epoch 2:
    // because Epoch 2's lease survived stale Epoch 1's drop, the Bot MUST block waiting on the
    // lease (no concurrent second `CapabilityInvoke` reaches `rx2`) until Epoch 2 finishes `call_id`.
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn(
            "competing_bot_call",
            "ext_lease-race_ci__build",
            json!({}),
        )),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("bot built second")));

    let _bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("lease-contender", "Checks lock integrity")
                .with_parts(vec![Part::text("try build")]),
        )
        .await?;

    // Wait until the Bot worker has requested the locked tool and reached lease acquisition;
    // NO second Invoke may arrive yet!
    tokio::time::timeout(Duration::from_secs(10), async {
        while !h
            .oracle
            .recorded_requests()
            .iter()
            .any(|r| r.model == "bot")
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rx2.recv())
            .await
            .is_err(),
        "stale epoch drop wiped active epoch lease and allowed concurrent CapabilityInvoke!"
    );

    // Finish Epoch 2's first invocation -> releases lease cleanly so the queued Bot call runs next.
    h.kernel
        .gateway()
        .handle_extension_frame(
            &sess2,
            ExtensionClientFrame::CapabilityResult {
                call_id,
                parts: vec![Part::text("ok-first")],
                is_error: false,
            },
        )
        .await?;

    let Some(ExtensionServerFrame::CapabilityInvoke {
        call_id: bot_call_id,
        ..
    }) = tokio::time::timeout(Duration::from_secs(10), rx2.recv()).await?
    else {
        return Err("expected queued Bot CapabilityInvoke after Epoch 2 released lease".into());
    };
    h.kernel
        .gateway()
        .handle_extension_frame(
            &sess2,
            ExtensionClientFrame::CapabilityResult {
                call_id: bot_call_id,
                parts: vec![Part::text("ok-second")],
                is_error: false,
            },
        )
        .await?;

    step_task.await??;
    h.wait_until_bots_idle().await;
    drop(sess2);
    Ok(())
}

#[tokio::test]
async fn read_blob_reloads_multimodal_media_and_keeps_opaque_binary_as_text() -> TestResult {
    use kernel::store::BlobStore as _;
    use proto::event::BlobData;

    let h = TestHarness::new();
    let img_id = h
        .blobs
        .put(BlobData::new(
            "image/png",
            Some("screen.png".to_owned()),
            b"fake-png-bytes".as_slice(),
        ))
        .await?;
    let zip_id = h
        .blobs
        .put(BlobData::new(
            "application/zip",
            Some("archive.zip".to_owned()),
            b"PK\x03\x04".as_slice(),
        ))
        .await?;

    let (session, _rx) = h.connect_channel("cli:rb-media", "cli", "tok-rb-media")?;
    send_text_frame(&h, &session, "rb-1", "inspect both blobs").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("img_call", "read_blob", json!({ "id": img_id.as_ref() })),
                CapabilityCall::new("zip_call", "read_blob", json!({ "id": zip_id.as_ref() })),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let final_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing final request")?;

    let img_parts = final_req
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "img_call" => Some(parts),
            _ => None,
        })
        .ok_or("missing img_call result")?;
    assert_eq!(img_parts.len(), 2);
    assert!(
        img_parts[0]
            .as_text()
            .is_some_and(|t| t.contains("loaded media blob") && t.contains("name=screen.png"))
    );
    assert!(matches!(
        &img_parts[1],
        Part::Blob { id, mime, name }
            if id == &img_id && mime == "image/png" && name.as_deref() == Some("screen.png")
    ));

    let zip_parts = final_req
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "zip_call" => Some(parts),
            _ => None,
        })
        .ok_or("missing zip_call result")?;
    assert_eq!(zip_parts.len(), 1);
    assert!(
        zip_parts[0]
            .as_text()
            .is_some_and(|t| t.contains("[binary blob") && t.contains("application/zip"))
    );
    Ok(())
}

#[tokio::test]
async fn cold_cache_pruning_stays_monotonic_and_restores_via_read_blob() -> TestResult {
    use kernel::store::BlobStore as _;
    use proto::event::BlobData;
    use proto::wire::DataClientFrame;

    let mut cfg = TestHarness::default_config();
    cfg.media_cache_ttl = Duration::from_secs(60);
    cfg.media_keep_recent_turns = 1;
    let h = TestHarness::with_config(cfg);

    let img_id = h
        .blobs
        .put(BlobData::new(
            "image/png",
            Some("hero.png".to_owned()),
            b"png-bytes".as_slice(),
        ))
        .await?;

    let (session, _rx) = h.connect_channel("cli:prune", "cli", "tok-prune")?;

    // Turn 1: user uploads hero.png.
    h.kernel
        .gateway()
        .handle_data_frame(
            &session,
            DataClientFrame::Send {
                idempotency_key: "t1".to_owned(),
                parts: vec![
                    Part::text("look at hero"),
                    Part::blob(img_id.clone(), "image/png", Some("hero.png".to_owned())),
                ],
                priority: Priority::Normal,
                reply_to: None,
                meta: proto::Map::default(),
            },
        )
        .await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("looks good")));
    h.kernel.step().await?;

    // Turn 2 (warm, +10s): Turn 1's hero.png MUST remain inline to preserve Prompt Cache.
    h.clock.advance_ms(10_000);
    send_text_frame(&h, &session, "t2", "follow up warm").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("still cached")));
    h.kernel.step().await?;

    let req2 = h.oracle.recorded_requests().pop().ok_or("missing req 2")?;
    assert!(
        req2.items.iter().any(|item| matches!(
            item,
            EventKind::User { parts }
                if parts.iter().any(|p| matches!(p, Part::Blob { id, .. } if id == &img_id))
        )),
        "warm follow-up must keep historical blob inline"
    );

    // Turn 3 (cold, +120s > 60s): Turn 1 pruned (keep_recent_turns=1 keeps Turn 2).
    h.clock.advance_ms(120_000);
    send_text_frame(&h, &session, "t3", "re-check hero later").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "reload_1",
            "read_blob",
            json!({ "id": img_id.as_ref() }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("reloaded ok")));
    h.kernel.step().await?;

    let recorded = h.oracle.recorded_requests();
    let req3_step1 = &recorded[recorded.len() - 2];
    let req3_step2 = &recorded[recorded.len() - 1];
    // Step 1 of Turn 3 sees pruned placeholder instead of raw Part::Blob in Turn 1.
    assert!(!req3_step1.items.iter().any(|item| matches!(
        item,
        EventKind::User { parts }
            if parts.iter().any(|p| matches!(p, Part::Blob { .. }))
    )));
    assert!(req3_step1.items.iter().any(|item| matches!(
        item,
        EventKind::User { parts }
            if concat_parts_text(parts).contains(img_id.as_ref())
                && concat_parts_text(parts).contains("read_blob")
    )));
    // Step 2 of Turn 3 receives Part::Blob back via read_blob CapabilityResult!
    assert!(req3_step2.items.iter().any(|item| matches!(
        item,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "reload_1"
                && parts.iter().any(|p| matches!(p, Part::Blob { id, .. } if id == &img_id))
    )));

    // Turn 4 (warm, +5s): monotonic watermark keeps Turn 1 pruned (no cache oscillation!).
    h.clock.advance_ms(5_000);
    send_text_frame(&h, &session, "t4", "another quick question").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("fast reply")));
    h.kernel.step().await?;
    let req4 = h.oracle.recorded_requests().pop().ok_or("missing req 4")?;
    assert!(
        !req4.items.iter().any(|item| matches!(
            item,
            EventKind::User { parts }
                if parts.iter().any(|p| matches!(p, Part::Blob { id, .. } if id == &img_id))
        )),
        "warm turn after cold prune must NOT un-prune previously collapsed media"
    );
    Ok(())
}

#[tokio::test]
async fn context_overflow_triggers_stage0_media_pruning_before_compaction() -> TestResult {
    use kernel::OracleErrorKind;
    use kernel::store::BlobStore as _;
    use kernel::telemetry::Telemetry as _;
    use proto::event::BlobData;
    use proto::wire::DataClientFrame;

    let h = TestHarness::new();
    let img_id = h
        .blobs
        .put(BlobData::new(
            "image/png",
            Some("heavy.png".to_owned()),
            b"heavy-img".as_slice(),
        ))
        .await?;

    let (session, _rx) = h.connect_channel("cli:ovf-media", "cli", "tok-ovf-media")?;
    h.kernel
        .gateway()
        .handle_data_frame(
            &session,
            DataClientFrame::Send {
                idempotency_key: "m1".to_owned(),
                parts: vec![
                    Part::text("turn 1 with image"),
                    Part::blob(img_id.clone(), "image/png", Some("heavy.png".to_owned())),
                ],
                priority: Priority::Normal,
                reply_to: None,
                meta: proto::Map::default(),
            },
        )
        .await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ok 1")));
    h.kernel.step().await?;

    // Turn 2 hits ContextOverflow on first attempt -> Stage-0 prunes Turn 1's image and retries
    // immediately without invoking emergency compaction!
    send_text_frame(&h, &session, "m2", "turn 2 overflows").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "prompt exceeds context window",
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(text_turn("recovered via stage 0")),
    );
    h.kernel.step().await?;

    let recorded = h.oracle.recorded_requests();
    let retry_req = recorded.last().ok_or("missing retried request")?;
    assert!(
        !retry_req.items.iter().any(|item| matches!(
            item,
            EventKind::User { parts }
                if parts.iter().any(|p| matches!(p, Part::Blob { id, .. } if id == &img_id))
        )),
        "Stage-0 overflow recovery must prune Turn 1 image before retrying"
    );

    let traces = h
        .telemetry
        .query_traces(0, i64::MAX, Some("runtime.recovery"), 10)
        .await?;
    assert!(
        traces
            .iter()
            .any(|entry| entry.payload["stage"] == "prune_historical_media"),
        "expected runtime.recovery trace with stage=prune_historical_media, got {traces:?}"
    );
    Ok(())
}

fn register_linked_foreground_test_groups(h: &TestHarness) -> TestResult {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "sched-jobs".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: Some("Foreground-only scheduler".to_owned()),
            instructions: Some(
                "Use `{{tool:create}}` in `{{group}}` and call `{{builtin:send}}` when firing."
                    .to_owned(),
            ),
requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "create".to_owned(),
                description: "Create a job in {{group}} via {{tool:create}}".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Job title for {{tool:create}}" }
                    }
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
surface: proto::InvocationSurface::Direct,
            },
            output: "created".to_owned(),
        })],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "shared-mem".to_owned(),
            exposure: AgentExposure::Both,
            interface: None,
            claim: Some("Shared memory for {{group}}".to_owned()),
            instructions: Some(
                "Recall with `{{tool:recall}}`; keep foreign `{{user.name}}` intact.".to_owned(),
            ),
            requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: simple_spec("recall"),
            output: "recalled".to_owned(),
        })],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "empty-pack".to_owned(),
            exposure: AgentExposure::Both,
            interface: None,
            claim: Some("EMPTY_PACK_CLAIM_SHOULD_NOT_APPEAR".to_owned()),
            instructions: Some("EMPTY_PACK_INST_SHOULD_NOT_APPEAR".to_owned()),
            requires: Vec::new(),
        },
        Vec::new(),
    )?;
    let large_entries: Vec<Arc<dyn Capability>> = (0..13)
        .map(|i| {
            Arc::new(StaticCapability {
                spec: simple_spec(&format!("op_{i:02}")),
                output: "ok".to_owned(),
            }) as Arc<dyn Capability>
        })
        .collect();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "large-mcp".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: Some("Large group manual for `{{group}}`.".to_owned()),
            requires: Vec::new(),
        },
        large_entries,
    )?;
    Ok(())
}

#[tokio::test]
async fn foreground_receives_linked_group_instructions_and_empty_groups_are_suppressed()
-> TestResult {
    let h = TestHarness::new();
    register_linked_foreground_test_groups(&h)?;

    let fg_instructions = h.kernel.capabilities().foreground_group_instructions();
    assert_eq!(fg_instructions.len(), 3);
    assert_eq!(fg_instructions[0].group, "large-mcp");
    assert_eq!(fg_instructions[0].capabilities.len(), 13);
    assert_eq!(fg_instructions[1].group, "sched-jobs");
    assert_eq!(fg_instructions[1].capabilities, vec!["sched-jobs__create"]);
    assert_eq!(
        fg_instructions[1].instructions,
        "Use `sched-jobs__create` in `sched-jobs` and call `send` when firing."
    );

    let (session, _rx) = h.connect_channel("cli:fg-inst", "cli", "tok-fg-inst")?;
    send_text_frame(&h, &session, "fg-1", "check tools").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ok 1")));
    h.kernel.step().await?;

    // Second turn must yield a byte-identical static `ctx.system` prefix (KV-Cache invariant).
    send_text_frame(&h, &session, "fg-2", "check again").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ok 2")));
    h.kernel.step().await?;

    let reqs = h.oracle.recorded_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[0].system, reqs[1].system,
        "Foreground static system prompt must remain byte-identical across turns"
    );

    let fg_sys = concat_parts_text(&reqs[0].system);
    assert!(fg_sys.contains("# Capability Group Instructions"));
    assert!(fg_sys.contains("## Group: large-mcp (prefix: large-mcp__*, 13 capabilities)"));
    assert!(fg_sys.contains("Large group manual for `large-mcp`."));
    assert!(fg_sys.contains("## Group: sched-jobs (capabilities: sched-jobs__create)"));
    assert!(fg_sys.contains("Use `sched-jobs__create` in `sched-jobs` and call `send`"));
    assert!(fg_sys.contains("## Group: shared-mem (capabilities: shared-mem__recall)"));
    assert!(fg_sys.contains("Recall with `shared-mem__recall`; keep foreign `{{user.name}}`"));
    assert!(fg_sys.contains("- shared-mem [also mounted directly]: Shared memory for shared-mem"));
    assert!(!fg_sys.contains("EMPTY_PACK_CLAIM_SHOULD_NOT_APPEAR"));
    assert!(!fg_sys.contains("EMPTY_PACK_INST_SHOULD_NOT_APPEAR"));
    assert!(!fg_sys.contains("Zone 0B"));
    assert!(!fg_sys.contains("Timeline::Foreground"));

    // Linked description & params_schema are visible in the registry snapshot as well.
    let create_spec = h
        .kernel
        .capabilities()
        .foreground_capabilities()
        .iter()
        .find(|s| s.name == "sched-jobs__create")
        .cloned()
        .ok_or("missing sched-jobs__create")?;
    assert_eq!(
        create_spec.description,
        "Create a job in sched-jobs via sched-jobs__create"
    );
    assert_eq!(
        create_spec.params_schema["properties"]["title"]["description"],
        "Job title for sched-jobs__create"
    );
    Ok(())
}

pub(super) fn sample_remote_ws_group() -> CapabilityGroup {
    CapabilityGroup {
        interface: None,
        name: "ws".to_owned(),
        exposure: AgentExposure::Bot,
        claim: Some("Workspace {{group}}".to_owned()),
        instructions: Some(
            "Mount `{{group}}`: run `{{tool:exec}}` then follow up with `{{tool:proc}}`."
                .to_owned(),
        ),
        entries: vec![
            CapabilitySpec {
                name: "exec".to_owned(),
                description: "Run command; poll via {{tool:proc}}".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": {
                        "cmd": { "type": "string", "description": "Command for {{group}}" }
                    }
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
            simple_spec("proc"),
        ],
        requires: Vec::new(),
    }
}

async fn connect_remote_ws_instance(
    h: &TestHarness,
    ext_slug: &str,
    token: &str,
) -> std::result::Result<
    (
        kernel::gateway::ExtensionSession,
        tokio::sync::mpsc::Receiver<ExtensionServerFrame>,
    ),
    Box<dyn std::error::Error>,
> {
    let ext_id = proto::ExtensionId::new(ext_slug)?;
    let src_id = ext_id.source_id();
    let mut perms = proto::ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel
        .gateway()
        .set_memory_token(token, kernel::gateway::TokenPolicy::extension(perms))?;
    let (sess, rx, _) = h
        .kernel
        .gateway()
        .connect_extension(
            token,
            ExtensionRegistration::new(Source::new(src_id, "extension"))
                .with_capability_groups(vec![sample_remote_ws_group()]),
        )
        .await?;
    Ok((sess, rx))
}

fn spawn_single_reply_remote_worker(
    gw: Arc<kernel::gateway::Gateway>,
    sess: kernel::gateway::ExtensionSession,
    mut rx: tokio::sync::mpsc::Receiver<ExtensionServerFrame>,
    tag: &'static str,
) -> tokio::task::JoinHandle<kernel::gateway::ExtensionSession> {
    tokio::spawn(async move {
        let _ = rx.recv().await;
        if let Some(ExtensionServerFrame::CapabilityInvoke {
            call_id,
            group,
            name,
            ..
        }) = rx.recv().await
        {
            let reply = format!("{tag}:{group}:{name}");
            let _ = gw
                .handle_extension_frame(
                    &sess,
                    ExtensionClientFrame::CapabilityResult {
                        call_id,
                        parts: vec![Part::text(reply)],
                        is_error: false,
                    },
                )
                .await;
        }
        sess
    })
}

#[tokio::test]
async fn bot_prompt_adapts_to_policy_and_multi_instance_remote_linking_preserves_raw_wire_names()
-> TestResult {
    use kernel::bot::BotSender;
    use proto::policy::{BotPolicy, BotPolicyLayer, CapabilitySelector, PolicyRule};

    let h = TestHarness::new();
    let (cloud_sess, _cloud_rx) =
        connect_remote_ws_instance(&h, "ws-cloud", "tok-ws-cloud").await?;
    let (mac_sess, mac_rx) = connect_remote_ws_instance(&h, "ws-mac", "tok-ws-mac").await?;
    let mac_worker = spawn_single_reply_remote_worker(
        Arc::clone(h.kernel.gateway()),
        mac_sess,
        mac_rx,
        "from-mac",
    );

    let mut policy = BotPolicy::default();
    policy.layers.insert(
        "restrict".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::All {
                deny: vec![
                    CapabilitySelector::Tool("talk".to_owned()),
                    CapabilitySelector::Tool("query_bots".to_owned()),
                    CapabilitySelector::Tool("read_skill".to_owned()),
                    CapabilitySelector::Tool("ext_ws-mac_ws__proc".to_owned()),
                ],
            }),
            ..BotPolicyLayer::default()
        },
    );

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn(
            "c_mac",
            "ext_ws-mac_ws__exec",
            json!({ "cmd": "uname" }),
        )),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("done")));
    let _bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("multi-ws", "Runs commands")
                .with_parts(vec![Part::text("check mac")])
                .with_policy(policy),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let reqs = h.oracle.recorded_requests();
    let bot_req = reqs
        .iter()
        .find(|r| r.model == "bot")
        .ok_or("missing bot request")?;
    let bot_sys = concat_parts_text(&bot_req.system);
    assert!(!bot_req.capability_names.iter().any(|n| n == "query_bots"));
    assert!(!bot_req.capability_names.iter().any(|n| n == "read_skill"));
    assert!(!bot_sys.contains("`talk`"));
    assert!(!bot_sys.contains("OMACHINE_SKILLS_DIR"));
    assert!(!bot_sys.contains("query_bots"));
    assert!(!bot_sys.contains("read_skill"));
    assert!(!bot_sys.contains("Timeline::Bot"));
    assert!(bot_sys.contains("# Bot Profile\n"));
    assert!(bot_sys.contains("[source: <id> (control...)]"));
    assert!(bot_sys.contains("`read_blob`"));
    assert!(bot_sys.contains(
        "## Group: ext_ws-cloud_ws (capabilities: ext_ws-cloud_ws__exec, ext_ws-cloud_ws__proc)"
    ));
    assert!(bot_sys.contains(
        "Mount `ext_ws-cloud_ws`: run `ext_ws-cloud_ws__exec` then follow up with `ext_ws-cloud_ws__proc`."
    ));
    assert!(bot_sys.contains("## Group: ext_ws-mac_ws (capabilities: ext_ws-mac_ws__exec)"));
    assert!(bot_sys.contains(
        "Mount `ext_ws-mac_ws`: run `ext_ws-mac_ws__exec` then follow up with `ext_ws-mac_ws__proc`."
    ));

    let bot_step2 = reqs
        .iter()
        .filter(|r| r.model == "bot")
        .nth(1)
        .ok_or("missing bot step 2")?;
    let tool_out = bot_step2
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "c_mac" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing c_mac result")?;
    assert_eq!(tool_out, "from-mac:ws:exec");

    cloud_sess.disconnect();
    if let Ok(sess) = mac_worker.await {
        sess.disconnect();
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn per_entry_exposure_narrowing_hides_foreground_only_tool_from_bots_and_rejects_disjoint()
-> TestResult {
    let h = TestHarness::new();
    let registry = h.kernel.capabilities();

    let shared_tool = Arc::new(StaticCapability {
        spec: CapabilitySpec::new("recall", "Search memories", json!({ "type": "object" })),
        output: "ok".to_owned(),
    });
    let fg_only_tool = Arc::new(StaticCapability {
        spec: CapabilitySpec::new("forget", "Invalidate memory", json!({ "type": "object" }))
            .with_exposure(AgentExposure::Foreground),
        output: "forgotten".to_owned(),
    });

    registry.register_group(
        CapabilityGroupMeta {
            name: "mem".to_owned(),
            exposure: AgentExposure::Both,
            interface: None,
            claim: Some("Memory access".to_owned()),
            instructions: Some("Use {{tool:recall}} to search.".to_owned()),
            requires: Vec::new(),
        },
        vec![shared_tool, fg_only_tool],
    )?;

    let fg_caps = registry.foreground_capabilities();
    let bot_caps = registry.bot_capabilities();
    assert!(fg_caps.iter().any(|s| s.name == "mem__recall"));
    assert!(fg_caps.iter().any(|s| s.name == "mem__forget"));
    assert!(bot_caps.iter().any(|s| s.name == "mem__recall"));
    assert!(!bot_caps.iter().any(|s| s.name == "mem__forget"));

    let fg_inst = registry
        .foreground_group_instructions()
        .iter()
        .find(|g| g.group == "mem")
        .cloned()
        .ok_or("missing fg mem instructions")?;
    assert_eq!(fg_inst.capabilities, vec!["mem__forget", "mem__recall"]);
    let bot_inst = registry
        .bot_group_instructions()
        .iter()
        .find(|g| g.group == "mem")
        .cloned()
        .ok_or("missing bot mem instructions")?;
    assert_eq!(bot_inst.capabilities, vec!["mem__recall"]);

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("c_deny", "mem__forget", json!({}))),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("done")));
    let _bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("narrow-bot", "Checks memory")
                .with_parts(vec![Part::text("try forget")]),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let bot_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "bot")
        .collect();
    assert!(
        !bot_reqs[0]
            .capability_names
            .iter()
            .any(|n| n == "mem__forget")
    );
    let denied = bot_reqs[1]
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: true,
            } if call_id == "c_deny" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("expected Stage-1 rejection for mem__forget")?;
    assert!(denied.contains("[unauthorized]") && denied.contains("mem__forget"));

    // Verify `online_groups()` reflects exact narrowed per-entry exposure for both kernel
    // built-ins and custom groups rather than falsely reporting inherited `Both`.
    let groups = h.kernel.capabilities().online_groups();
    let kernel_group = groups
        .iter()
        .find(|g| g.name == "kernel")
        .ok_or("missing kernel group in online_groups")?;
    let find_exp = |group: &proto::capability::CapabilityGroupSummary, name: &str| {
        group
            .entries
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.exposure)
    };
    assert_eq!(
        find_exp(kernel_group, "spawn"),
        Some(Some(AgentExposure::Foreground))
    );
    assert_eq!(
        find_exp(kernel_group, "send"),
        Some(Some(AgentExposure::Foreground))
    );
    assert_eq!(
        find_exp(kernel_group, "read_skill"),
        Some(Some(AgentExposure::Bot))
    );
    assert_eq!(find_exp(kernel_group, "talk"), Some(None));

    let mem_group = groups
        .iter()
        .find(|g| g.name == "mem")
        .ok_or("missing mem group in online_groups")?;
    assert_eq!(
        find_exp(mem_group, "mem__forget"),
        Some(Some(AgentExposure::Foreground))
    );
    assert_eq!(find_exp(mem_group, "mem__recall"), Some(None));

    // Disjoint group vs per-entry exposure fails registration fail-closed.
    let bad_tool = Arc::new(StaticCapability {
        spec: CapabilitySpec::new("admin", "Admin action", json!({ "type": "object" }))
            .with_exposure(AgentExposure::Foreground),
        output: "never".to_owned(),
    });
    let err = registry
        .register_group(
            CapabilityGroupMeta {
                name: "botonly".to_owned(),
                exposure: AgentExposure::Bot,
                interface: None,
                claim: None,
                instructions: None,
                requires: Vec::new(),
            },
            vec![bad_tool],
        )
        .err()
        .ok_or("disjoint group/entry exposure must fail registration")?;
    assert!(matches!(err, KernelError::InvalidArgument(_)));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_blob_multibyte_small_limit_makes_strict_forward_progress() -> TestResult {
    use kernel::store::BlobStore as _;
    use proto::event::BlobData;

    let h = TestHarness::new();
    let payload = "😀中文".as_bytes(); // 4 + 3 + 3 = 10 bytes
    let blob_id = h
        .blobs
        .put(BlobData::new(
            "text/plain",
            Some("mb.txt".to_owned()),
            payload,
        ))
        .await?;

    let (session, _rx) = h.connect_channel("cli:mb", "cli", "tok-mb")?;
    send_text_frame(&h, &session, "mb-1", "read multibyte with small limits").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "lim1",
                    "read_blob",
                    json!({ "id": blob_id.as_ref(), "offset": 0, "limit": 1 }),
                ),
                CapabilityCall::new(
                    "mid3",
                    "read_blob",
                    json!({ "id": blob_id.as_ref(), "offset": 3, "limit": 2 }),
                ),
                CapabilityCall::new(
                    "cjk2",
                    "read_blob",
                    json!({ "id": blob_id.as_ref(), "offset": 4, "limit": 2 }),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .last()
        .ok_or("missing final request")?;
    let get_result = |cid: &str| {
        req.items.iter().find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == cid => Some(concat_parts_text(parts)),
            _ => None,
        })
    };

    let r_lim1 = get_result("lim1").ok_or("missing lim1")?;
    assert!(
        r_lim1.contains("bytes=0..4/10 eof=false next_offset=4]\n😀"),
        "expected full 4-byte emoji forward progress: {r_lim1}"
    );
    let r_mid3 = get_result("mid3").ok_or("missing mid3")?;
    assert!(
        r_mid3.contains("bytes=0..4/10 eof=false next_offset=4]\n😀"),
        "mid-char offset=3 must advance past 3 to next_offset=4, never go backwards: {r_mid3}"
    );
    let r_cjk2 = get_result("cjk2").ok_or("missing cjk2")?;
    assert!(
        r_cjk2.contains("bytes=4..7/10 eof=false next_offset=7]\n中"),
        "expected full 3-byte CJK forward progress: {r_cjk2}"
    );
    Ok(())
}

#[tokio::test]
async fn invalid_capability_effect_patterns_fail_local_and_remote_registration() -> TestResult {
    let h = TestHarness::new();

    // Local registration rejects interior `*` and malformed `{field}` resource patterns.
    let bad_local = Arc::new(StaticCapability {
        spec: CapabilitySpec::new(
            "bad_read",
            "Invalid read pattern",
            json!({"type": "object"}),
        )
        .with_effect(proto::capability::CapabilityEffect::read_only(vec![
            "bot:*:extra".to_owned(),
        ])),
        output: "never".to_owned(),
    });
    let local_err = h
        .kernel
        .capabilities()
        .register_group(
            CapabilityGroupMeta {
                name: "effect_check".to_owned(),
                exposure: AgentExposure::Both,
                interface: None,
                claim: None,
                instructions: None,
                requires: Vec::new(),
            },
            vec![bad_local],
        )
        .err()
        .ok_or("invalid local effect pattern must fail registration")?;
    assert!(matches!(local_err, KernelError::InvalidArgument(_)));

    // Remote extension registration rejects malformed write patterns fail-fast.
    let ext_id = proto::ExtensionId::new("bad-effect-ext")?;
    let src_id = ext_id.source_id();
    let mut perms = proto::ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel.gateway().set_memory_token(
        "bad-eff-tok",
        kernel::gateway::TokenPolicy::extension(perms),
    )?;
    let remote_err =
        h.kernel
            .gateway()
            .connect_extension(
                "bad-eff-tok",
                ExtensionRegistration::new(Source::new(src_id, "extension"))
                    .with_capability_groups(vec![CapabilityGroup {
                        interface: None,
                        name: "jobs".to_owned(),
                        exposure: AgentExposure::Foreground,
                        claim: None,
                        instructions: None,
                        entries: vec![
                            CapabilitySpec::new("create", "Create job", json!({"type": "object"}))
                                .with_effect(proto::capability::CapabilityEffect::deferrable(
                                    Vec::new(),
                                    vec!["job:{unclosed".to_owned()],
                                )),
                        ],
                        requires: Vec::new(),
                    }]),
            )
            .await
            .err()
            .ok_or("invalid remote effect pattern must fail registration")?;
    assert!(matches!(remote_err, KernelError::InvalidArgument(_)));
    Ok(())
}

#[tokio::test]
async fn builtin_capabilities_declare_exact_effects_and_scoped_resources() -> TestResult {
    use proto::capability::{
        CapabilityEffect, KERNEL_CAPABILITY_CLOSE, KERNEL_CAPABILITY_PATCH_BOT,
        KERNEL_CAPABILITY_QUERY_BOTS, KERNEL_CAPABILITY_READ_BLOB, KERNEL_CAPABILITY_READ_SKILL,
        KERNEL_CAPABILITY_SEND, KERNEL_CAPABILITY_SPAWN, KERNEL_CAPABILITY_STOP,
        KERNEL_CAPABILITY_TALK,
    };

    let h = TestHarness::new();
    let mut specs = std::collections::BTreeMap::new();
    for spec in h.kernel.capabilities().online_capabilities().iter() {
        specs.insert(spec.name.clone(), spec.clone());
    }

    let expected = [
        (
            KERNEL_CAPABILITY_QUERY_BOTS,
            CapabilityEffect::read_only(vec!["bot:{bot_id}".to_owned()]),
        ),
        (
            KERNEL_CAPABILITY_READ_BLOB,
            CapabilityEffect::read_only(vec!["blob:{id}".to_owned()]),
        ),
        (
            KERNEL_CAPABILITY_READ_SKILL,
            CapabilityEffect::read_only(vec!["skill:{name}".to_owned()]),
        ),
        (
            KERNEL_CAPABILITY_SEND,
            CapabilityEffect::deferrable(Vec::new(), Vec::new()),
        ),
        (
            KERNEL_CAPABILITY_TALK,
            CapabilityEffect::deferrable(Vec::new(), vec!["bot:{to}".to_owned()]),
        ),
        (
            KERNEL_CAPABILITY_PATCH_BOT,
            CapabilityEffect::immediate(
                vec!["bot:{bot_id}".to_owned()],
                vec!["bot:{bot_id}".to_owned()],
            ),
        ),
        (
            KERNEL_CAPABILITY_STOP,
            CapabilityEffect::deferrable(Vec::new(), vec!["bot:{bot_id}".to_owned()]),
        ),
        (
            KERNEL_CAPABILITY_CLOSE,
            CapabilityEffect::deferrable(Vec::new(), vec!["bot:{bot_id}".to_owned()]),
        ),
        (
            KERNEL_CAPABILITY_SPAWN,
            CapabilityEffect::immediate(Vec::new(), vec!["bot:*".to_owned()]),
        ),
    ];

    for (name, effect) in expected {
        let spec = specs
            .get(name)
            .ok_or_else(|| format!("missing built-in capability '{name}'"))?;
        assert_eq!(
            spec.effect, effect,
            "unexpected CapabilityEffect on built-in '{name}'"
        );
    }
    Ok(())
}

#[tokio::test]
async fn bot_without_read_blob_retains_blob_forwarding_guidance() -> TestResult {
    use proto::capability::KERNEL_CAPABILITY_READ_BLOB;

    let h = TestHarness::new();

    // Decoupled `render_blob_rule`: denying `read_blob` still teaches blob forwarding in `talk`.
    let mut no_read_blob_policy = proto::policy::BotPolicy::default();
    no_read_blob_policy.layers.insert(
        "deny-read-blob".to_owned(),
        proto::policy::BotPolicyLayer {
            capabilities: Some(proto::policy::PolicyRule::All {
                deny: vec![proto::policy::CapabilitySelector::Tool(
                    KERNEL_CAPABILITY_READ_BLOB.to_owned(),
                )],
            }),
            ..proto::policy::BotPolicyLayer::default()
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("ok")));
    let _bot = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("blob-fwd", "Forwards media")
                .with_parts(vec![Part::text("hello")])
                .with_policy(no_read_blob_policy),
        )
        .await?;
    h.wait_until_bots_idle().await;
    let bot_reqs = h.oracle.recorded_requests();
    let bot_sys = concat_parts_text(
        &bot_reqs
            .iter()
            .find(|r| r.model == "bot")
            .ok_or("missing bot req")?
            .system,
    );
    assert!(bot_sys.contains("`talk`") && bot_sys.contains("`blobs`"));
    assert!(!bot_sys.contains("read_blob"));
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn group_requires_and_cli_only_surface_enforce_prerequisites_prompt_and_direct_rejection()
-> TestResult {
    use kernel::store::BlobStore as _;
    use proto::{InterfaceContract, InterfaceRequirement, InvocationSurface};

    let h = TestHarness::new();
    let ws_req = InterfaceRequirement {
        interface: InterfaceContract::parse("workspace@1.0")?,
        operations: vec!["exec".to_owned()],
    };

    // Fail-closed registration: CliOnly without workspace@1.0(exec) prerequisite must fail.
    let bad_cli_only = Arc::new(StaticCapability {
        spec: CapabilitySpec::new("design", "Design blueprint", json!({ "type": "object" }))
            .with_surface(InvocationSurface::CliOnly),
        output: "ok".to_owned(),
    });
    assert!(
        h.kernel
            .capabilities()
            .register_group(
                CapabilityGroupMeta {
                    name: "bad_cli".to_owned(),
                    exposure: AgentExposure::Bot,
                    interface: Some(InterfaceContract::parse("craft@1.0")?),
                    requires: Vec::new(),
                    claim: Some("Broken CLI-only group".to_owned()),
                    instructions: None,
                },
                vec![bad_cli_only.clone()],
            )
            .is_err()
    );

    // Fail-closed registration: CliOnly on Foreground/Both exposure must fail.
    assert!(
        h.kernel
            .capabilities()
            .register_group(
                CapabilityGroupMeta {
                    name: "bad_fg_cli".to_owned(),
                    exposure: AgentExposure::Both,
                    interface: Some(InterfaceContract::parse("craft@1.0")?),
                    requires: vec![ws_req.clone()],
                    claim: None,
                    instructions: None,
                },
                vec![bad_cli_only],
            )
            .is_err()
    );

    // Register workspace@1.0 provider + dependent craft@1.0 group with 1 Direct + 1 CliOnly tool.
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ws_local".to_owned(),
            exposure: AgentExposure::Bot,
            interface: Some(InterfaceContract::parse("workspace@1.0")?),
            requires: Vec::new(),
            claim: Some("Shell workspace".to_owned()),
            instructions: Some("Use exec for scripts.".to_owned()),
        },
        vec![
            Arc::new(StaticCapability {
                spec: CapabilitySpec::new("exec", "Run command", json!({ "type": "object" })),
                output: "ran".to_owned(),
            }),
            Arc::new(StaticCapability {
                spec: CapabilitySpec::new("proc", "Manage procs", json!({ "type": "object" })),
                output: "procs".to_owned(),
            }),
        ],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "craft_tools".to_owned(),
            exposure: AgentExposure::Bot,
            interface: Some(InterfaceContract::parse("craft@1.0")?),
            requires: vec![ws_req],
            claim: Some("Craft and build tools".to_owned()),
            instructions: Some("Use act directly and design via om-call.".to_owned()),
        },
        vec![
            Arc::new(StaticCapability {
                spec: CapabilitySpec::new("act", "Immediate action", json!({ "type": "object" })),
                output: "acted".to_owned(),
            }),
            Arc::new(StaticCapability {
                spec: CapabilitySpec::new(
                    "design",
                    "Design complex blueprint",
                    json!({ "type": "object" }),
                )
                .with_surface(InvocationSurface::CliOnly),
                output: "designed".to_owned(),
            }),
        ],
    )?;

    // Register a skill depending on the CliOnly operation `craft@1.0 (design)`.
    let skill_blob = h
        .blobs
        .put(proto::event::BlobData::new(
            "text/markdown",
            Some("SKILL.md".to_owned()),
            bytes::Bytes::from_static(b"# Craft Design\nUse om-call craft design."),
        ))
        .await?;
    h.kernel
        .skills()
        .put(proto::skill::SkillPutRequest {
            name: "craft-design".to_owned(),
            description: "Blueprint guide".to_owned(),
            files: vec![proto::skill::SkillPutFile {
                path: "SKILL.md".to_owned(),
                blob_id: skill_blob,
                executable: false,
            }],
            requires: vec![InterfaceRequirement {
                interface: InterfaceContract::parse("craft@1.0")?,
                operations: vec!["design".to_owned()],
            }],
            content: None,
        })
        .await?;

    // 1. Foreground sees `[requires groups: ws_local]` on craft_tools, fails closed on
    //    `spawn(groups: ["craft_tools"])`, and succeeds when adding `ws_local`.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "c_bad_spawn",
            "spawn",
            json!({
                "name": "builder",
                "role": "Builds structures",
                "groups": ["craft_tools"],
            }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "c_good_spawn",
            "spawn",
            json!({
                "name": "builder",
                "role": "Builds structures",
                "groups": ["craft_tools", "ws_local"],
                "text": "try calling craft_tools__design directly",
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("spawned")));

    // Bot tries calling CliOnly tool directly -> must get actionable `[cli_only_capability]`.
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn("b_cli", "craft_tools__design", json!({}))),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("got hint")));

    let (session, _rx) = h.connect_channel("cli:local", "cli", "tok-cli-local")?;
    send_text_frame(&h, &session, "req-cli-only-1", "spawn a builder").await?;
    let _ = h.kernel.step().await?;
    h.wait_until_bots_idle().await;

    let reqs = h.oracle.recorded_requests();
    let fg_first = reqs
        .iter()
        .find(|r| r.model == "foreground")
        .ok_or("missing fg req")?;
    let fg_sys = concat_parts_text(&fg_first.system);
    assert!(
        fg_sys.contains("- craft_tools [requires groups: ws_local]: Craft and build tools"),
        "Foreground must see [requires groups: ws_local]: {fg_sys}"
    );

    let fg_second = reqs
        .iter()
        .filter(|r| r.model == "foreground")
        .nth(1)
        .ok_or("missing second fg req")?;
    let bad_spawn_res = fg_second
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: true,
            } if call_id == "c_bad_spawn" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing c_bad_spawn error")?;
    assert!(
        bad_spawn_res.contains("[missing_prerequisite]") && bad_spawn_res.contains("'ws_local'"),
        "expected [missing_prerequisite] naming ws_local, got: {bad_spawn_res}"
    );

    let bot_reqs: Vec<_> = reqs.iter().filter(|r| r.model == "bot").collect();
    assert!(bot_reqs.len() >= 2, "expected 2 bot inference steps");
    let bot_cap_names: Vec<&str> = bot_reqs[0]
        .capability_names
        .iter()
        .map(String::as_str)
        .collect();
    assert!(bot_cap_names.contains(&"craft_tools__act"));
    assert!(
        !bot_cap_names.contains(&"craft_tools__design"),
        "CliOnly tool must be omitted from LLM JSON schemas: {bot_cap_names:?}"
    );
    let bot_sys = concat_parts_text(&bot_reqs[0].system);
    assert!(
        bot_sys.contains(
            "## Group: craft_tools (capabilities: craft_tools__act; via om-call: craft design)"
        ),
        "Bot prompt must list direct and via om-call tools cleanly: {bot_sys}"
    );
    assert!(
        bot_sys.contains("- craft-design: Blueprint guide"),
        "Skill requiring CliOnly operation must still be visible to Bot: {bot_sys}"
    );

    let cli_reject = bot_reqs[1]
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: true,
            } if call_id == "b_cli" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing b_cli rejection")?;
    assert!(
        cli_reject.contains("[cli_only_capability]")
            && cli_reject.contains("om-call craft design --help"),
        "expected actionable om-call hint, got: {cli_reject}"
    );

    // 2. Unregistering ws_local prunes craft_tools from Foreground claims and Bot surface.
    assert!(h.kernel.capabilities().unregister_group("ws_local"));
    assert!(
        !h.kernel
            .capabilities()
            .bot_group_claims()
            .iter()
            .any(|c| c.group == "craft_tools"),
        "craft_tools claim must vanish when workspace@1.0 goes offline"
    );
    assert!(
        !h.kernel
            .capabilities()
            .bot_capabilities()
            .iter()
            .any(|s| s.name.starts_with("craft_tools__")),
        "craft_tools capabilities must be pruned when workspace@1.0 goes offline"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn execute_batch_orders_colliding_locks_fifo_and_read_blob_adapts_binary_guidance()
-> TestResult {
    use std::sync::Mutex;

    struct OrderProbeCap {
        spec: CapabilitySpec,
        wait_for: Option<Arc<Notify>>,
        notify_on_tag: Option<(&'static str, Arc<Notify>)>,
        log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Capability for OrderProbeCap {
        fn spec(&self) -> &CapabilitySpec {
            &self.spec
        }

        async fn invoke(
            &self,
            args: Value,
            _ctx: InvokeContext,
        ) -> kernel::Result<CapabilityOutput> {
            let tag = args["tag"].as_str().unwrap_or("?").to_owned();
            if let Some(gate) = &self.wait_for {
                tokio::time::timeout(Duration::from_secs(10), gate.notified())
                    .await
                    .map_err(|_| {
                        KernelError::InvalidArgument(
                            "timed out waiting for order probe gate".to_owned(),
                        )
                    })?;
            }
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(tag.clone());
            if let Some((expected, notify)) = &self.notify_on_tag
                && tag == *expected
            {
                notify.notify_one();
            }
            Ok(CapabilityOutput::text(format!("ok:{tag}")))
        }
    }

    let mut cfg = TestHarness::default_config();
    cfg.foreground_concurrency.max_concurrent_trajectories = 1;
    let h = TestHarness::with_config(cfg);
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let disjoint_done = Arc::new(Notify::new());

    let mk_spec = |name: &str| CapabilitySpec {
        name: name.to_owned(),
        description: "Order probe".to_owned(),
        params_schema: json!({
            "type": "object",
            "required": ["key", "tag"],
            "properties": {
                "key": { "type": "string", "description": "Lock key" },
                "tag": { "type": "string", "description": "Event tag" }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: vec!["res:{key}".to_owned()],
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::immediate(
            Vec::new(),
            vec!["res:{key}".to_owned()],
        ),
        surface: proto::InvocationSurface::Direct,
    };

    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ord".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(OrderProbeCap {
                spec: mk_spec("slow"),
                wait_for: Some(Arc::clone(&disjoint_done)),
                notify_on_tag: None,
                log: Arc::clone(&log),
            }),
            Arc::new(OrderProbeCap {
                spec: mk_spec("fast"),
                wait_for: None,
                notify_on_tag: Some(("disjoint", Arc::clone(&disjoint_done))),
                log: Arc::clone(&log),
            }),
        ],
    )?;

    let docx_blob = h
        .blobs
        .put(proto::event::BlobData::new(
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Some("spec.docx".to_owned()),
            b"PK\x03\x04fake-docx".to_vec(),
        ))
        .await?;

    let (session, _rx) = h.connect_channel("cli:fifo", "cli", "tok-fifo")?;
    send_text_frame(&h, &session, "f1", "check fifo and binary blob").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("c0", "ord__slow", json!({ "key": "k1", "tag": "first" })),
                CapabilityCall::new("c1", "ord__fast", json!({ "key": "k1", "tag": "second" })),
                CapabilityCall::new("c2", "ord__fast", json!({ "key": "k2", "tag": "disjoint" })),
                CapabilityCall::new("c_blob", "read_blob", json!({ "id": docx_blob.as_str() })),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let order = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let idx_first = order
        .iter()
        .position(|t| t == "first")
        .ok_or("missing first")?;
    let idx_second = order
        .iter()
        .position(|t| t == "second")
        .ok_or("missing second")?;
    let idx_disjoint = order
        .iter()
        .position(|t| t == "disjoint")
        .ok_or("missing disjoint")?;
    assert!(
        idx_first < idx_second,
        "colliding lock calls must run strictly FIFO (first before second): {order:?}"
    );
    assert!(
        idx_disjoint < idx_first,
        "disjoint lock call should run concurrently without waiting on k1: {order:?}"
    );

    let reqs = h.oracle.recorded_requests();
    let final_req = reqs.last().ok_or("missing final req")?;
    let blob_res = final_req
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "c_blob" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing read_blob result")?;
    assert!(
        blob_res.contains("[binary blob id=") && !blob_res.contains("pull_blob"),
        "Foreground read_blob must classify OOXML as binary without suggesting pull_blob: {blob_res}"
    );
    Ok(())
}
