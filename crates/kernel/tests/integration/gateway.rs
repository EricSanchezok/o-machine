// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane `Gateway` verification: SHA-256 token persistence, `Timeline::Channel` `Sync`
//! isolation & idempotency, `StreamFrame` `RESERVED_RELIABLE_SLOTS` backpressure, and Control Plane RPCs.

use kernel::gateway::{Gateway, TokenPolicy};
use kernel::store::StateStore;
use proto::SourceId;
use proto::event::{Part, Source};
use proto::wire::{ClientFrame, ControlRequest, ServerFrame, StreamFrame};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, TestHarness, call_turn, drain_channel, send_text_frame, text_turn,
};

fn assert_stream_frames_preserved(frames: &[ServerFrame]) {
    assert!(frames.iter().any(|f| matches!(
        f,
        ServerFrame::Stream {
            frame: StreamFrame::CapabilityCall { call_id, name, .. },
            ..
        } if call_id == "qb1" && name == "query_bots"
    )));
    assert!(frames.iter().any(|f| matches!(
        f,
        ServerFrame::Stream {
            frame: StreamFrame::CapabilityResult {
                call_id,
                name,
                parts,
                is_error: false,
            },
            ..
        } if call_id == "qb1" && name == "query_bots" && !parts.is_empty()
    )));
    assert!(
        frames
            .iter()
            .any(|f| matches!(f, ServerFrame::Event { .. }))
    );
    assert!(frames.iter().any(|f| matches!(
        f,
        ServerFrame::Stream {
            frame: StreamFrame::End { .. },
            ..
        }
    )));
}

#[tokio::test]
async fn token_sha256_persistence_sync_isolation_and_stream_slot_reservation_hold() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.session_stream_capacity = 2;
    cfg.max_sync_batch = 2;
    let h = TestHarness::with_config(cfg);

    // 1. Persisted token stores SHA-256 digest only (raw secret never written to StateStore).
    let sid = SourceId::new("web:tab1")?;
    h.kernel
        .gateway()
        .put_token(
            "web-tok",
            "super-secret-raw-token",
            TokenPolicy::data_only(sid.clone()),
        )
        .await?;
    let raw_rows = h.state.scan(Gateway::TOKEN_STATE_PREFIX, 16).await?;
    assert_eq!(raw_rows.len(), 1);
    assert!(!raw_rows[0].1.to_string().contains("super-secret-raw-token"));

    let (session, mut rx) = h
        .kernel
        .gateway()
        .connect_data("super-secret-raw-token", Source::new(sid, "web"))?;

    // 2. Idempotent `ClientFrame::Send` deduplicates retries without creating duplicate events.
    send_text_frame(&h, &session, "idem-1", "hello emily").await?;
    send_text_frame(&h, &session, "idem-1", "hello emily").await?;
    let _ = drain_channel(&mut rx);

    // Foreground runs internal `query_bots` tool + streams 20 chunks + calls `send` to reply.
    // With `session_stream_capacity = 2`, excess transient `StreamFrame::Text` chunks drop cleanly
    // while reliable `Event` (from `send`) and `StreamFrame::End` ALWAYS arrive via reserved slots!
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("qb1", "query_bots", json!({}))),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::Immediate {
            text_chunks: (0..20).map(|i| format!("chunk-{i} ")).collect(),
            turn: call_turn(
                "s1",
                "send",
                json!({
                    "target": "web:tab1",
                    "parts": [{ "type": "text", "text": "Hi from Emily!" }]
                }),
            ),
            input_tokens: 100,
            output_tokens: 40,
        },
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let frames = drain_channel(&mut rx);
    assert_stream_frames_preserved(&frames);
    assert!(h.kernel.metrics().snapshot().dropped_stream_frames_total > 0);

    // 3. `ClientFrame::Sync` returns ONLY `Timeline::Channel("web:tab1")` events (never `query_bots`!).
    h.kernel
        .gateway()
        .handle_client_frame(
            &session,
            ClientFrame::Sync {
                since_id: 0,
                limit: 10,
            },
        )
        .await?;
    let sync_frames = drain_channel(&mut rx);
    let ServerFrame::Sync { events, has_more } = &sync_frames[0] else {
        return Err("expected ServerFrame::Sync".into());
    };
    assert!(!has_more);
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|e| !matches!(&e.kind, proto::event::EventKind::CapabilityResult { .. }))
    );

    assert!(h.kernel.gateway().revoke_token("web-tok").await?);
    assert!(
        h.kernel
            .gateway()
            .authenticate("super-secret-raw-token")
            .is_err()
    );
    Ok(())
}

async fn ctl(
    h: &TestHarness,
    token: &str,
    op: &str,
    payload: proto::Value,
) -> proto::wire::ControlResponse {
    h.kernel
        .gateway()
        .handle_control(
            token,
            ControlRequest {
                op: op.to_owned(),
                payload,
            },
        )
        .await
}

#[tokio::test]
async fn control_plane_rpcs_manage_bots_timelines_state_and_reject_unauthorized() -> TestResult {
    let h = TestHarness::new();
    let admin_sid = SourceId::new("ctl:admin")?;
    let data_sid = SourceId::new("cli:user")?;
    h.kernel
        .gateway()
        .set_bootstrap_token("tok-admin", TokenPolicy::control_only(admin_sid));
    h.kernel
        .gateway()
        .set_bootstrap_token("tok-data", TokenPolicy::data_only(data_sid));

    let denied = ctl(&h, "tok-data", "status", json!({})).await;
    assert!(!denied.ok);
    assert_eq!(denied.payload["code"], "unauthorized");

    let spawned = ctl(
        &h,
        "tok-admin",
        "bot.spawn",
        json!({ "name": "ops-bot", "role": "Infra monitor" }),
    )
    .await;
    assert!(spawned.ok);
    let bot_id = spawned.payload["bot"]["id"]
        .as_str()
        .ok_or("missing bot id")?
        .to_owned();

    let status_resp = ctl(&h, "tok-admin", "status", json!({})).await;
    assert!(status_resp.ok);
    assert_eq!(
        status_resp.payload["bots"].as_array().map(Vec::len),
        Some(1)
    );

    let closed = ctl(&h, "tok-admin", "bot.close", json!({ "bot_id": bot_id })).await;
    assert!(closed.ok);
    assert_eq!(closed.payload["bot"]["status"], "closed");

    let cas = ctl(
        &h,
        "tok-admin",
        "state.cas",
        json!({ "key": "app:flag", "next": { "enabled": true } }),
    )
    .await;
    assert!(cas.ok);
    assert_eq!(cas.payload["applied"], true);

    let fg_list = ctl(
        &h,
        "tok-admin",
        "event.list",
        json!({ "timeline": "foreground", "since_id": 0 }),
    )
    .await;
    assert!(fg_list.ok);

    // Crash recovery re-enqueues pending channel receipts persisted before Foreground stepped.
    h.kernel
        .gateway()
        .submit_trigger(
            proto::event::Priority::High,
            Source::new(SourceId::new("cli:recover")?, "cli"),
            vec![Part::text("survive restart")],
            Some("rec-1".to_owned()),
        )
        .await?;
    let _ = h.kernel.foreground_inbox().drain_ready();
    assert!(h.kernel.foreground_inbox().is_empty());
    let _ = h.kernel.recover().await?;
    assert_eq!(h.kernel.foreground_inbox().len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_plane_usage_list_and_summary_expose_time_series_billing() -> TestResult {
    let h = TestHarness::new();
    let admin_sid = SourceId::new("ctl:billing")?;
    h.kernel
        .gateway()
        .set_bootstrap_token("tok-admin", TokenPolicy::control_only(admin_sid));

    let (session, _rx) = h.connect_channel("cli:u1", "cli", "tok-u1")?;
    send_text_frame(&h, &session, "u-1", "first turn").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ack 1")));
    h.kernel.step().await?;

    h.clock.advance_ms(5_000);
    let mid_ts = h.clock.now_ms();
    send_text_frame(&h, &session, "u-2", "second turn").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ack 2")));
    h.kernel.step().await?;

    let all_list = ctl(
        &h,
        "tok-admin",
        "usage.list",
        json!({ "caller_prefix": "foreground", "limit": 10 }),
    )
    .await;
    assert!(all_list.ok);
    let records = all_list.payload["records"]
        .as_array()
        .ok_or("missing usage records array")?;
    assert_eq!(records.len(), 2);
    let t0 = records[0]["created_at"].as_i64().ok_or("missing t0")?;
    let t1 = records[1]["created_at"].as_i64().ok_or("missing t1")?;
    assert!(t0 < t1);

    let window_list = ctl(
        &h,
        "tok-admin",
        "usage.list",
        json!({ "start_ms": mid_ts, "caller_prefix": "foreground", "limit": 10 }),
    )
    .await;
    assert!(window_list.ok);
    assert_eq!(
        window_list.payload["records"].as_array().map(Vec::len),
        Some(1)
    );

    let summary = ctl(
        &h,
        "tok-admin",
        "usage.summary",
        json!({ "caller_prefix": "foreground" }),
    )
    .await;
    assert!(summary.ok);
    assert_eq!(summary.payload["summary"]["calls"], 2);
    Ok(())
}
