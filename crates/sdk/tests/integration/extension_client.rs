// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end tests for [`sdk::ExtensionClient`] and [`sdk::ExtensionHandler`]:
//! all four Upcalls (`Capability`, `Hook`, `Observe`, `Control`), all five Syscalls
//! (`storage`, `timeline`, `prompt`, `inference`, `secrets`), strict FIFO observe ordering,
//! panic-isolated handler dispatch, dual-channel `Fact`/`Stream` burst isolation, and
//! clean exit on server `Shutdown` frames.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::gateway::TokenPolicy;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority, Source};
use proto::hook::{
    AfterCapabilityOutput, BeforeCapabilityVerdict, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::observe::{ObserveChannel, ObserveEvent, ObserveFilter, ObserveTopic};
use proto::wire::{DataServerFrame, ExtensionRegistration, StreamFrame};
use proto::{
    Actor, ExtensionId, ExtensionPermissions, Map, SourceId, SyscallScope, UpcallKind, Value,
};
use sdk::{
    CancelToken, DataConnection, ExtensionCallContext, ExtensionClient, ExtensionClientConfig,
    ExtensionHandler, ExtensionHandlerError, GatewayError, InferenceGenerateRequest,
    OMachineClient, TimelineSubmitRequest,
};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, SdkTestRig, TOKEN_CONTROL, TOKEN_DATA, call_turn, text_turn, timeout_op,
};

struct FullDemoExtension {
    observed: Mutex<Vec<ObserveEvent>>,
}

impl FullDemoExtension {
    fn new() -> Self {
        Self {
            observed: Mutex::new(Vec::new()),
        }
    }

    fn observed_count(&self) -> usize {
        self.observed.lock().map_or(0, |guard| guard.len())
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
    ) -> std::result::Result<Vec<Part>, ExtensionHandlerError> {
        let _ = ctx.progress(Some("working".to_owned())).await;
        assert_eq!(ctx.actor(), Some(&proto::Actor::Foreground));
        assert!(ctx.bot_id().is_none());
        let query = args["query"].as_str().unwrap_or("");
        Ok(vec![Part::text(format!(
            "{group}.{name}:{query}:SECRET_TOKEN_XYZ"
        ))])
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

    async fn on_observe(&self, event: ObserveEvent) {
        if let Ok(mut guard) = self.observed.lock() {
            guard.push(event);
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
            name: "search".to_owned(),
            exposure: CapabilityExposure::Both,
            claim: Some("Demo search".to_owned()),
            instructions: None,
            entries: vec![CapabilitySpec {
                name: "find".to_owned(),
                description: "Find demo records".to_owned(),
                params_schema: json!({ "type": "object" }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            }],
        }])
        .with_hooks(vec![
            HookMeta::new("rewrite_args", HookPoint::BeforeCapability),
            HookMeta::new("redact_dlp", HookPoint::AfterCapability),
        ])
        .with_observe(ObserveFilter::topics([
            ObserveTopic::Events,
            ObserveTopic::Turns,
            ObserveTopic::Usage,
        ]))
        .with_control_namespaces(vec!["demo".to_owned()])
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
    perms.control_namespaces.insert("demo".to_owned());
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
    // args -> capability runs -> AfterCapability redacts secret -> Observe records turn & usage.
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
    wait_for_condition("observe events received", || async {
        Ok(handler.observed_count() >= 2)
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
        .generate(&InferenceGenerateRequest {
            parts: vec![Part::text("summarize")],
            ..InferenceGenerateRequest::default()
        })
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
    async fn on_observe(&self, event: ObserveEvent) {
        tokio::task::yield_now().await;
        if let ObserveEvent::TurnFinished { turn_id, .. } = event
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
async fn c6_extension_client_preserves_fifo_observe_order_and_isolates_handler_panics() -> TestResult
{
    let rig = SdkTestRig::start().await?;
    let ext_id = ExtensionId::new("c6demo")?;
    let ext_src = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Observe);
    perms.upcalls.insert(UpcallKind::Control);
    perms.control_namespaces.insert("c6demo".to_owned());
    rig.kernel
        .gateway()
        .set_memory_token("tok-c6", TokenPolicy::extension(perms))?;

    let reg = ExtensionRegistration::new(Source::new(ext_src, "extension"))
        .with_observe(ObserveFilter::topics([ObserveTopic::Turns]))
        .with_control_namespaces(vec!["c6demo".to_owned()]);
    let handler = Arc::new(FifoAndPanicHandler {
        turn_ids: Mutex::new(Vec::new()),
    });
    let shutdown = CancelToken::new();
    let ext_client = ExtensionClient::connect_with_config(
        rig.client("tok-c6")?,
        reg,
        ExtensionClientConfig {
            max_concurrency: 8,
            observe_queue_capacity: 512,
        },
    );
    let sdk_task = tokio::spawn(ext_client.run(Arc::clone(&handler), shutdown.clone()));

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("c6 extension ready", || async {
        Ok(admin.control_ok("c6demo.ping", json!({})).await.is_ok())
    })
    .await?;

    for id in 1_u64..=200 {
        rig.kernel.observe().publish(ObserveEvent::TurnFinished {
            actor: Actor::Foreground,
            turn_id: id,
            aborted: false,
            final_event_id: None,
        });
    }
    wait_for_condition("200 FIFO observe events", || async {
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

struct DualChannelHandler {
    observed_facts: Arc<Mutex<Vec<ObserveEvent>>>,
    lagged_channels: Arc<Mutex<Vec<(ObserveChannel, u64)>>>,
    stream_entered: Arc<tokio::sync::Notify>,
    stream_released: Arc<std::sync::atomic::AtomicBool>,
    release_stream: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl ExtensionHandler for DualChannelHandler {
    async fn on_observe(&self, event: ObserveEvent) {
        if event.topic().channel() == ObserveChannel::Stream {
            if !self
                .stream_released
                .load(std::sync::atomic::Ordering::Acquire)
            {
                self.stream_entered.notify_waiters();
                while !self
                    .stream_released
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    self.release_stream.notified().await;
                }
            }
            return;
        }
        if event.topic().channel() == ObserveChannel::Fact
            && let Ok(mut guard) = self.observed_facts.lock()
        {
            guard.push(event);
        }
    }

    async fn on_observe_lagged(&self, channel: ObserveChannel, skipped: u64) {
        if let Ok(mut guard) = self.lagged_channels.lock() {
            guard.push((channel, skipped));
        }
    }
}

#[tokio::test]
async fn extension_client_exits_cleanly_on_shutdown_frame_and_isolates_dual_channel_observe()
-> TestResult {
    let rig = SdkTestRig::start().await?;
    let ext_id = ExtensionId::new("obs-guard")?;
    let mut perms = ExtensionPermissions::minimal(ext_id.clone());
    perms.upcalls.insert(UpcallKind::Observe);
    perms.syscalls.insert(SyscallScope::Storage);
    rig.kernel
        .gateway()
        .set_memory_token("tok-obs-guard", TokenPolicy::extension(perms))?;

    let client = rig.client("tok-obs-guard")?;
    let reg = ExtensionRegistration::new(Source::new(ext_id.source_id(), "extension"))
        .with_observe(ObserveFilter::all());
    let ext_client = ExtensionClient::connect_with_config(
        client.clone(),
        reg,
        ExtensionClientConfig {
            max_concurrency: 4,
            observe_queue_capacity: 16,
        },
    );
    let observed_facts = Arc::new(Mutex::new(Vec::new()));
    let lagged_channels = Arc::new(Mutex::new(Vec::new()));
    let stream_entered = Arc::new(tokio::sync::Notify::new());
    let stream_released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let release_stream = Arc::new(tokio::sync::Notify::new());
    let handler = Arc::new(DualChannelHandler {
        observed_facts: Arc::clone(&observed_facts),
        lagged_channels: Arc::clone(&lagged_channels),
        stream_entered: Arc::clone(&stream_entered),
        stream_released: Arc::clone(&stream_released),
        release_stream: Arc::clone(&release_stream),
    });

    let shutdown = CancelToken::new();
    let mut rev_rx = rig.kernel.gateway().subscribe_extension_sessions();
    let sdk_task = tokio::spawn(ext_client.run(handler, shutdown.clone()));

    timeout_op("extension connect watch", async {
        while rig
            .kernel
            .gateway()
            .extension_session_epoch(&ext_id.source_id())
            .is_none()
            && rev_rx.changed().await.is_ok()
        {}
    })
    .await?;

    // Saturate the 16-slot Stream channel while the sequential worker is paused on the first
    // Stream frame, THEN publish 2 durable Facts and release the worker: a single shared FIFO
    // queue would have dropped the trailing Facts behind the 1,000-frame Stream burst.
    let stream_blocked = stream_entered.notified();
    publish_stream_burst_then_facts(&rig, stream_blocked).await?;
    // Allow WS transport a brief moment to enqueue the burst before releasing the worker.
    tokio::time::sleep(Duration::from_millis(30)).await;
    stream_released.store(true, std::sync::atomic::Ordering::Release);
    release_stream.notify_waiters();

    wait_for_condition("2 facts received after saturated stream burst", || async {
        Ok(observed_facts.lock().is_ok_and(|g| g.len() >= 2))
    })
    .await?;

    if let Ok(lags) = lagged_channels.lock() {
        assert!(
            !lags.iter().any(|(ch, _)| *ch == ObserveChannel::Fact),
            "fact channel must never lag under stream burst: {lags:?}"
        );
    }

    assert!(
        rig.kernel
            .gateway()
            .notify_extension_shutdown(&ext_id.source_id(), "supervisor stopping")
    );
    timeout_op("sdk graceful exit on Shutdown frame", sdk_task).await??;

    // Token remains valid until OS process exit so extension can flush final state.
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

async fn publish_stream_burst_then_facts(
    rig: &SdkTestRig,
    stream_blocked: impl std::future::Future<Output = ()>,
) -> TestResult {
    // Emit one Stream frame first to pin the Stream worker at `release_stream`, then flood 1,000 more.
    rig.kernel
        .observe()
        .publish_stream_with(|| ObserveEvent::Stream {
            actor: Actor::Foreground,
            turn_id: 1,
            frame: StreamFrame::Text {
                text: "blocker".to_owned(),
            },
        });
    timeout_op("stream worker blocked", stream_blocked).await?;
    for i in 0..1_000_u64 {
        rig.kernel
            .observe()
            .publish_stream_with(|| ObserveEvent::Stream {
                actor: Actor::Foreground,
                turn_id: 1,
                frame: StreamFrame::Text {
                    text: format!("d-{i}"),
                },
            });
    }
    for turn_id in 1..=2_u64 {
        rig.kernel
            .observe()
            .publish_fact_with(|| ObserveEvent::TurnFinished {
                actor: Actor::Foreground,
                turn_id,
                aborted: false,
                final_event_id: Some(turn_id),
            });
    }
    Ok(())
}

async fn wait_for_condition<F, Fut>(label: &str, mut check: F) -> TestResult
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<bool, Box<dyn std::error::Error>>>,
{
    for _ in 0..80 {
        if check().await? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    Err(format!("timed out waiting for {label}").into())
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
