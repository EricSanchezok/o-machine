// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end resilience tests: `ResilientDataClient` reconnect + automatic `Sync` catch-up,
//! `ResilientCapabilityClient` automatic re-registration, Ping/Pong dead-peer eviction, and
//! graceful `GatewayServer::shutdown` draining.

use std::time::Duration;

use gateway::{CapabilityClientEvent, DataClientEvent, GatewayServerConfig, ReconnectPolicy};
use proto::SourceId;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::{EventKind, Part, Priority, Source};
use proto::wire::{CapabilityInbound, ServerFrame, StreamFrame};
use serde_json::json;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::TestResult;
use crate::harness::{
    GatewayTestRig, ScriptedStep, TOKEN_CAPABILITY, TOKEN_DATA, call_turn, text_turn, timeout_op,
};

fn fast_reconnect() -> ReconnectPolicy {
    ReconnectPolicy {
        initial_delay: Duration::from_millis(25),
        max_delay: Duration::from_millis(100),
        max_attempts: Some(50),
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
            "parts": [{ "type": "text", "text": "online-reply-1" }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done-1")));

    let client = rig.client_with(TOKEN_DATA, |cfg| {
        cfg.reconnect = fast_reconnect();
    })?;
    let mut resilient = client.connect_data_resilient("cli", 0);

    // 1. Initial connection succeeds.
    let first = timeout_op("initial Connected", resilient.recv()).await?;
    assert_eq!(
        first,
        Some(DataClientEvent::Connected { reconnected: false })
    );

    resilient
        .send(
            "idem-res-1",
            Source::new(SourceId::new("cli:alice")?, "cli"),
            vec![Part::text("hello before drop")],
            Priority::High,
        )
        .await?;

    // Drain until turn 1 finishes and cursor has advanced.
    loop {
        let Some(evt) = timeout_op("turn 1 event", resilient.recv()).await? else {
            return Err("ResilientDataClient closed unexpectedly".into());
        };
        if matches!(
            evt,
            DataClientEvent::Frame(ServerFrame::Stream {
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
            return Err("ResilientDataClient ended instead of retrying".into());
        };
        if matches!(
            evt,
            DataClientEvent::Disconnected {
                will_retry: true,
                ..
            }
        ) {
            break;
        }
    }

    // 3. Produce a persisted channel event while the client is offline!
    inject_offline_outbound_reply(&rig, "missed-while-offline").await?;

    // 4. Restart GatewayServer on the same addr -> client reconnects AND auto-Syncs missed events!
    rig.restart_server().await?;

    let mut saw_reconnected = false;
    let mut saw_missed_event = false;
    while !saw_missed_event {
        let Some(evt) = timeout_op("reconnect & auto-sync", resilient.recv()).await? else {
            return Err("ResilientDataClient closed before recovering missed event".into());
        };
        match evt {
            DataClientEvent::Connected { reconnected: true } => saw_reconnected = true,
            DataClientEvent::Frame(ServerFrame::Sync { events, .. }) => {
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
            "parts": [{ "type": "text", "text": reply_text }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done-2")));

    let (offline_session, _rx) = rig.kernel.gateway().connect_data(
        TOKEN_DATA,
        Source::new(SourceId::new("cli:alice")?, "cli-other"),
    )?;
    rig.kernel
        .gateway()
        .handle_client_frame(
            &offline_session,
            proto::wire::ClientFrame::Send {
                idempotency_key: "idem-offline-2".to_owned(),
                parts: vec![Part::text("trigger offline reply")],
                source: offline_session.source().clone(),
                priority: Priority::High,
            },
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    offline_session.disconnect();
    Ok(())
}

#[tokio::test]
async fn resilient_capability_client_re_registers_after_server_restart() -> TestResult {
    let mut rig = GatewayTestRig::start().await?;
    let source = Source::new(SourceId::new("node:macbook")?, "node");
    let groups = vec![CapabilityGroup {
        name: "edge".to_owned(),
        exposure: CapabilityExposure::Both,
        claim: Some("Edge node tools".to_owned()),
        instructions: None,
        entries: vec![CapabilitySpec {
            name: "ping_edge".to_owned(),
            description: "Ping edge device".to_owned(),
            params_schema: json!({ "type": "object" }),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    }];

    let cap_client = rig.client_with(TOKEN_CAPABILITY, |cfg| {
        cfg.reconnect = fast_reconnect();
    })?;
    let mut node = cap_client.connect_capability_resilient(source, groups);

    let first = timeout_op("initial Registered", node.recv()).await?;
    assert_eq!(
        first,
        Some(CapabilityClientEvent::Registered { reconnected: false })
    );

    // Restart GatewayServer on same port -> node automatically reconnects and re-registers!
    rig.restart_server().await?;

    loop {
        let Some(evt) = timeout_op("re-registered event", node.recv()).await? else {
            return Err("ResilientCapabilityClient stopped instead of re-registering".into());
        };
        if matches!(evt, CapabilityClientEvent::Registered { reconnected: true }) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Dispatch a Foreground turn calling the re-registered `node_macbook_edge__ping_edge` capability.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "c-edge-1",
        "node_macbook_edge__ping_edge",
        json!({}),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("edge-ok")));

    let data_client = rig.client(TOKEN_DATA)?;
    let mut data_conn = data_client.connect_data("cli").await?;
    data_conn
        .send(
            "idem-edge",
            Source::new(SourceId::new("cli:alice")?, "cli"),
            vec![Part::text("ping edge")],
            Priority::High,
        )
        .await?;

    let invoke_call_id = loop {
        let Some(evt) = timeout_op("edge invoke", node.recv()).await? else {
            return Err("node closed before invoke".into());
        };
        if let CapabilityClientEvent::Inbound(CapabilityInbound::Invoke { call_id, name, .. }) = evt
        {
            assert_eq!(name, "ping_edge");
            break call_id;
        }
    };
    node.send_result(&invoke_call_id, vec![Part::text("pong-edge")], false)
        .await?;

    loop {
        let Some(frame) = timeout_op("edge turn end", data_conn.recv()).await? else {
            return Err("data_conn closed early".into());
        };
        if matches!(
            frame?,
            ServerFrame::Stream {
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
    let server_cfg = GatewayServerConfig {
        ping_interval: Duration::from_millis(40),
        pong_timeout: Duration::from_millis(120),
        write_timeout: Duration::from_millis(200),
        ..GatewayServerConfig::default()
    };
    let mut rig = GatewayTestRig::start_with_config(server_cfg).await?;
    let probe = rig.client(TOKEN_DATA)?;

    // Connect a raw WebSocket and intentionally stop polling it so it NEVER sends Pong frames!
    let ws_url = format!("ws://{}/v1/data?kind=zombie", rig.addr);
    let mut req = ws_url.into_client_request()?;
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {TOKEN_DATA}"))?,
    );
    let (_zombie_ws, _) = connect_async(req).await?;

    // Confirm server registered the zombie session.
    let mut saw_active = false;
    for _ in 0..30 {
        if probe.healthz().await?.active_data_sessions >= 1 {
            saw_active = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(saw_active, "expected zombie session to appear in /healthz");

    // Wait for Ping/Pong dead-peer watchdog to evict the silent socket automatically.
    let mut evicted = false;
    for _ in 0..60 {
        if probe.healthz().await?.active_data_sessions == 0 {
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
