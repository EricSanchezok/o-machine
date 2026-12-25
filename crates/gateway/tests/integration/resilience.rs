// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end resilience tests: `ResilientDataConnection` reconnect + automatic `Sync` catch-up,
//! `ResilientExtensionConnection` automatic re-registration, Ping/Pong dead-peer eviction, and
//! graceful `GatewayServer::shutdown` draining.

use std::time::Duration;

use gateway::{DataEvent, ExtensionEvent, ReconnectPolicy, ServerConfig};
use proto::SourceId;
use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{EventKind, Part, Priority, Source, StreamFrame};
use proto::wire::{DataServerFrame, ExtensionRegistration, ExtensionServerFrame};
use serde_json::json;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CONTROL, TOKEN_DATA, TOKEN_EXTENSION, call_turn, text_turn,
    timeout_op,
};

#[cfg(not(feature = "iroh-client"))]
#[tokio::test]
async fn direct_only_client_rejects_iroh_before_opening_http_or_websocket() -> TestResult {
    use gateway::{ClientConfig, GatewayError, OMachineClient};

    let endpoint = format!("iroh://{}", "ab".repeat(32));
    let client = OMachineClient::new(ClientConfig::new(endpoint, TOKEN_DATA))?;
    assert_eq!(client.active_transport(), None);
    assert!(matches!(
        client.healthz().await,
        Err(GatewayError::InvalidArgument(message)) if message.contains("gateway/iroh-client")
    ));
    assert!(matches!(
        client.connect_data("cli").await,
        Err(GatewayError::InvalidArgument(message)) if message.contains("gateway/iroh-client")
    ));
    Ok(())
}

fn fast_reconnect() -> ReconnectPolicy {
    ReconnectPolicy {
        initial_delay: Duration::from_millis(25),
        max_delay: Duration::from_millis(100),
        max_attempts: None,
    }
}

#[tokio::test]
async fn resilient_data_client_reconnects_and_auto_syncs_missed_events() -> TestResult {
    let mut rig = GatewayTestRig::start().await?;
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s1",
        "send",
        json!({
            "target": "cli:alice",
            "text": "online-reply-1"
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done-1")));

    let client = rig.client_with(TOKEN_DATA, |cfg| {
        cfg.reconnect = fast_reconnect();
    })?;
    let mut resilient = client.connect_data_resilient("cli", 0);

    // 1. Initial connection succeeds.
    let first = timeout_op("initial Connected", resilient.recv()).await?;
    assert_eq!(first, Some(DataEvent::Connected { reconnected: false }));
    assert_eq!(
        resilient.transport(),
        Some(gateway::ConnectionTransport::DirectHttp)
    );

    resilient
        .send(
            "idem-res-1",
            vec![Part::text("hello before drop")],
            Priority::High,
        )
        .await?;

    // Drain until turn 1 finishes and cursor has advanced.
    loop {
        let Some(evt) = timeout_op("turn 1 event", resilient.recv()).await? else {
            return Err("ResilientDataConnection closed unexpectedly".into());
        };
        if matches!(
            evt,
            DataEvent::Frame(DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            })
        ) {
            break;
        }
    }
    let cursor_before_drop = resilient.last_seen_event_id();
    assert!(cursor_before_drop > 0);

    // 2. Shut down server cleanly -> client observes Disconnected { will_retry: true }.
    rig.stop_server().await?;
    loop {
        let Some(evt) = timeout_op("disconnect notification", resilient.recv()).await? else {
            return Err("ResilientDataConnection ended instead of retrying".into());
        };
        if matches!(
            evt,
            DataEvent::Disconnected {
                will_retry: true,
                ..
            }
        ) {
            break;
        }
    }

    assert_eq!(resilient.transport(), None);

    // 3. Produce a persisted channel event while the client is offline!
    inject_offline_outbound_reply(&rig, "missed-while-offline").await?;

    // 4. Restart GatewayServer on the same addr -> client reconnects AND auto-Syncs missed events!
    rig.restart_server().await?;

    let mut saw_reconnected = false;
    let mut saw_missed_event = false;
    while !saw_missed_event {
        let Some(evt) = timeout_op("reconnect & auto-sync", resilient.recv()).await? else {
            return Err("ResilientDataConnection closed before recovering missed event".into());
        };
        match evt {
            DataEvent::Connected { reconnected: true } => saw_reconnected = true,
            DataEvent::Frame(DataServerFrame::Sync { events, .. }) => {
                for ev in events {
                    if let EventKind::Assistant(turn) = ev.kind
                        && turn.parts.first().and_then(Part::as_text)
                            == Some("missed-while-offline")
                    {
                        saw_missed_event = true;
                    }
                }
            }
            _ => {}
        }
    }
    assert!(saw_reconnected);
    assert!(resilient.last_seen_event_id() > cursor_before_drop);
    resilient.close();
    Ok(())
}

async fn inject_offline_outbound_reply(rig: &GatewayTestRig, reply_text: &str) -> TestResult {
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s2",
        "send",
        json!({
            "target": "cli:alice",
            "text": reply_text
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done-2")));

    let (offline_session, mut offline_rx) = rig.kernel.gateway().connect_data(
        TOKEN_DATA,
        Source::new(SourceId::new("cli:alice")?, "cli-other"),
    )?;
    rig.kernel
        .gateway()
        .handle_data_frame(
            &offline_session,
            proto::wire::DataClientFrame::Send {
                idempotency_key: "idem-offline-2".to_owned(),
                parts: vec![Part::text("trigger offline reply")],
                priority: Priority::High,
                reply_to: None,
                meta: proto::Map::new(),
            },
        )
        .await?;
    timeout_op("offline turn finished", async {
        while let Some(frame) = offline_rx.recv().await {
            if matches!(
                frame,
                DataServerFrame::Stream {
                    frame: proto::event::StreamFrame::End { .. },
                    ..
                }
            ) {
                break;
            }
        }
    })
    .await?;
    offline_session.disconnect();
    Ok(())
}

async fn wait_for_capability(rig: &GatewayTestRig, name: &str) -> TestResult {
    timeout_op("capability mounted after reconnect", async {
        while !rig
            .kernel
            .capabilities()
            .online_capabilities()
            .iter()
            .any(|c| c.name == name)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn resilient_extension_client_re_registers_after_server_restart() -> TestResult {
    let mut rig = GatewayTestRig::start().await?;
    let source = Source::new(SourceId::new("ext:macbook")?, "extension");
    let groups = vec![CapabilityGroup {
        interface: None,
        name: "edge".to_owned(),
        exposure: AgentExposure::Both,
        claim: Some("Edge node tools".to_owned()),
        instructions: None,
        entries: vec![CapabilitySpec {
            name: "ping_edge".to_owned(),
            description: "Ping edge device".to_owned(),
            params_schema: json!({ "type": "object" }),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        }],
        requires: Vec::new(),
    }];

    let ext_client = rig.client_with(TOKEN_EXTENSION, |cfg| {
        cfg.reconnect = fast_reconnect();
    })?;
    let mut node = ext_client.connect_extension_resilient(
        ExtensionRegistration::new(source).with_capability_groups(groups),
    );

    let first = timeout_op("initial Registered", node.recv()).await?;
    assert!(matches!(
        first,
        Some(ExtensionEvent::Registered {
            reconnected: false,
            ..
        })
    ));

    // Restart GatewayServer on same port -> queue a stale epoch-1 result while offline and verify
    // H7 drains stale outbound frames before serving epoch 2!
    rig.stop_server().await?;
    node.sender()
        .send_capability_result("stale-epoch-1-call", vec![Part::text("STALE")], false)
        .await?;
    rig.restart_server().await?;

    loop {
        let Some(evt) = timeout_op("re-registered event", node.recv()).await? else {
            return Err("ResilientExtensionConnection stopped instead of re-registering".into());
        };
        if matches!(
            evt,
            ExtensionEvent::Registered {
                reconnected: true,
                ..
            }
        ) {
            break;
        }
    }
    // Confirm re-registered capability is live in the registry before triggering Foreground.
    wait_for_capability(&rig, "ext_macbook_edge__ping_edge").await?;

    // Dispatch a Foreground turn calling the re-registered `ext_macbook_edge__ping_edge` capability.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-edge-1",
        "ext_macbook_edge__ping_edge",
        json!({}),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("edge-ok")));

    let data_client = rig.client(TOKEN_DATA)?;
    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send("idem-edge", vec![Part::text("ping edge")], Priority::High)
        .await?;

    let invoke_call_id = loop {
        let Some(evt) = timeout_op("edge invoke", node.recv()).await? else {
            return Err("node closed before invoke".into());
        };
        if let ExtensionEvent::Frame(frame) = evt
            && let ExtensionServerFrame::CapabilityInvoke { call_id, name, .. } = *frame
        {
            assert_eq!(name, "ping_edge");
            break call_id;
        }
    };
    node.sender()
        .send_capability_result(&invoke_call_id, vec![Part::text("pong-edge")], false)
        .await?;

    loop {
        let Some(frame) = timeout_op("edge turn end", data_conn.recv()).await? else {
            return Err("data_conn closed early".into());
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

    node.close();
    data_conn.close().await;
    Ok(())
}

#[tokio::test]
async fn server_evicts_unresponsive_peer_on_pong_timeout_and_drains_on_shutdown() -> TestResult {
    let server_cfg = ServerConfig {
        ping_interval: Duration::from_millis(100),
        pong_timeout: Duration::from_millis(400),
        write_timeout: Duration::from_millis(500),
        ..ServerConfig::default()
    };
    let mut rig = GatewayTestRig::start_with_config(server_cfg).await?;
    let probe = rig.client(TOKEN_DATA)?;
    let status_probe = rig.client(TOKEN_CONTROL)?;

    // Connect a raw WebSocket and intentionally stop polling it so it NEVER sends Pong frames!
    let ws_url = format!("ws://{}/v1/data?kind=zombie", rig.addr);
    let mut req = ws_url.into_client_request()?;
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {TOKEN_DATA}"))?,
    );
    let (_zombie_ws, _) = connect_async(req).await?;

    // Confirm server registered the zombie session.
    let active_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut saw_active = false;
    while tokio::time::Instant::now() < active_deadline {
        if status_probe.status().await?.metrics.active_data_sessions >= 1 {
            saw_active = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(saw_active, "expected zombie session to appear in status");

    // Wait for Ping/Pong dead-peer watchdog to evict the silent socket automatically.
    let evict_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut evicted = false;
    while tokio::time::Instant::now() < evict_deadline {
        if status_probe.status().await?.metrics.active_data_sessions == 0 {
            evicted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        evicted,
        "expected server watchdog to evict unresponsive peer"
    );

    // Now open a healthy DataConnection and verify `GatewayServer::shutdown` drains cleanly.
    let mut live_conn = probe.connect_data("cli").await?;
    rig.stop_server().await?;
    let closed_evt = timeout_op("shutdown close", live_conn.recv()).await?;
    assert!(
        matches!(closed_evt, None | Some(Err(_))),
        "expected active WS session to terminate on server shutdown (got {closed_evt:?})"
    );
    Ok(())
}

#[tokio::test]
async fn token_revocation_disconnects_active_sessions_with_policy_close_and_halts_reconnect()
-> TestResult {
    let rig = GatewayTestRig::start().await?;
    let admin = rig.client(crate::harness::TOKEN_FULL)?;

    // Mint a dedicated persisted peer token so we can revoke it while both Data and Capability
    // resilient sessions are live.
    let ticket = admin
        .pairing()
        .create(&gateway::CreatePairingRequest::full_peer())
        .await?;
    let paired = gateway::OMachineClient::pair_from_uri(
        &ticket.uri,
        gateway::PairOptions {
            device_label: Some("Revoke-Target".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: None,
            ..gateway::PairOptions::default()
        },
    )
    .await?;

    let peer_client = rig.client_with(&paired.token, |cfg| {
        cfg.reconnect = fast_reconnect();
    })?;
    let mut data_conn = peer_client.connect_data_resilient("cli", 0);
    let mut ext_conn = peer_client.connect_extension_resilient(
        ExtensionRegistration::new(Source::new(paired.source_id.clone(), "node"))
            .with_capability_groups(vec![CapabilityGroup {
                interface: None,
                name: "rev".to_owned(),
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
            }]),
    );

    assert_eq!(
        timeout_op("data connected", data_conn.recv()).await?,
        Some(DataEvent::Connected { reconnected: false })
    );
    assert!(matches!(
        timeout_op("ext connected", ext_conn.recv()).await?,
        Some(ExtensionEvent::Registered {
            reconnected: false,
            ..
        })
    ));

    // Revoke the active token via Control Plane.
    assert!(admin.tokens().revoke(&paired.token_id).await?);

    // Both resilient loops MUST immediately see non-retryable disconnect (`will_retry: false`) and stop.
    let mut data_halted = false;
    while let Some(evt) = timeout_op("data revoke event", data_conn.recv()).await? {
        if matches!(
            evt,
            DataEvent::Disconnected {
                will_retry: false,
                ..
            }
        ) {
            data_halted = true;
        }
        if matches!(evt, DataEvent::Closed) {
            break;
        }
    }
    assert!(
        data_halted,
        "data resilient client must halt without retrying after token revocation"
    );

    let mut ext_halted = false;
    while let Some(evt) = timeout_op("ext revoke event", ext_conn.recv()).await? {
        if matches!(
            evt,
            ExtensionEvent::Disconnected {
                will_retry: false,
                ..
            }
        ) {
            ext_halted = true;
        }
        if matches!(evt, ExtensionEvent::Closed) {
            break;
        }
    }
    assert!(
        ext_halted,
        "extension resilient client must halt without retrying after token revocation"
    );
    Ok(())
}
