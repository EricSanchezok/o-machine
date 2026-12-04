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
    ExtensionCallContext, ExtensionClient, ExtensionHandler, ExtensionHandlerError, GatewayError,
    InferenceGenerateRequest, TimelineSubmitRequest,
};
use kernel::CancelToken;
use kernel::gateway::TokenPolicy;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority, Source};
use proto::hook::{
    AfterCapabilityOutput, BeforeCapabilityVerdict, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::observe::{ObserveEvent, ObserveFilter, ObserveTopic};
use proto::wire::{
    DataServerFrame, EXTENSION_PROTOCOL_VERSION, ExtensionRegistration, ExtensionServerFrame,
    StreamFrame,
};
use proto::{ExtensionPermissions, Map, SourceId, SyscallAccess, UpcallAccess, Value};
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

    node_conn
        .send_capability_progress(&call_id, Some("running uname...".to_owned()))
        .await?;
    node_conn
        .send_capability_result(&call_id, vec![Part::text("Darwin arm64")], false)
        .await?;

    drain_until_turn_end(
        &mut data_conn,
        Some("Darwin arm64"),
        Some("mac-run-finished"),
    )
    .await?;

    // Dynamic `CapabilitiesSync` hot-swaps tools without reconnecting.
    node_conn
        .sync_capabilities(mac_capability_groups("run_v2"))
        .await?;
    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("synced capability run_v2", || async {
        let caps = admin.list_capabilities().await?;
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
    let ext_source_id = SourceId::new("ext:demo")?;
    let perms = ExtensionPermissions {
        extension_id: "demo".to_owned(),
        upcalls: UpcallAccess::FULL,
        syscalls: SyscallAccess::FULL,
        hook_points: vec![HookPoint::BeforeCapability, HookPoint::AfterCapability],
        control_namespaces: vec!["demo".to_owned()],
    };
    rig.kernel.gateway().set_memory_token(
        "tok-ext-demo",
        TokenPolicy::extension(ext_source_id.clone(), perms),
    )?;

    let ext_omachine = rig.client("tok-ext-demo")?;
    let reg = build_demo_registration(ext_source_id);

    let handler = Arc::new(FullDemoExtension::new());
    let shutdown = CancelToken::new();
    let sdk = ExtensionClient::connect(ext_omachine.clone(), reg);
    let sdk_task = tokio::spawn(sdk.run(Arc::clone(&handler), shutdown.clone()));

    let admin = rig.client(TOKEN_CONTROL)?;
    wait_for_condition("demo extension registered", || async {
        let hooks = admin.list_hooks().await?;
        let caps = admin.list_capabilities().await?;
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
        let caps = admin.list_capabilities().await?;
        let hooks = admin.list_hooks().await?;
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
    // 1) storage (state.* + blobs)
    ext_omachine
        .state_set("ext:demo:k1", json!({ "v": 1 }))
        .await?;
    assert_eq!(
        ext_omachine.state_get("ext:demo:k1").await?,
        Some(json!({ "v": 1 }))
    );
    assert!(
        ext_omachine
            .state_cas("ext:demo:k1", Some(json!({ "v": 1 })), json!({ "v": 2 }))
            .await?
    );
    assert_eq!(ext_omachine.state_scan("ext:demo:", None).await?.len(), 1);
    assert!(ext_omachine.state_get("ext:other:secret").await.is_err());
    ext_omachine.state_delete("ext:demo:k1").await?;
    let blob_receipt = ext_omachine
        .upload_blob(BlobData::new(
            "text/plain",
            Some("note.txt".to_owned()),
            "hi",
        ))
        .await?;
    assert_eq!(
        ext_omachine
            .download_blob(&blob_receipt.id)
            .await?
            .bytes
            .as_ref(),
        b"hi"
    );

    // 2) prompt (slot.*)
    ext_omachine
        .put_slot("ext:demo:summary", "Demo slot content")
        .await?;
    assert_eq!(ext_omachine.list_slots().await?.len(), 1);
    assert!(ext_omachine.put_slot("global:hijack", "bad").await.is_err());
    assert!(ext_omachine.delete_slot("ext:demo:summary").await?);

    // 3) secrets (secret.*)
    ext_omachine.secret_set(None, "api_key", "shh-123").await?;
    assert_eq!(
        ext_omachine.secret_get(None, "api_key").await?,
        Some("shh-123".to_owned())
    );
    assert_eq!(
        ext_omachine.secret_list_keys(None).await?,
        vec!["api_key".to_owned()]
    );
    assert!(
        ext_omachine
            .secret_get(Some("other"), "api_key")
            .await
            .is_err()
    );
    assert!(ext_omachine.secret_delete(None, "api_key").await?);

    // 4) inference (inference.generate)
    rig.oracle
        .push(ScriptedStep::turn(text_turn("utility-summary")));
    let infer = ext_omachine
        .inference_generate(&InferenceGenerateRequest {
            parts: vec![Part::text("summarize")],
            ..InferenceGenerateRequest::default()
        })
        .await?;
    assert_eq!(infer.text, "utility-summary");

    // 5) timeline (timeline.submit)
    let receipt = ext_omachine
        .timeline_submit(&TimelineSubmitRequest {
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
    let src_id = SourceId::new("ext:caponly")?;
    let perms = ExtensionPermissions {
        extension_id: "caponly".to_owned(),
        upcalls: UpcallAccess {
            capability: true,
            hook: false,
            observe: false,
            control: false,
        },
        syscalls: SyscallAccess::NONE,
        hook_points: Vec::new(),
        control_namespaces: Vec::new(),
    };
    rig.kernel
        .gateway()
        .set_memory_token("tok-caponly", TokenPolicy::extension(src_id.clone(), perms))?;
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
