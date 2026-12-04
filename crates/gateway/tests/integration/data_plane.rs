// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end Data Plane WebSocket tests: full-duplex send/ack/stream/event, idempotency,
//! gzip binary codec, browser `bearer.<token>` non-echo invariant, cancel, and spoof rejection.

use std::sync::Arc;

use gateway::codec::CodecKind;
use gateway::protocol::{BEARER_SUBPROTOCOL_PREFIX, SUBPROTOCOL_GZIP};
use proto::event::{EventKind, Part, Priority, Source};
use proto::wire::{DataClientFrame, DataServerFrame, StreamFrame};
use proto::{Map, SourceId};
use serde_json::json;
use tokio::sync::Notify;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::TestResult;
use crate::harness::{GatewayTestRig, ScriptedStep, TOKEN_DATA, call_turn, text_turn, timeout_op};

#[tokio::test]
async fn data_plane_send_ack_stream_event_idempotency_and_sync() -> TestResult {
    let rig = GatewayTestRig::start().await?;
    rig.oracle.push(ScriptedStep::streaming(
        vec!["Hi ", "Alice!"],
        call_turn(
            "send-1",
            "send",
            json!({
                "target": "cli:alice",
                "parts": [{ "type": "text", "text": "Hello from O-Machine!" }]
            }),
        ),
    ));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let client = rig.client(TOKEN_DATA)?;
    let mut conn = client.connect_data("cli").await?;
    assert_eq!(conn.codec(), CodecKind::Json);

    conn.send("idem-1", vec![Part::text("ping")], Priority::High)
        .await?;

    let mut ack_event_id = None;
    let mut saw_user_echo_after_ack = false;
    let mut saw_stream_text = String::new();
    let mut saw_reply_event = None;
    let mut saw_end = false;

    while !saw_end {
        let Some(frame_res) = timeout_op("data frame", conn.recv()).await? else {
            return Err("WS closed before StreamFrame::End".into());
        };
        match frame_res? {
            DataServerFrame::Ack {
                idempotency_key,
                event_id,
            } => {
                assert_eq!(idempotency_key, "idem-1");
                ack_event_id = Some(event_id);
            }
            DataServerFrame::Stream {
                frame: StreamFrame::Text { text },
                ..
            } => saw_stream_text.push_str(&text),
            DataServerFrame::Event { event } => match &event.kind {
                EventKind::User { .. } => {
                    assert_eq!(
                        ack_event_id,
                        Some(event.id),
                        "DataServerFrame::Ack must causally arrive strictly before echoed User Event"
                    );
                    saw_user_echo_after_ack = true;
                }
                EventKind::Assistant(turn) => {
                    saw_reply_event = turn
                        .parts
                        .first()
                        .and_then(Part::as_text)
                        .map(str::to_owned);
                }
                EventKind::CapabilityResult { .. } => {}
            },
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => saw_end = true,
            _ => {}
        }
    }

    let first_id = ack_event_id.ok_or("missing Ack frame")?;
    assert!(saw_user_echo_after_ack);
    assert!(saw_stream_text.contains("Hi Alice!"));
    assert_eq!(saw_reply_event.as_deref(), Some("Hello from O-Machine!"));

    // Retrying with the same idempotency_key returns the exact same event_id without duplicating!
    conn.send("idem-1", vec![Part::text("ping")], Priority::High)
        .await?;
    let Some(dup_ack) = timeout_op("duplicate ack", conn.recv()).await? else {
        return Err("WS closed before duplicate Ack".into());
    };
    assert_eq!(
        dup_ack?,
        DataServerFrame::Ack {
            idempotency_key: "idem-1".to_owned(),
            event_id: first_id,
        }
    );

    // Sync from 0 returns exactly 2 channel events (the deduplicated User input + Outbound reply).
    conn.sync(0, 50).await?;
    let Some(sync_frame) = timeout_op("sync reply", conn.recv()).await? else {
        return Err("WS closed before Sync reply".into());
    };
    let DataServerFrame::Sync { events, has_more } = sync_frame? else {
        return Err("expected DataServerFrame::Sync".into());
    };
    assert!(!has_more);
    assert_eq!(events.len(), 2);
    conn.close().await;
    Ok(())
}

#[tokio::test]
async fn data_plane_gzip_codec_and_browser_subprotocol_never_echoes_bearer() -> TestResult {
    let rig = GatewayTestRig::start().await?;

    // 1. Raw WebSocket handshake check: `101` response echoes `o-machine.v1.gzip` and NEVER echoes `bearer.*`!
    let ws_url = format!("ws://{}/v1/data?kind=web", rig.addr);
    let mut req = ws_url.into_client_request()?;
    req.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(&format!(
            "{SUBPROTOCOL_GZIP}, {BEARER_SUBPROTOCOL_PREFIX}{TOKEN_DATA}"
        ))?,
    );
    let (mut raw_ws, resp) = connect_async(req).await?;
    let echoed = resp
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok());
    assert_eq!(echoed, Some(SUBPROTOCOL_GZIP));
    if let Some(val) = echoed {
        assert!(!val.contains("bearer."));
        assert!(!val.contains(TOKEN_DATA));
    }
    let _ = raw_ws.close(None).await;

    // 2. Full OMachineClient round-trip using GzipJson + browser subprotocol auth carrier.
    rig.oracle.push(ScriptedStep::turn(call_turn(
        "s-gz",
        "send",
        json!({
            "target": "cli:alice",
            "parts": [{ "type": "text", "text": "gzip-reply-ok" }]
        }),
    )));
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));

    let client = rig.client_with(TOKEN_DATA, |cfg| {
        cfg.codec = CodecKind::GzipJson;
        cfg.auth_via_subprotocol = true;
    })?;
    let mut conn = client.connect_data("web").await?;
    assert_eq!(conn.codec(), CodecKind::GzipJson);

    let big_text = "compressed-gateway-message ".repeat(1024);
    conn.send("idem-gzip", vec![Part::text(big_text)], Priority::High)
        .await?;

    let mut saw_outbound = false;
    let mut saw_end = false;
    while !saw_end {
        let Some(frame) = timeout_op("gzip frame", conn.recv()).await? else {
            return Err("gzip WS closed unexpectedly".into());
        };
        match frame? {
            DataServerFrame::Event { event } => {
                if let EventKind::Assistant(turn) = event.kind
                    && turn.parts.first().and_then(Part::as_text) == Some("gzip-reply-ok")
                {
                    saw_outbound = true;
                }
            }
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => saw_end = true,
            _ => {}
        }
    }
    assert!(saw_outbound);
    conn.close().await;
    Ok(())
}

#[tokio::test]
async fn data_plane_cancel_aborts_turn_and_enforces_server_authoritative_source_and_meta()
-> TestResult {
    let rig = GatewayTestRig::start().await?;
    let started = Arc::new(Notify::new());
    rig.oracle.push(ScriptedStep::WaitUntilCancelled {
        started: Arc::clone(&started),
    });

    let client = rig.client(TOKEN_DATA)?;
    let mut conn = client.connect_data("cli").await?;

    conn.send(
        "idem-cancel",
        vec![Part::text("run slow task")],
        Priority::High,
    )
    .await?;

    timeout_op("oracle start", started.notified()).await?;
    conn.cancel().await?;

    let mut saw_end = false;
    while !saw_end {
        let Some(frame) = timeout_op("cancel end", conn.recv()).await? else {
            return Err("WS closed before cancel StreamFrame::End".into());
        };
        if matches!(
            frame?,
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            }
        ) {
            saw_end = true;
        }
    }

    // Send per-message metadata containing a custom routing field (`chat_id`) AND a spoofed
    // reserved `label` field: server must keep `TokenPolicy.label` immutable while preserving `chat_id`.
    rig.oracle.push(ScriptedStep::turn(text_turn("done")));
    let mut meta = Map::new();
    meta.insert("chat_id".to_owned(), json!("oc_999"));
    meta.insert("label".to_owned(), json!("Spoofed Label"));
    conn.send_frame(&DataClientFrame::Send {
        idempotency_key: "idem-meta-1".to_owned(),
        parts: vec![Part::text("verify authoritative label")],
        priority: Priority::High,
        meta,
    })
    .await?;

    let mut observed_user_source: Option<Source> = None;
    loop {
        let Some(frame) = timeout_op("meta frame", conn.recv()).await? else {
            return Err("WS closed before meta turn ended".into());
        };
        match frame? {
            DataServerFrame::Event { event } if matches!(event.kind, EventKind::User { .. }) => {
                observed_user_source = event.source;
            }
            DataServerFrame::Stream {
                frame: StreamFrame::End { .. },
                ..
            } => break,
            _ => {}
        }
    }
    let src = observed_user_source.ok_or("expected User Event carrying authoritative source")?;
    assert_eq!(src.id.as_str(), "cli:alice");
    assert_eq!(src.kind, "cli");
    assert_eq!(
        src.meta.get("label").and_then(proto::Value::as_str),
        Some("Alice's MacBook")
    );
    assert_eq!(
        src.meta.get("chat_id").and_then(proto::Value::as_str),
        Some("oc_999")
    );

    // Direct session connect with mismatched SourceId is strictly rejected.
    let mismatch = rig
        .kernel
        .gateway()
        .connect_data(TOKEN_DATA, Source::new(SourceId::new("cli:bob")?, "cli"));
    assert!(mismatch.is_err());
    conn.close().await;
    Ok(())
}
