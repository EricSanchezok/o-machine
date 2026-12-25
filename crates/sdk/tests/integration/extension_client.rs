// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end tests for [`sdk::ExtensionClient`] and [`sdk::ExtensionHandler`]:
//! all four Upcalls (`Capability`, `Hook`, `Signal`, `Control`), all five Syscalls
//! (`storage`, `timeline`, `prompt`, `inference`, `secrets`), strict FIFO signal ordering,
//! panic-isolated handler dispatch, tri-channel `Fact`/`Custom`/`Stream` burst isolation,
//! Channel 2 custom signal Pub/Sub with causal hop protection, and clean exit on server
//! `Shutdown` frames.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::gateway::TokenPolicy;
use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority, Source, StreamFrame};
use proto::hook::{
    AfterCapabilityOutput, BeforeCapabilityVerdict, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::runtime::RuntimeConfigPatch;
use proto::signal::{Signal, SignalChannel, SignalFilter, SignalSpec, SignalTopic};
use proto::wire::{DataServerFrame, ExtensionRegistration};
use proto::{
    Actor, ExtensionId, ExtensionPermissions, Map, SourceId, SyscallScope, UpcallKind, Value,
};
use sdk::{
    CancelToken, CapabilityOutput, DataConnection, ExtensionCallContext, ExtensionClient,
    ExtensionClientConfig, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext,
    GatewayError, InferenceGenerateRequest, OMachineClient, TimelineSubmitRequest,
};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, SdkTestRig, TOKEN_CONTROL, TOKEN_DATA, call_turn, text_turn, timeout_op,
};

struct FullDemoExtension {
    signals: Mutex<Vec<Signal>>,
}

impl FullDemoExtension {
    fn new() -> Self {
        Self {
            signals: Mutex::new(Vec::new()),
        }
    }

    fn signal_count(&self) -> usize {
        self.signals.lock().map_or(0, |guard| guard.len())
    }
}

#[async_trait]
impl ExtensionHandler for FullDemoExtension {
    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        let _ = ctx.progress(Some("working".to_owned())).await;
        assert_eq!(ctx.actor(), Some(&proto::Actor::Foreground));
        assert!(ctx.bot_id().is_none());
        let query = args["query"].as_str().unwrap_or("");
        Ok(CapabilityOutput::text(format!(
            "{group}.{name}:{query}:SECRET_TOKEN_XYZ"
        )))
    }

    async fn invoke_hook(
        &self,
        _hook_id: &str,
        input: HookInput,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
        assert_eq!(ctx.actor(), Some(&proto::Actor::Foreground));
        match input {
            HookInput::BeforeCapability(mut payload) => {
                if let Some(obj) = payload.args.as_object_mut() {
                    obj.insert("query".to_owned(), json!("rewritten-by-hook"));
                }
                Ok(HookOutput::BeforeCapability(
                    BeforeCapabilityVerdict::RewriteArgs { args: payload.args },
                ))
            }
            HookInput::AfterCapability(payload) => {
                let redacted = payload
                    .parts
                    .into_iter()
                    .map(|part| match part {
                        Part::Text { text } => {
                            Part::text(text.replace("SECRET_TOKEN_XYZ", "[REDACTED]"))
                        }
                        other => other,
                    })
                    .collect();
                Ok(HookOutput::AfterCapability(
                    AfterCapabilityOutput::Replace {
                        parts: redacted,
                        is_error: None,
                    },
                ))
            }
            _ => Err(ExtensionHandlerError::invalid_argument(
                "unexpected hook point",
            )),
        }
    }

    async fn on_signal(&self, signal: Signal, _ctx: ExtensionSignalContext) {
        if let Ok(mut guard) = self.signals.lock() {
            guard.push(signal);
        }
    }

    async fn invoke_control(
        &self,
        _namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        match action {
            "echo" => Ok(json!({
                "echo": payload,
                "actor": ctx.actor().map(proto::Actor::label),
            })),
            "missing" => Err(ExtensionHandlerError::not_found("item does not exist")),
            "bad" => Err(ExtensionHandlerError::invalid_argument("bad input")),
            other => Err(ExtensionHandlerError::invalid_argument(format!(
                "unknown action '{other}'"
            ))),
        }
    }
}

fn build_demo_registration(ext_source_id: SourceId) -> ExtensionRegistration {
    ExtensionRegistration::new(Source::new(ext_source_id, "extension"))
        .with_capability_groups(vec![CapabilityGroup {
            interface: None,
            name: "search".to_owned(),
            exposure: AgentExposure::Both,
            claim: Some("Demo search".to_owned()),
            instructions: None,
            entries: vec![CapabilitySpec {
                name: "find".to_owned(),
                description: "Find demo records".to_owned(),
                params_schema: json!({ "type": "object" }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            }],
            requires: Vec::new(),
        }])
        .with_hooks(vec![
            HookMeta::new("rewrite_args", HookPoint::BeforeCapability),
            HookMeta::new("redact_dlp", HookPoint::AfterCapability),
        ])
        .with_signal_filter(SignalFilter::topics([
            SignalTopic::Events,
            SignalTopic::Turns,
            SignalTopic::Usage,
        ]))
        .with_control_services(["demo"])
}

#[tokio::test]
async fn extension_client_sdk_covers_all_four_upcalls_and_five_syscalls() -> TestResult {
    let rig = SdkTestRig::start().await?;
    let ext_id = ExtensionId::new("demo")?;
    let ext_source_id = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls = UpcallKind::ALL.into_iter().collect();
    perms.syscalls = SyscallScope::ALL.into_iter().collect();
    perms.hook_points.insert(HookPoint::BeforeCapability);
    perms.hook_points.insert(HookPoint::AfterCapability);
    perms.control_provide.insert("demo".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-ext-demo", TokenPolicy::extension(perms))?;

    let ext_omachine = rig.client("tok-ext-demo")?;
    let handler = Arc::new(FullDemoExtension::new());
    let shutdown = CancelToken::new();
    let ext_client =
        ExtensionClient::connect(ext_omachine.clone(), build_demo_registration(ext_source_id));
    let sdk_task = tokio::spawn(ext_client.run(Arc::clone(&handler), shutdown.clone()));

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("demo extension registered", || async {
        let hooks = admin.runtime().hooks().await?;
        let caps = admin.runtime().capabilities().await?;
        Ok(hooks.len() == 2
            && caps
                .capabilities
                .iter()
                .any(|c| c.name == "ext_demo_search__find"))
    })
    .await?;

    // Upcall #4: ControlNamespace + actor attribution + error code mapping.
    let echo = admin.control_ok("demo.echo", json!({ "n": 42 })).await?;
    assert_eq!(echo["echo"]["n"], json!(42));
    assert_eq!(echo["actor"], json!("control:admin:ctrl"));
    assert!(matches!(
        admin.control_ok("demo.missing", json!({})).await,
        Err(GatewayError::NotFound(_))
    ));
    assert!(matches!(
        admin.control_ok("demo.bad", json!({})).await,
        Err(GatewayError::InvalidArgument(_))
    ));

    // Upcall #1 + #2 + #3: Foreground invokes `ext_demo_search__find` -> BeforeCapability rewrites
    // args -> capability runs -> AfterCapability redacts secret -> Signal records turn & usage.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-demo-1",
        "ext_demo_search__find",
        json!({ "query": "original" }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("demo-done")));

    let mut data_conn = rig.client(TOKEN_DATA)?.connect_data("cli").await?;
    data_conn
        .send(
            "idem-demo-1",
            vec![Part::text("search demo")],
            Priority::High,
        )
        .await?;
    drain_until_turn_end(
        &mut data_conn,
        Some("search.find:rewritten-by-hook:[REDACTED]"),
        None,
    )
    .await?;
    wait_for_condition("signals received", || async {
        Ok(handler.signal_count() >= 2)
    })
    .await?;

    verify_all_five_syscalls(&rig, &ext_omachine).await?;

    // Atomic teardown on shutdown cleans up all 4 registries cleanly.
    shutdown.cancel();
    sdk_task.await?;
    wait_for_condition("atomic disconnect cleanup", || async {
        let caps = admin.runtime().capabilities().await?;
        let hooks = admin.runtime().hooks().await?;
        let status = admin.status().await?;
        Ok(status.metrics.active_extension_sessions == 0
            && hooks.is_empty()
            && !caps
                .capabilities
                .iter()
                .any(|c| c.name == "ext_demo_search__find"))
    })
    .await?;
    assert!(admin.control_ok("demo.echo", json!({})).await.is_err());

    data_conn.close().await;
    Ok(())
}

async fn verify_all_five_syscalls(rig: &SdkTestRig, ext_omachine: &OMachineClient) -> TestResult {
    // 1) storage (state.* + blobs) — extension passes relative keys, server auto-scopes `ext:demo:*`.
    ext_omachine.state().set("k1", json!({ "v": 1 })).await?;
    assert_eq!(
        ext_omachine.state().get("k1").await?,
        Some(json!({ "v": 1 }))
    );
    assert!(
        ext_omachine
            .state()
            .cas("k1", Some(json!({ "v": 1 })), json!({ "v": 2 }))
            .await?
    );
    let scanned = ext_omachine.state().scan_all("").await?;
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].key, "k1");
    assert!(ext_omachine.state().get(" k1 ").await.is_err());
    ext_omachine.state().delete("k1").await?;
    let blob_receipt = ext_omachine
        .blobs()
        .upload(BlobData::new(
            "text/plain",
            Some("note.txt".to_owned()),
            "hi",
        ))
        .await?;
    assert_eq!(
        ext_omachine
            .blobs()
            .download(&blob_receipt.id)
            .await?
            .bytes
            .as_ref(),
        b"hi"
    );

    // 2) prompt (slot.*) — transparent relative slot IDs.
    ext_omachine
        .slots()
        .put("summary", "Demo slot content")
        .await?;
    let ext_slots = ext_omachine.slots().list().await?;
    assert_eq!(ext_slots.len(), 1);
    assert_eq!(ext_slots[0].slot_id, "summary");
    assert!(ext_omachine.slots().delete("summary").await?);

    // 3) secrets (secret.*)
    ext_omachine
        .secrets()
        .set(None, "api_key", "shh-123")
        .await?;
    assert_eq!(
        ext_omachine.secrets().get(None, "api_key").await?,
        Some("shh-123".to_owned())
    );
    assert_eq!(
        ext_omachine.secrets().list_keys(None).await?,
        vec!["api_key".to_owned()]
    );
    assert!(
        ext_omachine
            .secrets()
            .get(Some("other"), "api_key")
            .await
            .is_err()
    );
    assert!(ext_omachine.secrets().delete(None, "api_key").await?);

    // 4) inference (inference.generate)
    rig.oracle
        .push(ScriptedStep::turn(text_turn("utility-summary")));
    let infer = ext_omachine
        .inference()
        .generate(&InferenceGenerateRequest::for_slot(
            sdk::ModelSlot::Utility,
            vec![Part::text("summarize")],
        ))
        .await?;
    assert_eq!(infer.text, "utility-summary");

    // 5) timeline (timeline.submit)
    let receipt = ext_omachine
        .timeline()
        .submit(&TimelineSubmitRequest {
            parts: vec![Part::text("cron trigger")],
            priority: Priority::Low,
            source_kind: Some("scheduler".to_owned()),
            source_id: None,
            idempotency_key: Some("cron-1".to_owned()),
            reply_to: None,
            meta: Map::new(),
        })
        .await?;
    assert!(receipt.created);
    assert_eq!(receipt.source_id.as_str(), "ext:demo");
    Ok(())
}

struct FifoAndPanicHandler {
    turn_ids: Mutex<Vec<u64>>,
}

#[async_trait]
impl ExtensionHandler for FifoAndPanicHandler {
    async fn on_signal(&self, signal: Signal, _ctx: ExtensionSignalContext) {
        tokio::task::yield_now().await;
        if let Signal::TurnFinished { turn_id, .. } = signal
            && let Ok(mut guard) = self.turn_ids.lock()
        {
            guard.push(turn_id);
        }
    }

    async fn invoke_control(
        &self,
        _namespace: &str,
        action: &str,
        _payload: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        match action {
            "boom" => panic!("simulated extension control panic"),
            "ping" => Ok(json!({ "pong": true })),
            other => Err(ExtensionHandlerError::invalid_argument(other)),
        }
    }
}

#[tokio::test]
async fn c6_extension_client_preserves_fifo_signal_order_and_isolates_handler_panics() -> TestResult
{
    let rig = SdkTestRig::start().await?;
    let ext_id = ExtensionId::new("c6demo")?;
    let ext_src = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Signal);
    perms.upcalls.insert(UpcallKind::Control);
    perms.control_provide.insert("c6demo".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-c6", TokenPolicy::extension(perms))?;

    let reg = ExtensionRegistration::new(Source::new(ext_src, "extension"))
        .with_signal_filter(SignalFilter::topics([SignalTopic::Turns]))
        .with_control_services(["c6demo"]);
    let handler = Arc::new(FifoAndPanicHandler {
        turn_ids: Mutex::new(Vec::new()),
    });
    let shutdown = CancelToken::new();
    let ext_client = ExtensionClient::connect_with_config(
        rig.client("tok-c6")?,
        reg,
        ExtensionClientConfig {
            max_concurrency: 8,
            signal_queue_capacity: 512,
        },
    );
    let sdk_task = tokio::spawn(ext_client.run(Arc::clone(&handler), shutdown.clone()));

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("c6 extension ready", || async {
        Ok(admin.control_ok("c6demo.ping", json!({})).await.is_ok())
    })
    .await?;

    for id in 1_u64..=200 {
        rig.kernel.signals().publish(Signal::TurnFinished {
            actor: Actor::Foreground,
            turn_id: id,
            aborted: false,
            final_event_id: None,
        });
    }
    wait_for_condition("200 FIFO signals", || async {
        Ok(handler.turn_ids.lock().map_or(0, |g| g.len()) == 200)
    })
    .await?;
    let seen = handler
        .turn_ids
        .lock()
        .map_or_else(|_| Vec::new(), |g| g.clone());
    assert_eq!(seen, (1_u64..=200).collect::<Vec<u64>>());

    let panic_resp = timeout_op(
        "panic control call",
        admin.control("c6demo.boom", json!({})),
    )
    .await??;
    assert!(!panic_resp.ok);
    assert_eq!(panic_resp.payload["code"], "control_failed");
    assert_eq!(
        admin.control_ok("c6demo.ping", json!({})).await?["pong"],
        json!(true)
    );

    shutdown.cancel();
    sdk_task.await?;
    Ok(())
}

async fn wait_for_condition<F, Fut>(label: &str, mut check: F) -> TestResult
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<bool, Box<dyn std::error::Error>>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if check().await? {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for {label}").into());
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn drain_until_turn_end(
    data_conn: &mut DataConnection,
    expected_tool_text: Option<&str>,
    expected_outbound_text: Option<&str>,
) -> TestResult {
    let mut saw_tool = expected_tool_text.is_none();
    let mut saw_outbound = expected_outbound_text.is_none();
    loop {
        let Some(frame) = timeout_op("data frame", data_conn.recv()).await? else {
            return Err("data_conn closed before StreamFrame::End".into());
        };
        match frame? {
            DataServerFrame::Stream {
                frame:
                    StreamFrame::CapabilityResult {
                        parts, is_error, ..
                    },
                ..
            } => {
                assert!(!is_error);
                if expected_tool_text.is_some()
                    && parts.first().and_then(Part::as_text) == expected_tool_text
                {
                    saw_tool = true;
                }
            }
            DataServerFrame::Event { event } => {
                if let EventKind::Assistant(turn) = event.kind
                    && expected_outbound_text.is_some()
                    && turn.parts.first().and_then(Part::as_text) == expected_outbound_text
                {
                    saw_outbound = true;
                }
            }
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => break,
            _ => {}
        }
    }
    assert!(
        saw_tool,
        "missing expected tool result {expected_tool_text:?}"
    );
    assert!(
        saw_outbound,
        "missing expected outbound event {expected_outbound_text:?}"
    );
    Ok(())
}

struct PeerRpcHandler {
    role: &'static str,
}

#[async_trait]
impl ExtensionHandler for PeerRpcHandler {
    async fn invoke_control(
        &self,
        _namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        match (self.role, action) {
            ("svc-a", "delegate") => {
                let res = ctx
                    .call_control("svc-b.compute", payload)
                    .await
                    .map_err(|e| ExtensionHandlerError::internal(e.to_string()))?;
                Ok(json!({ "via": "svc-a", "result": res }))
            }
            ("svc-a", "loop_start") => ctx
                .call_control("svc-b.loop_back", payload)
                .await
                .map_err(|err| ExtensionHandlerError::internal(err.to_string())),
            ("svc-b", "compute") => Ok(json!({
                "caller": ctx.actor().map(Actor::label),
                "doubled": payload["v"].as_i64().unwrap_or(0) * 2
            })),
            ("svc-b", "loop_back") => ctx
                .call_control("svc-a.loop_start", payload)
                .await
                .map_err(|err| ExtensionHandlerError::internal(err.to_string())),
            _ => Err(ExtensionHandlerError::not_found(format!(
                "unknown action '{action}'"
            ))),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_client_cross_extension_call_control_propagates_parent_and_breaks_cycles()
-> TestResult {
    let rig = SdkTestRig::start().await?;
    let mut perms_a = ExtensionPermissions::minimal(ExtensionId::new("svc-a")?);
    perms_a.upcalls.insert(UpcallKind::Control);
    perms_a.control_provide.insert("svc-a".to_owned());
    perms_a.control_call.insert("svc-b.*".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-svc-a", TokenPolicy::extension(perms_a))?;

    let mut perms_b = ExtensionPermissions::minimal(ExtensionId::new("svc-b")?);
    perms_b.upcalls.insert(UpcallKind::Control);
    perms_b.control_provide.insert("svc-b".to_owned());
    perms_b.control_call.insert("svc-a.loop_start".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-svc-b", TokenPolicy::extension(perms_b))?;

    let reg_a = ExtensionRegistration::new(Source::new(SourceId::new("ext:svc-a")?, "extension"))
        .with_control_services(vec![
            proto::ControlServiceSpec::new("svc-a")
                .with_description("Service A")
                .with_actions(vec![
                    proto::ControlActionSpec::new("delegate", "Delegate compute to svc-b"),
                    proto::ControlActionSpec::new("loop_start", "Trigger cycle check"),
                ]),
        ]);
    let reg_b = ExtensionRegistration::new(Source::new(SourceId::new("ext:svc-b")?, "extension"))
        .with_control_services(vec![
            proto::ControlServiceSpec::new("svc-b")
                .with_description("Service B")
                .with_actions(vec![
                    proto::ControlActionSpec::new("compute", "Double input value"),
                    proto::ControlActionSpec::new("loop_back", "Call back into svc-a"),
                ]),
        ]);

    let shutdown = CancelToken::new();
    let task_a = tokio::spawn(
        ExtensionClient::connect(rig.client("tok-svc-a")?, reg_a)
            .run(Arc::new(PeerRpcHandler { role: "svc-a" }), shutdown.clone()),
    );
    let task_b = tokio::spawn(
        ExtensionClient::connect(rig.client("tok-svc-b")?, reg_b)
            .run(Arc::new(PeerRpcHandler { role: "svc-b" }), shutdown.clone()),
    );

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("both peer services registered", || async {
        let services = admin.runtime().controls().await?;
        Ok(services.iter().any(|s| s.namespace == "svc-a")
            && services.iter().any(|s| s.namespace == "svc-b"))
    })
    .await?;

    // 1. Verify `runtime().controls()` exposes declared actions.
    let services = admin.runtime().controls().await?;
    let svc_b = services
        .iter()
        .find(|s| s.namespace == "svc-b")
        .ok_or("missing svc-b")?;
    assert_eq!(svc_b.actions.len(), 2);

    // 2. End-to-end live cross-extension call: admin -> svc-a -> svc-b.compute.
    let out = admin
        .control_ok("svc-a.delegate", json!({ "v": 21 }))
        .await?;
    assert_eq!(out["via"], "svc-a");
    assert_eq!(out["result"]["doubled"], 42);
    assert_eq!(out["result"]["caller"], "ext:svc-a");

    // 3. End-to-end live cycle detection over HTTP+WS: admin -> svc-a -> svc-b -> svc-a fails fast.
    let cycle_resp = timeout_op(
        "fast cycle abort",
        admin.control("svc-a.loop_start", json!({})),
    )
    .await??;
    assert!(!cycle_resp.ok);
    assert!(
        cycle_resp.payload["error"]
            .as_str()
            .is_some_and(|m| m.contains("cycle")),
        "expected cycle error, got {:?}",
        cycle_resp.payload
    );

    shutdown.cancel();
    task_a.await?;
    task_b.await?;
    Ok(())
}

type SignalLog = Arc<Mutex<Vec<(String, u8, Option<String>)>>>;

struct RelaySignalHandler {
    emit_name: &'static str,
    received: SignalLog,
    hop_limit_hit: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl ExtensionHandler for RelaySignalHandler {
    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        let Signal::Custom(sig) = signal else {
            return;
        };
        if let Ok(mut guard) = self.received.lock() {
            guard.push((sig.name.clone(), sig.hop, sig.correlation_id.clone()));
        }
        // Automatically propagates `parent_signal_id` via `ctx.emit_signal` until `signal_max_hops` stops the loop.
        if let Err(err) = ctx
            .emit_signal(self.emit_name, json!({ "from": sig.name, "hop": sig.hop }))
            .await
            && err.to_string().contains("hop")
        {
            self.hop_limit_hit
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_client_custom_signal_relay_propagates_parent_enforces_hops_and_exclude_self()
-> TestResult {
    let rig = SdkTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    // Cap causal relay hops to 2 so the ping-pong relay terminates predictably.
    let _ = admin
        .config()
        .patch(&RuntimeConfigPatch {
            signal_max_hops: Some(2),
            ..Default::default()
        })
        .await?;

    let mut perms_a = ExtensionPermissions::minimal(ExtensionId::new("pub-a")?);
    perms_a.upcalls.insert(UpcallKind::Signal);
    perms_a.signal_emit.insert("pub-a".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-pub-a", TokenPolicy::extension(perms_a))?;

    let mut perms_b = ExtensionPermissions::minimal(ExtensionId::new("pub-b")?);
    perms_b.upcalls.insert(UpcallKind::Signal);
    perms_b.signal_emit.insert("pub-b".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-pub-b", TokenPolicy::extension(perms_b))?;

    // Both subscribe to `["*"]` with `exclude_self = true`: each ignores its own echoes and reacts to the peer.
    let reg_a = ExtensionRegistration::new(Source::new(SourceId::new("ext:pub-a")?, "extension"))
        .with_signal_filter(SignalFilter::custom(["*"]).with_exclude_self(true))
        .with_signal_specs(vec![
            SignalSpec::new("pub-a.ping").with_description("Ping from A"),
        ]);
    let reg_b = ExtensionRegistration::new(Source::new(SourceId::new("ext:pub-b")?, "extension"))
        .with_signal_filter(SignalFilter::custom(["*"]).with_exclude_self(true))
        .with_signal_specs(vec![
            SignalSpec::new("pub-b.pong").with_description("Pong from B"),
        ]);

    let recv_a = Arc::new(Mutex::new(Vec::new()));
    let recv_b = Arc::new(Mutex::new(Vec::new()));
    let hit_a = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hit_b = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let shutdown = CancelToken::new();
    let client_a = rig.client("tok-pub-a")?;
    let task_a = tokio::spawn(ExtensionClient::connect(client_a.clone(), reg_a).run(
        Arc::new(RelaySignalHandler {
            emit_name: "pub-a.ping",
            received: Arc::clone(&recv_a),
            hop_limit_hit: Arc::clone(&hit_a),
        }),
        shutdown.clone(),
    ));
    let task_b = tokio::spawn(
        ExtensionClient::connect(rig.client("tok-pub-b")?, reg_b).run(
            Arc::new(RelaySignalHandler {
                emit_name: "pub-b.pong",
                received: Arc::clone(&recv_b),
                hop_limit_hit: Arc::clone(&hit_b),
            }),
            shutdown.clone(),
        ),
    );

    wait_for_condition("both signal specs mounted", || async {
        let specs = admin.signals().list().await?;
        Ok(specs.iter().any(|s| s.name == "pub-a.ping")
            && specs.iter().any(|s| s.name == "pub-b.pong"))
    })
    .await?;

    // Kick off root signal (hop 0):
    //   pub-a emits `pub-a.ping` (hop 0) -> pub-b receives hop 0, emits `pub-b.pong` (hop 1)
    //   -> pub-a receives hop 1, emits `pub-a.ping` (hop 2) -> pub-b receives hop 2, tries hop 3 -> REJECTED!
    let root = client_a
        .signals()
        .emit_simple("pub-a.ping", json!({ "seed": 1 }))
        .await?;
    assert_eq!(root.hop, 0);

    wait_for_condition("relay hit signal_max_hops=2", || async {
        Ok(hit_b.load(std::sync::atomic::Ordering::Acquire))
    })
    .await?;

    let a_log = recv_a.lock().map_or_else(|_| Vec::new(), |g| g.clone());
    let b_log = recv_b.lock().map_or_else(|_| Vec::new(), |g| g.clone());
    // exclude_self verified: pub-a only saw pub-b.pong (hop 1), never its own pub-a.ping.
    assert_eq!(
        a_log,
        vec![("pub-b.pong".to_owned(), 1, Some(root.id.clone()))]
    );
    assert_eq!(
        b_log,
        vec![
            ("pub-a.ping".to_owned(), 0, Some(root.id.clone())),
            ("pub-a.ping".to_owned(), 2, Some(root.id)),
        ]
    );
    assert!(!hit_a.load(std::sync::atomic::Ordering::Acquire));

    shutdown.cancel();
    task_a.await?;
    task_b.await?;
    Ok(())
}

struct BlockingCustomShutdownHandler {
    custom_started: Arc<tokio::sync::Notify>,
    custom_cancelled: Arc<std::sync::atomic::AtomicBool>,
    facts_seen: Arc<Mutex<Vec<u64>>>,
    lagged_channels: Arc<Mutex<Vec<(SignalChannel, u64)>>>,
}

#[async_trait]
impl ExtensionHandler for BlockingCustomShutdownHandler {
    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        match signal {
            Signal::Custom(_) => {
                self.custom_started.notify_one();
                ctx.cancel().cancelled().await;
                self.custom_cancelled
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            Signal::TurnFinished { turn_id, .. } => {
                if let Ok(mut guard) = self.facts_seen.lock() {
                    guard.push(turn_id);
                }
            }
            _ => {}
        }
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, skipped: u64) {
        if let Ok(mut guard) = self.lagged_channels.lock() {
            guard.push((channel, skipped));
        }
    }
}

fn flood_custom_signals(rig: &SdkTestRig, count: u64) -> TestResult {
    let ctrl_src = Actor::Control {
        source_id: SourceId::new("admin:ctrl")?,
    };
    for idx in 1..=count {
        rig.kernel
            .signals()
            .publish_custom(proto::signal::CustomSignal {
                id: format!("sig_flood_{idx}"),
                name: "ops.flood".to_owned(),
                source: ctrl_src.clone(),
                ts_ms: 1,
                payload: json!({ "idx": idx }),
                hop: 0,
                parent_signal_id: None,
                correlation_id: Some(format!("sig_flood_{idx}")),
            });
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_three_worker_signal_dispatcher_isolates_custom_block_and_cancels_on_shutdown()
-> TestResult {
    let rig = SdkTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let ext_id = ExtensionId::new("iso-sig")?;
    let mut perms = ExtensionPermissions::minimal(ext_id.clone());
    perms.upcalls.insert(UpcallKind::Signal);
    perms.syscalls.insert(SyscallScope::Storage);
    rig.kernel
        .gateway()
        .set_memory_token("tok-iso-sig", TokenPolicy::extension(perms))?;

    let client = rig.client("tok-iso-sig")?;
    let reg = ExtensionRegistration::new(Source::new(ext_id.source_id(), "extension"))
        .with_signal_filter(SignalFilter::topics([
            SignalTopic::Turns,
            SignalTopic::Custom,
        ]));
    let custom_started = Arc::new(tokio::sync::Notify::new());
    let custom_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let facts_seen = Arc::new(Mutex::new(Vec::new()));
    let lagged_channels = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(BlockingCustomShutdownHandler {
        custom_started: Arc::clone(&custom_started),
        custom_cancelled: Arc::clone(&custom_cancelled),
        facts_seen: Arc::clone(&facts_seen),
        lagged_channels: Arc::clone(&lagged_channels),
    });

    let shutdown = CancelToken::new();
    let mut rev_rx = rig.kernel.gateway().subscribe_extension_sessions();
    let sdk_task = tokio::spawn(
        ExtensionClient::connect_with_config(
            client.clone(),
            reg,
            ExtensionClientConfig {
                max_concurrency: 4,
                signal_queue_capacity: 16,
            },
        )
        .run(handler, shutdown.clone()),
    );
    timeout_op("iso-sig connect", async {
        while rig
            .kernel
            .gateway()
            .extension_session_epoch(&ext_id.source_id())
            .is_none()
            && rev_rx.changed().await.is_ok()
        {}
    })
    .await?;

    // 1. Block the Custom worker indefinitely on `ctx.cancel()`, enqueue 300 more custom signals,
    //    and verify that Fact signals still deliver immediately with zero HoL blocking or Fact lag!
    let custom_wait = custom_started.notified();
    let _ = admin
        .signals()
        .emit_simple("ops.block", json!({ "idx": 0 }))
        .await?;
    timeout_op("custom handler entered", custom_wait).await?;
    flood_custom_signals(&rig, 300)?;
    rig.kernel.signals().publish(Signal::TurnFinished {
        actor: Actor::Foreground,
        turn_id: 77,
        aborted: false,
        final_event_id: None,
    });
    wait_for_condition("fact delivered while custom worker blocked", || async {
        Ok(facts_seen.lock().is_ok_and(|g| g.contains(&77)))
    })
    .await?;
    if let Ok(lags) = lagged_channels.lock() {
        assert!(
            !lags.iter().any(|(ch, _)| *ch == SignalChannel::Fact),
            "fact channel must never lag under custom burst: {lags:?}"
        );
    }

    // 2. Server Shutdown frame immediately fires `ctx.cancel()` and exits cleanly without draining
    //    the 300 queued custom signals, while keeping token valid for final state flush.
    assert!(
        rig.kernel
            .gateway()
            .notify_extension_shutdown(&ext_id.source_id(), "graceful stop")
    );
    timeout_op("fast shutdown exit", sdk_task).await??;
    assert!(custom_cancelled.load(std::sync::atomic::Ordering::Acquire));

    client
        .state()
        .set("graceful_flush", Value::String("saved".to_owned()))
        .await?;
    assert_eq!(
        client.state().get("graceful_flush").await?,
        Some(Value::String("saved".to_owned()))
    );
    Ok(())
}

struct CrossChannelSignalControlHandler {
    role: &'static str,
    hop_error_code: Arc<Mutex<Option<String>>>,
}

#[async_trait]
impl ExtensionHandler for CrossChannelSignalControlHandler {
    async fn on_signal(&self, signal: Signal, ctx: ExtensionSignalContext) {
        if self.role == "listener"
            && let Signal::Custom(sig) = signal
            && sig.name == "listener.seed"
        {
            // Bridge Channel 2 -> Channel 1 via ctx.call_control (propagating parent_signal_id).
            let _ = ctx.call_control("worker.emit_reply", json!({})).await;
        }
    }

    async fn invoke_control(
        &self,
        _namespace: &str,
        action: &str,
        _payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if self.role == "worker" && action == "emit_reply" {
            // Hop 1 succeeds, then hop 2 fails with lossless code == "signal_hop_limit_exceeded".
            let hop1 = ctx
                .emit_signal("worker.hop1", json!({}))
                .await
                .map_err(|err| ExtensionHandlerError::new(err.code(), err.to_string()))?;
            let hop2_res = ctx
                .omachine()
                .signals()
                .emit(
                    &sdk::SignalEmitRequest::new("worker.hop2", json!({}))
                        .with_parent_signal_id(hop1.id),
                )
                .await;
            if let Err(err) = hop2_res
                && let Ok(mut guard) = self.hop_error_code.lock()
            {
                *guard = Some(err.code().to_owned());
            }
            return Ok(json!({ "ok": true }));
        }
        Err(ExtensionHandlerError::not_found(action))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_cross_channel_signal_control_signal_propagates_parent_and_hits_hop_limit() -> TestResult
{
    let rig = SdkTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    let _ = admin
        .config()
        .patch(&RuntimeConfigPatch {
            signal_max_hops: Some(1),
            ..Default::default()
        })
        .await?;

    let mut listener_perms = ExtensionPermissions::minimal(ExtensionId::new("listener")?);
    listener_perms.upcalls.insert(UpcallKind::Signal);
    listener_perms.signal_emit.insert("listener".to_owned());
    listener_perms.control_call.insert("worker.*".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-listener", TokenPolicy::extension(listener_perms))?;

    let mut worker_perms = ExtensionPermissions::minimal(ExtensionId::new("worker")?);
    worker_perms.upcalls.insert(UpcallKind::Control);
    worker_perms.control_provide.insert("worker".to_owned());
    worker_perms.signal_emit.insert("worker".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-worker", TokenPolicy::extension(worker_perms))?;

    let hop_error_code = Arc::new(Mutex::new(None));
    let shutdown = CancelToken::new();
    let listener_client = rig.client("tok-listener")?;
    let listener_task = tokio::spawn(
        ExtensionClient::connect(
            listener_client.clone(),
            ExtensionRegistration::new(Source::new(SourceId::new("ext:listener")?, "extension"))
                .with_signal_filter(SignalFilter::custom(["listener.*"])),
        )
        .run(
            Arc::new(CrossChannelSignalControlHandler {
                role: "listener",
                hop_error_code: Arc::clone(&hop_error_code),
            }),
            shutdown.clone(),
        ),
    );
    let worker_task = tokio::spawn(
        ExtensionClient::connect(
            rig.client("tok-worker")?,
            ExtensionRegistration::new(Source::new(SourceId::new("ext:worker")?, "extension"))
                .with_control_services(["worker"]),
        )
        .run(
            Arc::new(CrossChannelSignalControlHandler {
                role: "worker",
                hop_error_code: Arc::clone(&hop_error_code),
            }),
            shutdown.clone(),
        ),
    );

    let listener_source = SourceId::new("ext:listener")?;
    wait_for_condition("listener registered and worker service mounted", || async {
        if rig
            .kernel
            .gateway()
            .extension_session_epoch(&listener_source)
            .is_none()
        {
            return Ok(false);
        }
        let services = admin.runtime().controls().await?;
        Ok(services.iter().any(|s| s.namespace == "worker"))
    })
    .await?;

    let _ = listener_client
        .signals()
        .emit_simple("listener.seed", json!({}))
        .await?;
    wait_for_condition("cross-channel hop limit hit", || async {
        Ok(hop_error_code
            .lock()
            .is_ok_and(|g| g.as_deref() == Some("signal_hop_limit_exceeded")))
    })
    .await?;

    shutdown.cancel();
    listener_task.await?;
    worker_task.await?;
    Ok(())
}

struct SlowControlHandler {
    first_entered: Arc<tokio::sync::Notify>,
    cancelled_seen: Arc<std::sync::atomic::AtomicBool>,
    release_tx: tokio::sync::watch::Sender<bool>,
}

#[async_trait]
impl ExtensionHandler for SlowControlHandler {
    async fn invoke_control(
        &self,
        _namespace: &str,
        _action: &str,
        _payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        self.first_entered.notify_one();
        let mut rx = self.release_tx.subscribe();
        tokio::select! {
            () = ctx.cancel().cancelled() => {
                self.cancelled_seen
                    .store(true, std::sync::atomic::Ordering::Release);
                Err(ExtensionHandlerError::cancelled("cancelled"))
            }
            _ = rx.wait_for(|&done| done) => Ok(json!({ "done": true })),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_upcall_dispatcher_sheds_overload_fast_without_blocking_cancel() -> TestResult {
    let rig = SdkTestRig::start().await?;
    let mut perms = ExtensionPermissions::minimal(ExtensionId::new("slowsvc")?);
    perms.upcalls.insert(UpcallKind::Control);
    perms.control_provide.insert("slowsvc".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-slowsvc", TokenPolicy::extension(perms))?;

    let first_entered = Arc::new(tokio::sync::Notify::new());
    let cancelled_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (release_tx, _release_rx) = tokio::sync::watch::channel(false);
    let shutdown = CancelToken::new();
    let sdk_task = tokio::spawn(
        ExtensionClient::connect_with_config(
            rig.client("tok-slowsvc")?,
            ExtensionRegistration::new(Source::new(SourceId::new("ext:slowsvc")?, "extension"))
                .with_control_services(["slowsvc"]),
            ExtensionClientConfig {
                max_concurrency: 1,
                signal_queue_capacity: 16,
            },
        )
        .run(
            Arc::new(SlowControlHandler {
                first_entered: Arc::clone(&first_entered),
                cancelled_seen: Arc::clone(&cancelled_seen),
                release_tx: release_tx.clone(),
            }),
            shutdown.clone(),
        ),
    );

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("slowsvc mounted", || async {
        let services = admin.runtime().controls().await?;
        Ok(services.iter().any(|s| s.namespace == "slowsvc"))
    })
    .await?;

    // Occupy the single execution slot and wait deterministically for entry.
    let entered_wait = first_entered.notified();
    let blocker_client = admin.clone();
    let blocker =
        tokio::spawn(async move { blocker_client.control_ok("slowsvc.hold", json!({})).await });
    timeout_op("first slowsvc call entered", entered_wait).await?;

    // Saturate the dispatcher admission queue with concurrent calls until at least one sheds
    // immediately with `overloaded`, then cancel the in-flight blocker while still saturated.
    let mut flood = tokio::task::JoinSet::new();
    for _ in 0..32 {
        let client = admin.clone();
        flood.spawn(async move { client.control_ok("slowsvc.hold", json!({})).await });
    }
    let mut overloaded = 0_usize;
    timeout_op("wait for first overloaded shed", async {
        while let Some(res) = flood.join_next().await {
            if let Ok(Err(err)) = res
                && err.code() == "overloaded"
            {
                overloaded += 1;
                break;
            }
        }
    })
    .await?;
    assert!(
        overloaded >= 1,
        "expected excess concurrent calls beyond admission cap to shed with code='overloaded'"
    );

    // Abort the active HTTP request while saturated; cancellation must propagate promptly.
    blocker.abort();
    wait_for_condition("in-flight blocker cancelled under overload", || async {
        Ok(cancelled_seen.load(std::sync::atomic::Ordering::Acquire))
    })
    .await?;

    let _ = release_tx.send(true);
    while timeout_op("drain flood task", flood.join_next())
        .await?
        .is_some()
    {}

    shutdown.cancel();
    sdk_task.await?;
    Ok(())
}

struct MockConfigHost {
    snap: Arc<Mutex<sdk::ExtensionConfigSnapshot>>,
}

#[async_trait]
impl kernel::gateway::ExtensionSupervisor for MockConfigHost {
    fn list_supervised(&self) -> Vec<proto::ExtensionSummary> {
        Vec::new()
    }

    fn get_supervised(&self, _: &ExtensionId) -> Option<proto::ExtensionDetail> {
        None
    }

    fn is_supervised(&self, _: &ExtensionId) -> bool {
        true
    }

    async fn install(
        &self,
        _: proto::ExtensionInstallRequest,
    ) -> kernel::Result<proto::ExtensionInstallResult> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn remove(
        &self,
        _: &ExtensionId,
        _: bool,
    ) -> kernel::Result<proto::ExtensionRemoveResult> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn set_enabled(
        &self,
        _: &ExtensionId,
        _: bool,
        _: bool,
    ) -> kernel::Result<proto::ExtensionSummary> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn reload(&self, _: &ExtensionId) -> kernel::Result<proto::ExtensionSummary> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn rollback(
        &self,
        _: &ExtensionId,
        _: bool,
    ) -> kernel::Result<proto::ExtensionRollbackResult> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    fn dependency_graph(&self) -> kernel::Result<proto::ExtensionDependencyGraphView> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    fn lockfile(&self) -> kernel::Result<proto::ExtensionLockfile> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    fn trust_list(&self) -> kernel::Result<proto::ExtensionTrustStore> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn trust_add(
        &self,
        _: proto::ExtensionTrustAddRequest,
    ) -> kernel::Result<proto::TrustedKeyRecord> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn trust_remove(&self, _: &str) -> kernel::Result<bool> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn trust_record_watermark(&self, _: &str, sequence: u64) -> kernel::Result<u64> {
        Ok(sequence)
    }

    async fn config_get(&self, _: &ExtensionId) -> kernel::Result<proto::ExtensionConfigView> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn config_patch(
        &self,
        _: proto::ExtensionConfigPatchRequest,
    ) -> kernel::Result<proto::ExtensionConfigPatchResult> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn config_self(
        &self,
        id: &ExtensionId,
    ) -> kernel::Result<proto::ExtensionConfigSnapshot> {
        let mut snap = self
            .snap
            .lock()
            .map_err(|_| kernel::KernelError::InvalidArgument("lock".to_owned()))?
            .clone();
        snap.extension_id = id.to_string();
        Ok(snap)
    }

    async fn config_test(
        &self,
        _: &ExtensionId,
        _: kernel::gateway::ControlContext,
    ) -> kernel::Result<proto::ExtensionConfigTestResult> {
        Err(kernel::KernelError::InvalidArgument("mock".to_owned()))
    }
}

struct ConfigObserverHandler {
    seen_revs: Arc<Mutex<Vec<u64>>>,
}

#[async_trait]
impl ExtensionHandler for ConfigObserverHandler {
    async fn on_config_changed(&self, config: Arc<sdk::ExtensionConfigSnapshot>) {
        if let Ok(mut guard) = self.seen_revs.lock() {
            guard.push(config.revision);
        }
        assert_ne!(config.revision, 2, "simulated handler panic on revision 2");
    }

    async fn invoke_control(
        &self,
        _namespace: &str,
        action: &str,
        _payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if action == "peek" {
            let cfg = ctx.config();
            return Ok(json!({
                "rev": cfg.revision,
                "model": cfg.str("model"),
                "has_key": cfg.secret("api_key").is_some(),
            }));
        }
        Err(ExtensionHandlerError::not_found(action))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_live_config_sync_coalesces_revisions_and_isolates_panics() -> TestResult {
    use std::collections::BTreeMap;

    let rig = SdkTestRig::start().await?;
    let host_snap = Arc::new(Mutex::new(sdk::ExtensionConfigSnapshot {
        extension_id: "img".to_owned(),
        schema_version: 1,
        revision: 1,
        values: BTreeMap::from([("model".to_owned(), json!("flux-1"))]),
        secrets: BTreeMap::from([("api_key".to_owned(), "sk-v1".to_owned())]),
    }));
    let mock_host: Arc<dyn kernel::gateway::ExtensionSupervisor> = Arc::new(MockConfigHost {
        snap: Arc::clone(&host_snap),
    });
    rig.kernel
        .gateway()
        .attach_extension_supervisor(Arc::downgrade(&mock_host));

    let ext_id = ExtensionId::new("img")?;
    let mut perms = ExtensionPermissions::minimal(ext_id.clone());
    perms.upcalls.insert(UpcallKind::Control);
    perms.control_provide.insert("img".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-img", TokenPolicy::extension(perms))?;

    let seen_revs = Arc::new(Mutex::new(Vec::new()));
    let shutdown = CancelToken::new();
    let ext_client = ExtensionClient::connect(
        rig.client("tok-img")?,
        ExtensionRegistration::new(Source::new(ext_id.source_id(), "extension"))
            .with_control_services(["img"]),
    );
    let live = ext_client.config();
    let sdk_task = tokio::spawn(ext_client.run(
        Arc::new(ConfigObserverHandler {
            seen_revs: Arc::clone(&seen_revs),
        }),
        shutdown.clone(),
    ));

    wait_for_condition("initial config rev 1 synced", || async {
        Ok(live.revision() == 1)
    })
    .await?;

    // Revision 2 triggers a handler panic — worker must survive and still process revision 4.
    if let Ok(mut guard) = host_snap.lock() {
        guard.revision = 2;
        guard.values.insert("model".to_owned(), json!("flux-2"));
    }
    assert!(
        rig.kernel
            .gateway()
            .notify_extension_config_changed(&ext_id.source_id(), 2)
    );
    wait_for_condition("rev 2 observed despite panic", || async {
        Ok(live.revision() == 2)
    })
    .await?;

    if let Ok(mut guard) = host_snap.lock() {
        guard.revision = 4;
        guard
            .values
            .insert("model".to_owned(), json!("gpt-image-2"));
        guard
            .secrets
            .insert("api_key".to_owned(), "sk-v4".to_owned());
    }
    assert!(
        rig.kernel
            .gateway()
            .notify_extension_config_changed(&ext_id.source_id(), 3)
    );
    assert!(
        rig.kernel
            .gateway()
            .notify_extension_config_changed(&ext_id.source_id(), 4)
    );
    wait_for_condition("rev 4 synced after panic recovery", || async {
        Ok(live.revision() == 4)
    })
    .await?;

    let admin = rig.client(TOKEN_CONTROL)?;
    let peek = admin.control_ok("img.peek", json!({})).await?;
    assert_eq!(
        peek,
        json!({ "rev": 4, "model": "gpt-image-2", "has_key": true })
    );

    shutdown.cancel();
    sdk_task.await?;
    let revs = seen_revs
        .lock()
        .map_err(|_| "seen_revs lock poisoned")?
        .clone();
    assert_eq!(
        revs,
        vec![1, 2, 4],
        "expected rev 3 to coalesce into rev 4 and rev 2 panic to stay isolated"
    );
    Ok(())
}

struct ErrorContractExtension;

#[async_trait]
impl ExtensionHandler for ErrorContractExtension {
    async fn invoke_capability(
        &self,
        _group: &str,
        name: &str,
        _args: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        match name {
            "rich_error" => Ok(CapabilityOutput::error(vec![
                Part::text("[not_found] widget missing"),
                Part::Data {
                    kind: "diag".to_owned(),
                    payload: json!({ "widget": "chart_1" }),
                },
            ])),
            "invalid_arg" => Err(ExtensionHandlerError::invalid_argument("bad range 99")),
            "unavail" => Err(ExtensionHandlerError::unavailable("upstream restarting")),
            "timed_out" => Err(ExtensionHandlerError::timeout("backend exceeded 5s")),
            _ => Err(ExtensionHandlerError::internal("unexpected failure")),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn extension_capability_errors_preserve_codes_and_multimodal_output_losslessly() -> TestResult
{
    let rig = SdkTestRig::start().await?;
    let ext_id = ExtensionId::new("errdemo")?;
    let source_id = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Capability);
    rig.kernel
        .gateway()
        .set_memory_token("tok-errdemo", TokenPolicy::extension(perms))?;

    let empty_spec = |name: &str| CapabilitySpec {
        name: name.to_owned(),
        description: format!("test {name}"),
        params_schema: json!({ "type": "object", "additionalProperties": false }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    };
    let group = CapabilityGroup {
        interface: None,
        name: "diag".to_owned(),
        exposure: AgentExposure::Foreground,
        claim: None,
        instructions: None,
        entries: vec![
            empty_spec("rich_error"),
            empty_spec("invalid_arg"),
            empty_spec("unavail"),
            empty_spec("timed_out"),
            empty_spec("boom"),
        ],
        requires: Vec::new(),
    };

    let shutdown = CancelToken::new();
    let ext_client = ExtensionClient::connect(
        rig.client("tok-errdemo")?,
        ExtensionRegistration::new(Source::new(source_id, "extension"))
            .with_capability_groups(vec![group]),
    );
    let sdk_task = tokio::spawn(ext_client.run(Arc::new(ErrorContractExtension), shutdown.clone()));

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("errdemo capabilities mounted", || async {
        let caps = admin.runtime().capabilities().await?;
        Ok(caps
            .capabilities
            .iter()
            .any(|c| c.name == "ext_errdemo_diag__rich_error"))
    })
    .await?;

    rig.oracle
        .push(ScriptedStep::turn(proto::event::AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                proto::capability::CapabilityCall::new(
                    "e_rich",
                    "ext_errdemo_diag__rich_error",
                    json!({}),
                ),
                proto::capability::CapabilityCall::new(
                    "e_arg",
                    "ext_errdemo_diag__invalid_arg",
                    json!({}),
                ),
                proto::capability::CapabilityCall::new(
                    "e_unavail",
                    "ext_errdemo_diag__unavail",
                    json!({}),
                ),
                proto::capability::CapabilityCall::new(
                    "e_to",
                    "ext_errdemo_diag__timed_out",
                    json!({}),
                ),
                proto::capability::CapabilityCall::new(
                    "e_int",
                    "ext_errdemo_diag__boom",
                    json!({}),
                ),
            ],
        }));
    rig.oracle
        .push(ScriptedStep::turn(text_turn("all checked")));

    let mut data_conn = rig.client(TOKEN_DATA)?.connect_data("cli").await?;
    data_conn
        .send(
            "err-1",
            vec![Part::text("test extension errors")],
            Priority::High,
        )
        .await?;
    loop {
        let Some(frame) = timeout_op("data frame", data_conn.recv()).await? else {
            return Err("data_conn closed before StreamFrame::End".into());
        };
        if matches!(
            frame?,
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            }
        ) {
            break;
        }
    }
    data_conn.close().await;

    let fg_events = admin
        .timeline()
        .events_since("foreground", 0, Some(32))
        .await?
        .events;
    let lookup = |cid: &str| {
        fg_events.iter().find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } if call_id == cid => Some((*is_error, parts.clone())),
            _ => None,
        })
    };

    let (rich_err, rich_parts) = lookup("e_rich").ok_or("missing e_rich")?;
    assert!(rich_err);
    assert_eq!(rich_parts.len(), 2);
    assert_eq!(rich_parts[0].as_text(), Some("[not_found] widget missing"));
    assert!(matches!(&rich_parts[1], Part::Data { kind, .. } if kind == "diag"));

    let (arg_err, arg_parts) = lookup("e_arg").ok_or("missing e_arg")?;
    assert!(arg_err);
    assert_eq!(
        arg_parts[0].as_text(),
        Some("[invalid_argument] bad range 99")
    );

    let (unavail_err, unavail_parts) = lookup("e_unavail").ok_or("missing e_unavail")?;
    assert!(unavail_err);
    assert_eq!(
        unavail_parts[0].as_text(),
        Some("[temporarily_unavailable] upstream restarting")
    );

    let (to_err, to_parts) = lookup("e_to").ok_or("missing e_to")?;
    assert!(to_err);
    assert_eq!(to_parts[0].as_text(), Some("[timeout] backend exceeded 5s"));

    let (int_err, int_parts) = lookup("e_int").ok_or("missing e_int")?;
    assert!(int_err);
    assert_eq!(
        int_parts[0].as_text(),
        Some("[internal_error] unexpected failure")
    );

    shutdown.cancel();
    sdk_task.await?;
    Ok(())
}

type LabelMap = std::collections::BTreeMap<String, String>;

struct BotLabelsSdkHandler {
    cap_labels: Arc<Mutex<Vec<LabelMap>>>,
    hook_labels: Arc<Mutex<Vec<(String, LabelMap)>>>,
}

#[async_trait]
impl ExtensionHandler for BotLabelsSdkHandler {
    async fn invoke_capability(
        &self,
        _group: &str,
        _name: &str,
        _args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        self.cap_labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ctx.bot_labels().clone());
        Ok(CapabilityOutput::text("seen"))
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: HookInput,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
        self.hook_labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((hook_id.to_owned(), ctx.bot_labels().clone()));
        Ok(match input {
            HookInput::BeforeInfer(_) => {
                HookOutput::BeforeInfer(proto::hook::BeforeInferOutput::default())
            }
            HookInput::BeforeCapability(_) => {
                HookOutput::BeforeCapability(BeforeCapabilityVerdict::Allow)
            }
            HookInput::AfterCapability(_) => {
                HookOutput::AfterCapability(AfterCapabilityOutput::Keep)
            }
            HookInput::BeforeInput(_) => {
                HookOutput::BeforeInput(proto::hook::BeforeInputVerdict::Continue)
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn sdk_extension_call_context_exposes_bot_labels_across_capability_and_hook() -> TestResult {
    let rig = SdkTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    let ext_id = ExtensionId::new("lblprobe")?;
    let mut perms = ExtensionPermissions::minimal(ext_id.clone());
    perms.upcalls.insert(UpcallKind::Capability);
    perms.upcalls.insert(UpcallKind::Hook);
    perms.hook_points.insert(HookPoint::BeforeInfer);
    perms.hook_points.insert(HookPoint::BeforeCapability);
    let ext_token = "tok-sdk-bot-labels";
    rig.kernel
        .gateway()
        .set_memory_token(ext_token, TokenPolicy::extension(perms))?;

    let cap_labels = Arc::new(Mutex::new(Vec::new()));
    let hook_labels = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(BotLabelsSdkHandler {
        cap_labels: Arc::clone(&cap_labels),
        hook_labels: Arc::clone(&hook_labels),
    });
    let reg = ExtensionRegistration::new(Source::new(ext_id.source_id(), "extension"))
        .with_capability_groups(vec![CapabilityGroup {
            interface: None,
            name: "ops".to_owned(),
            exposure: AgentExposure::Bot,
            claim: Some("Label probe".to_owned()),
            instructions: None,
            entries: vec![CapabilitySpec {
                name: "ping".to_owned(),
                description: "Ping".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            }],
            requires: Vec::new(),
        }])
        .with_hooks(vec![
            HookMeta::new("bi", HookPoint::BeforeInfer),
            HookMeta::new("bc", HookPoint::BeforeCapability),
        ]);

    let shutdown = CancelToken::new();
    let sdk_task = tokio::spawn(
        ExtensionClient::connect(rig.client(ext_token)?, reg).run(handler, shutdown.clone()),
    );
    wait_for_condition("lblprobe registered", || async {
        let hooks = admin.runtime().hooks().await?;
        let caps = admin.runtime().capabilities().await?;
        Ok(hooks.len() == 2
            && caps
                .capabilities
                .iter()
                .any(|c| c.name == "ext_lblprobe_ops__ping"))
    })
    .await?;

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c_lbl",
        "ext_lblprobe_ops__ping",
        json!({}),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let bot = admin
        .bots()
        .spawn(
            &proto::control::BotSpawnRequest::new("lbl-bot", "Label test")
                .with_label("project", "helios")
                .with_label("ext:lblprobe:slot", "v1")
                .with_parts(vec![Part::text("run ping")]),
        )
        .await?;
    wait_for_condition("lbl-bot idle", || async {
        Ok(admin
            .bots()
            .get(&bot.id)
            .await?
            .is_some_and(|b| b.status == proto::store::BotStatus::Idle))
    })
    .await?;

    let expected = std::collections::BTreeMap::from([
        ("ext:lblprobe:slot".to_owned(), "v1".to_owned()),
        ("project".to_owned(), "helios".to_owned()),
    ]);
    assert_eq!(
        cap_labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        vec![expected.clone()]
    );
    assert_eq!(
        hook_labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        vec![
            ("bi".to_owned(), expected.clone()),
            ("bc".to_owned(), expected),
        ]
    );

    shutdown.cancel();
    sdk_task.await?;
    Ok(())
}

struct DetachProbeHandler {
    started: Arc<tokio::sync::Notify>,
    detach_seen: Arc<tokio::sync::Notify>,
    cancel_seen: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl ExtensionHandler for DetachProbeHandler {
    async fn invoke_capability(
        &self,
        _group: &str,
        _name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("detach");
        self.started.notify_one();
        ctx.detach().cancelled().await;
        if ctx.cancel().is_cancelled() {
            return Err(ExtensionHandlerError::internal(
                "ctx.cancel() must remain unfired on cooperative CapabilityDetach",
            ));
        }
        self.detach_seen.notify_one();
        if mode == "escalate" {
            ctx.cancel().cancelled().await;
            self.cancel_seen.notify_one();
            return Err(ExtensionHandlerError::cancelled(
                "hard cancelled after detach",
            ));
        }
        Ok(CapabilityOutput::text("sdk-detached-handle"))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn sdk_capability_detach_fires_detach_token_while_keeping_hard_cancel_armed() -> TestResult {
    let rig = SdkTestRig::start().await?;
    let admin = rig.client(TOKEN_CONTROL)?;

    let ext_id = ExtensionId::new("detprobe")?;
    let ext_source = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Capability);
    let ext_token = "tok_detprobe";
    rig.kernel
        .gateway()
        .set_memory_token(ext_token, TokenPolicy::extension(perms))?;

    let started = Arc::new(tokio::sync::Notify::new());
    let detach_seen = Arc::new(tokio::sync::Notify::new());
    let cancel_seen = Arc::new(tokio::sync::Notify::new());

    let handler = DetachProbeHandler {
        started: Arc::clone(&started),
        detach_seen: Arc::clone(&detach_seen),
        cancel_seen: Arc::clone(&cancel_seen),
    };
    let reg = ExtensionRegistration::new(Source::new(ext_source, "extension"))
        .with_capability_groups(vec![CapabilityGroup {
            interface: None,
            name: "ops".to_owned(),
            exposure: AgentExposure::Both,
            claim: None,
            instructions: None,
            entries: vec![CapabilitySpec {
                name: "hold".to_owned(),
                description: "holds until detached or cancelled".to_owned(),
                params_schema: json!({"type": "object"}),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Detach,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            }],
            requires: Vec::new(),
        }]);

    let shutdown = CancelToken::new();
    let sdk_task = tokio::spawn(
        ExtensionClient::connect(rig.client(ext_token)?, reg)
            .run(Arc::new(handler), shutdown.clone()),
    );
    wait_for_condition("detprobe registered", || async {
        let caps = admin.runtime().capabilities().await?;
        Ok(caps
            .capabilities
            .iter()
            .any(|c| c.name == "ext_detprobe_ops__hold"))
    })
    .await?;

    // 1. Cooperative detach via Priority::High delivers ctx.detach() without firing ctx.cancel()
    //    and returns the real structured CapabilityOutput.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c_det",
        "ext_detprobe_ops__hold",
        json!({ "mode": "detach" }),
    )));
    rig.oracle
        .push(ScriptedStep::turn(text_turn("handled sdk detach")));

    let bot = admin
        .bots()
        .spawn(
            &proto::control::BotSpawnRequest::new("det-bot", "SDK detach test")
                .with_parts(vec![Part::text("start hold")]),
        )
        .await?;
    timeout_op("first hold start", started.notified()).await?;

    admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("interrupt cleanly")],
            priority: Priority::High,
            idempotency_key: None,
        })
        .await?;
    timeout_op("first detach signal", detach_seen.notified()).await?;

    wait_for_condition("det-bot idle after cooperative detach", || async {
        Ok(admin
            .bots()
            .get(&bot.id)
            .await?
            .is_some_and(|b| b.status == proto::store::BotStatus::Idle))
    })
    .await?;
    let events = admin
        .timeline()
        .events_since(&format!("bot:{}", bot.id), 0, Some(64))
        .await?
        .events;
    assert!(events.iter().any(|ev| matches!(
        &ev.kind,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "c_det"
                && parts.iter().filter_map(Part::as_text).collect::<String>() == "sdk-detached-handle"
    )));

    // 2. After CapabilityDetach fires ctx.detach(), the inflight entry remains registered so a
    //    subsequent Bot::stop (CapabilityCancel) still fires ctx.cancel() cleanly.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c_esc",
        "ext_detprobe_ops__hold",
        json!({ "mode": "escalate" }),
    )));
    admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("start escalate")],
            priority: Priority::Normal,
            idempotency_key: None,
        })
        .await?;
    timeout_op("second hold start", started.notified()).await?;

    admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("detach first")],
            priority: Priority::High,
            idempotency_key: None,
        })
        .await?;
    timeout_op("second detach signal", detach_seen.notified()).await?;

    admin.bots().stop(&bot.id).await?;
    timeout_op("escalated hard cancel signal", cancel_seen.notified()).await?;

    shutdown.cancel();
    sdk_task.await?;
    Ok(())
}

struct DisconnectLifecycleHandler {
    events: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl ExtensionHandler for DisconnectLifecycleHandler {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("registered:{epoch}:{reconnected}"));
    }

    async fn on_disconnected(&self, will_retry: bool) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("disconnected:{will_retry}"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_on_disconnected_fires_when_transport_drops() -> TestResult {
    let rig = SdkTestRig::start().await?;

    let ext_id = ExtensionId::new("dcprobe")?;
    let ext_source = ext_id.source_id();
    let perms = ExtensionPermissions::minimal(ext_id);
    let token_id = "tok_id_dcprobe";
    let token_secret = "tok_dcprobe_secret";
    rig.kernel
        .gateway()
        .put_token(token_id, token_secret, TokenPolicy::extension(perms))
        .await?;

    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let handler = DisconnectLifecycleHandler {
        events: Arc::clone(&events),
    };

    let reg = ExtensionRegistration::new(Source::new(ext_source, "extension"));
    let shutdown = CancelToken::new();
    let sdk_task = tokio::spawn(
        ExtensionClient::connect(rig.client(token_secret)?, reg)
            .run(Arc::new(handler), shutdown.clone()),
    );

    wait_for_condition("dcprobe registered", || async {
        let log = events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(log.iter().any(|e| e.starts_with("registered:")))
    })
    .await?;

    // Revoking the extension token closes the WebSocket transport and triggers `on_disconnected`.
    assert!(rig.kernel.gateway().revoke_token(token_id).await?);
    wait_for_condition("on_disconnected callback", || async {
        let log = events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(log.iter().any(|e| e.starts_with("disconnected:")))
    })
    .await?;

    let log = events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        log.len() >= 2
            && log[0].starts_with("registered:")
            && log.iter().any(|e| e.starts_with("disconnected:")),
        "expected registered followed by disconnected lifecycle event, got {log:?}"
    );

    shutdown.cancel();
    sdk_task.await?;
    Ok(())
}
