// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Extension Plane tests (`WS /v1/extension`): all four Upcalls (`Capability` +
//! `CapabilitiesSync`, `Hook`, `Observe`, `Control`), all five Syscalls (`storage`, `timeline`,
//! `prompt`, `inference`, `secrets`), `ExtensionClient` SDK, least-privilege Upcall gates,
//! monotonic `epoch` takeover, atomic disconnect teardown, and removal of legacy `/v1/capability`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use gateway::{
    CancelToken, ExtensionCallContext, ExtensionClient, ExtensionClientConfig, ExtensionHandler,
    ExtensionHandlerError, GatewayError, InferenceGenerateRequest, TimelineSubmitRequest,
};
use kernel::gateway::TokenPolicy;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority, Source};
use proto::hook::{
    AfterCapabilityOutput, BeforeCapabilityVerdict, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::observe::{ObserveChannel, ObserveEvent, ObserveFilter, ObserveTopic};
use proto::wire::{
    DataServerFrame, EXTENSION_PROTOCOL_VERSION, ExtensionRegistration, ExtensionServerFrame,
    StreamFrame,
};
use proto::{
    Actor, ExtensionId, ExtensionPermissions, Map, SourceId, SyscallScope, UpcallKind, Value,
};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CONTROL, TOKEN_DATA, TOKEN_EXTENSION, call_turn, text_turn,
    timeout_op,
};

fn mac_capability_groups(tool_name: &str) -> Vec<CapabilityGroup> {
    vec![CapabilityGroup {
        name: "mac_tools".to_owned(),
        exposure: CapabilityExposure::Both,
        claim: Some("Run local commands on MacBook".to_owned()),
        instructions: None,
        entries: vec![CapabilitySpec {
            name: tool_name.to_owned(),
            description: "Execute a local MacBook check".to_owned(),
            params_schema: json!({
                "type": "object",
                "properties": { "cmd": { "type": "string" } }
            }),
            locks: vec!["mac:shell".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    }]
}

#[tokio::test]
async fn extension_plane_capability_invoke_heartbeat_dynamic_sync_and_legacy_404() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("node:macbook")?, "node");

    // Legacy `/v1/capability` route is permanently deleted (single-track `/v1/extension`).
    let http = reqwest::Client::builder().no_proxy().build()?;
    let legacy_status = http
        .get(format!("{}/v1/capability", rig.base_url))
        .header("authorization", format!("Bearer {TOKEN_EXTENSION}"))
        .send()
        .await?
        .status();
    assert_eq!(legacy_status.as_u16(), 404);

    let node_client = rig.client(TOKEN_EXTENSION)?;
    let mut node_conn = node_client
        .connect_extension(
            ExtensionRegistration::new(node_source)
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await?;
    assert_eq!(node_conn.protocol_version(), EXTENSION_PROTOCOL_VERSION);
    assert!(node_conn.epoch() >= 1);
    assert_eq!(
        rig.client(TOKEN_DATA)?
            .healthz()
            .await?
            .active_extension_sessions,
        1
    );

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-remote-1",
        "node_macbook_mac_tools__run_local",
        json!({ "cmd": "uname" }),
    )));
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s-remote-1",
        "send",
        json!({
            "target": "cli:alice",
            "parts": [{ "type": "text", "text": "mac-run-finished" }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let data_client = rig.client(TOKEN_DATA)?;
    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send(
            "idem-ext-1",
            vec![Part::text("check macbook")],
            Priority::High,
        )
        .await?;

    let Some(inbound) = timeout_op("extension capability invoke", node_conn.recv()).await? else {
        return Err("node_conn closed before invoke".into());
    };
    let ExtensionServerFrame::CapabilityInvoke {
        call_id,
        group,
        name,
        args,
    } = inbound?
    else {
        return Err("expected ExtensionServerFrame::CapabilityInvoke".into());
    };
    assert_eq!(group, "mac_tools");
    assert_eq!(name, "run_local");
    assert_eq!(args["cmd"], json!("uname"));

    let node_sender = node_conn.sender();
    node_sender
        .send_capability_progress(&call_id, Some("running uname...".to_owned()))
        .await?;
    node_sender
        .send_capability_result(&call_id, vec![Part::text("Darwin arm64")], false)
        .await?;

    drain_until_turn_end(
        &mut data_conn,
        Some("Darwin arm64"),
        Some("mac-run-finished"),
    )
    .await?;

    // Dynamic `CapabilitiesSync` hot-swaps tools without reconnecting.
    node_sender
        .sync_capabilities(mac_capability_groups("run_v2"))
        .await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("synced capability run_v2", || async {
        let caps = admin.runtime().capabilities().await?;
        Ok(caps
            .capabilities
            .iter()
            .any(|c| c.name == "node_macbook_mac_tools__run_v2")
            && !caps
                .capabilities
                .iter()
                .any(|c| c.name == "node_macbook_mac_tools__run_local"))
    })
    .await?;

    node_conn.close().await;
    data_conn.close().await;
    Ok(())
}

#[tokio::test]
async fn extension_plane_wrong_plane_rejected_and_epoch_takeover_succeeds() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let node_source = Source::new(SourceId::new("node:macbook")?, "node");

    let data_client = rig.client(TOKEN_DATA)?;
    let forbidden = data_client
        .connect_extension(
            ExtensionRegistration::new(node_source.clone())
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await;
    assert!(matches!(forbidden, Err(GatewayError::Forbidden(_))));

    let node_client = rig.client(TOKEN_EXTENSION)?;
    let mut node_conn1 = node_client
        .connect_extension(
            ExtensionRegistration::new(node_source.clone())
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await?;
    let epoch1 = node_conn1.epoch();

    let mut node_conn2 = node_client
        .connect_extension(
            ExtensionRegistration::new(node_source)
                .with_capability_groups(mac_capability_groups("run_local")),
        )
        .await?;
    assert!(node_conn2.epoch() > epoch1);

    // Superseded connection receives immediate policy close from the server.
    let old_evt = timeout_op("superseded close", node_conn1.recv()).await?;
    assert!(matches!(old_evt, None | Some(Err(_))));

    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-remote-2",
        "node_macbook_mac_tools__run_local",
        json!({ "cmd": "uptime" }),
    )));
    rig.oracle
        .push(ScriptedStep::turn(text_turn("takeover-done")));

    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send(
            "idem-ext-2",
            vec![Part::text("check uptime")],
            Priority::High,
        )
        .await?;

    let Some(inbound2) = timeout_op("takeover invoke", node_conn2.recv()).await? else {
        return Err("node_conn2 closed before invoke".into());
    };
    let ExtensionServerFrame::CapabilityInvoke { call_id: cid2, .. } = inbound2? else {
        return Err("expected CapabilityInvoke on node_conn2".into());
    };
    node_conn2
        .sender()
        .send_capability_result(&cid2, vec![Part::text("up 42 days")], false)
        .await?;

    drain_until_turn_end(&mut data_conn, Some("up 42 days"), None).await?;
    node_conn2.close().await;
    data_conn.close().await;
    Ok(())
}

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
        let query = args["query"].as_str().unwrap_or("");
        Ok(vec![Part::text(format!(
            "{group}.{name}:{query}:SECRET_TOKEN_XYZ"
        ))])
    }

    async fn invoke_hook(
        &self,
        _hook_id: &str,
        input: HookInput,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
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
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        match action {
            "echo" => Ok(json!({ "echo": payload })),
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
    let rig = GatewayTestRig::start().await?;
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
    let reg = build_demo_registration(ext_source_id);

    let handler = Arc::new(FullDemoExtension::new());
    let shutdown = CancelToken::new();
    let sdk = ExtensionClient::connect(ext_omachine.clone(), reg);
    let sdk_task = tokio::spawn(sdk.run(Arc::clone(&handler), shutdown.clone()));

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

    // Upcall #4: ControlNamespace + error code mapping.
    let echo = admin.control_ok("demo.echo", json!({ "n": 42 })).await?;
    assert_eq!(echo["echo"]["n"], json!(42));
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

    let data_client = rig.client(TOKEN_DATA)?;
    let mut data_conn = data_client.connect_data("cli").await?;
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
        let health = admin.healthz().await?;
        Ok(health.active_extension_sessions == 0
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

async fn verify_all_five_syscalls(
    rig: &GatewayTestRig,
    ext_omachine: &gateway::OMachineClient,
) -> TestResult {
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
    // Leading/trailing whitespace is rejected outright (H3).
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

#[tokio::test]
async fn extension_plane_enforces_least_privilege_upcall_gates() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let ext_id = ExtensionId::new("caponly")?;
    let src_id = ext_id.source_id();
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Capability);
    rig.kernel
        .gateway()
        .set_memory_token("tok-caponly", TokenPolicy::extension(perms))?;
    let client = rig.client("tok-caponly")?;
    let src = Source::new(src_id, "extension");

    // Undeclared Hook rejected.
    let hook_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone())
                .with_hooks(vec![HookMeta::new("h1", HookPoint::BeforeInfer)]),
        )
        .await;
    assert!(hook_err.is_err());

    // Undeclared Observe rejected.
    let obs_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone()).with_observe(ObserveFilter::all()),
        )
        .await;
    assert!(obs_err.is_err());

    // Undeclared ControlNamespace rejected.
    let ctrl_err = client
        .connect_extension(
            ExtensionRegistration::new(src.clone())
                .with_control_namespaces(vec!["caponly".to_owned()]),
        )
        .await;
    assert!(ctrl_err.is_err());

    // Undeclared protocol version rejected.
    let mut bad_proto = ExtensionRegistration::new(src.clone());
    bad_proto.protocol_version = "om-ext/999".to_owned();
    assert!(client.connect_extension(bad_proto).await.is_err());

    // Authorized Capability-only registration succeeds cleanly.
    let conn = client
        .connect_extension(
            ExtensionRegistration::new(src)
                .with_capability_groups(mac_capability_groups("allowed_tool")),
        )
        .await?;
    conn.close().await;
    Ok(())
}

struct FifoAndPanicHandler {
    turn_ids: Mutex<Vec<u64>>,
}

#[async_trait]
impl ExtensionHandler for FifoAndPanicHandler {
    async fn on_observe(&self, event: ObserveEvent) {
        // Deliberately yield to expose any concurrent out-of-order dispatch.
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
    let rig = GatewayTestRig::start().await?;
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
    let sdk = ExtensionClient::connect_with_config(
        rig.client("tok-c6")?,
        reg,
        ExtensionClientConfig {
            max_concurrency: 8,
            observe_queue_capacity: 512,
        },
    );
    let sdk_task = tokio::spawn(sdk.run(Arc::clone(&handler), shutdown.clone()));

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("c6 extension ready", || async {
        Ok(admin.control_ok("c6demo.ping", json!({})).await.is_ok())
    })
    .await?;

    // 1. Publish 200 TurnFinished events in order -> handler MUST receive [1..=200] strictly FIFO!
    for id in 1_u64..=200 {
        rig.kernel.observe().publish(ObserveEvent::TurnFinished {
            actor: Actor::Foreground,
            turn_id: id,
            aborted: false,
            final_event_id: None,
        });
    }
    wait_for_condition("200 FIFO observe events", || async {
        let len = handler.turn_ids.lock().map_or(0, |g| g.len());
        Ok(len == 200)
    })
    .await?;
    let seen = handler
        .turn_ids
        .lock()
        .map_or_else(|_| Vec::new(), |g| g.clone());
    let expected: Vec<u64> = (1_u64..=200).collect();
    assert_eq!(
        seen, expected,
        "ObserveEvent must arrive in strict FIFO order"
    );

    // 2. Handler panic returns structured error immediately (zero server hang) and keeps session alive!
    let panic_resp = timeout_op(
        "panic control call",
        admin.control("c6demo.boom", json!({})),
    )
    .await??;
    assert!(!panic_resp.ok);
    assert_eq!(panic_resp.payload["code"], "control_failed");

    let alive = admin.control_ok("c6demo.ping", json!({})).await?;
    assert_eq!(alive["pong"], json!(true));

    shutdown.cancel();
    sdk_task.await?;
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
    data_conn: &mut gateway::DataConnection,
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

struct DualChannelHandler {
    observed_facts: Arc<Mutex<Vec<ObserveEvent>>>,
    lagged_channels: Arc<Mutex<Vec<(ObserveChannel, u64)>>>,
}

#[async_trait]
impl ExtensionHandler for DualChannelHandler {
    async fn on_observe(&self, event: ObserveEvent) {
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
    let rig = GatewayTestRig::start().await?;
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
    let handler = Arc::new(DualChannelHandler {
        observed_facts: Arc::clone(&observed_facts),
        lagged_channels: Arc::clone(&lagged_channels),
    });

    let shutdown = CancelToken::new();
    let mut rev_rx = rig.kernel.gateway().subscribe_extension_sessions();
    let sdk_task = tokio::spawn(ext_client.run(handler, shutdown.clone()));

    // Wait event-driven via `subscribe_extension_sessions()` (zero polling).
    timeout_op("extension connect watch", async {
        while rig
            .kernel
            .gateway()
            .extension_session_epoch(&ext_id.source_id())
            .is_none()
        {
            if rev_rx.changed().await.is_err() {
                break;
            }
        }
    })
    .await?;

    // Publish 2 facts and burst 1_000 ephemeral stream deltas.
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
    for i in 0..1_000_u64 {
        rig.kernel
            .observe()
            .publish_stream_with(|| ObserveEvent::Stream {
                turn_id: 1,
                frame: StreamFrame::Text {
                    text: format!("d-{i}"),
                },
            });
    }

    wait_for_condition("2 facts received", || async {
        Ok(observed_facts.lock().is_ok_and(|g| g.len() >= 2))
    })
    .await?;

    // Verify no Fact lag occurred despite Stream burst.
    if let Ok(lags) = lagged_channels.lock() {
        assert!(
            !lags.iter().any(|(ch, _)| *ch == ObserveChannel::Fact),
            "fact channel must never lag under stream burst: {lags:?}"
        );
    }

    // Server sends graceful Shutdown WITHOUT revoking the bearer token -> SDK exits cleanly
    // (no reconnect loop), and the extension can STILL flush a final state.set before exit!
    assert!(
        rig.kernel
            .gateway()
            .notify_extension_shutdown(&ext_id.source_id(), "supervisor stopping")
    );
    timeout_op("sdk graceful exit on Shutdown frame", sdk_task).await??;

    // Token is STILL valid after Shutdown frame (revoked only after OS process exit).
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

#[tokio::test]
async fn http_control_inference_propagates_shutdown_and_token_cancellation() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    let started = Arc::new(tokio::sync::Notify::new());
    rig.oracle.push(ScriptedStep::WaitUntilCancelled {
        started: Arc::clone(&started),
    });

    let ext_id = ExtensionId::new("infer-cancel")?;
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.syscalls.insert(SyscallScope::Inference);
    rig.kernel
        .gateway()
        .set_memory_token("tok-infer-cancel", TokenPolicy::extension(perms))?;

    let client = rig.client("tok-infer-cancel")?;
    let started_fut = started.notified();
    let call_task = tokio::spawn(async move {
        client
            .inference()
            .generate(&InferenceGenerateRequest {
                parts: vec![Part::text("slow prompt")],
                ..InferenceGenerateRequest::default()
            })
            .await
    });
    timeout_op("oracle entered", started_fut).await?;

    // Revoking token immediately cancels the in-flight HTTP `POST /v1/control` inference call!
    assert!(rig.kernel.gateway().revoke_memory_token("tok-infer-cancel"));
    let res = timeout_op("cancelled inference response", call_task).await??;
    let Err(err) = res else {
        return Err("expected cancelled inference error".into());
    };
    let err_msg = err.to_string();
    assert!(
        err_msg.contains("cancelled"),
        "expected 'cancelled' error message, got: {err_msg}"
    );
    Ok(())
}
