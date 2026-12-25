// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane `Gateway` verification: SHA-256 token persistence, `Timeline::Channel` `Sync`
//! isolation & idempotency, `StreamFrame` `RESERVED_RELIABLE_SLOTS` backpressure, and Control Plane RPCs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use kernel::gateway::{Gateway, TokenPolicy};
use kernel::oracle::Oracle;
use kernel::runtime::{Envelope, PriorityInbox};
use kernel::signal::SignalRecv;
use kernel::store::{
    AppendOutcome, BlobStore, BotStore, EventStore, NewEvent, StateStore, Timeline,
};
use kernel::telemetry::Telemetry;
use kernel::{Clock, Kernel, KernelDeps, KernelError, ManualClock, StoreErrorKind};
use proto::event::{Event, EventKind, EventStream, Part, Priority, Source, StreamFrame};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::{ControlRequest, DataClientFrame, DataServerFrame};
use proto::{Actor, BotId, ExtensionId, ExtensionPermissions, SourceId, SyscallScope};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedOracle, ScriptedStep, TestBlobStore, TestBotStore, TestEventStore, TestHarness,
    TestStateStore, TestTelemetry, call_turn, drain_channel, send_text_frame, text_turn,
};

fn assert_stream_frames_preserved(frames: &[DataServerFrame]) {
    assert!(frames.iter().any(|f| matches!(
        f,
        DataServerFrame::Stream {
            frame: StreamFrame::CapabilityCall { call_id, name, .. },
            ..
        } if call_id == "qb1" && name == "query_bots"
    )));
    assert!(frames.iter().any(|f| matches!(
        f,
        DataServerFrame::Stream {
            frame: StreamFrame::CapabilityResult {
                call_id,
                name,
                parts,
                is_error: false,
                staged: false,
            },
            ..
        } if call_id == "qb1" && name == "query_bots" && !parts.is_empty()
    )));
    assert!(
        frames
            .iter()
            .any(|f| matches!(f, DataServerFrame::Event { .. }))
    );
    assert!(frames.iter().any(|f| matches!(
        f,
        DataServerFrame::Stream {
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

    // 2. Idempotent `DataClientFrame::Send` deduplicates retries without creating duplicate events.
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
                    "text": "Hi from Emily!"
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

    // 3. `DataClientFrame::Sync` returns ONLY `Timeline::Channel("web:tab1")` events (never `query_bots`!).
    h.kernel
        .gateway()
        .handle_data_frame(
            &session,
            DataClientFrame::Sync {
                since_id: 0,
                limit: 10,
            },
        )
        .await?;
    let sync_frames = drain_channel(&mut rx);
    let DataServerFrame::Sync { events, has_more } = &sync_frames[0] else {
        return Err("expected DataServerFrame::Sync".into());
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

#[tokio::test]
async fn control_plane_rpcs_manage_bots_timelines_state_and_reject_unauthorized() -> TestResult {
    let h = TestHarness::new();
    let admin_sid = SourceId::new("ctl:admin")?;
    let data_sid = SourceId::new("cli:user")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-admin", TokenPolicy::control_only(admin_sid))?;
    h.kernel
        .gateway()
        .set_memory_token("tok-data", TokenPolicy::data_only(data_sid))?;

    let denied = h.control("tok-data", "status", json!({})).await;
    assert!(!denied.ok);
    assert_eq!(denied.payload["code"], "unauthorized");

    let spawned = h
        .control(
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

    let status_resp = h.control("tok-admin", "status", json!({})).await;
    assert!(status_resp.ok);
    assert_eq!(
        status_resp.payload["bots"].as_array().map(Vec::len),
        Some(1)
    );

    let bad_talk_missing_parts = h
        .control("tok-admin", "bot.talk", json!({ "bot_id": bot_id }))
        .await;
    assert!(!bad_talk_missing_parts.ok);
    assert_eq!(bad_talk_missing_parts.payload["code"], "invalid_argument");

    let bad_talk_blank = h
        .control(
            "tok-admin",
            "bot.talk",
            json!({ "bot_id": bot_id, "parts": [{ "type": "text", "text": "   " }] }),
        )
        .await;
    assert!(!bad_talk_blank.ok);
    assert_eq!(bad_talk_blank.payload["code"], "invalid_argument");

    let closed = h
        .control("tok-admin", "bot.close", json!({ "bot_id": bot_id }))
        .await;
    assert!(closed.ok);
    assert_eq!(closed.payload["bot"]["status"], "closed");

    let cas = h
        .control(
            "tok-admin",
            "state.cas",
            json!({ "key": "app:flag", "next": { "enabled": true } }),
        )
        .await;
    assert!(cas.ok);
    assert_eq!(cas.payload["applied"], true);

    let fg_list = h
        .control(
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
            None,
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
        .set_memory_token("tok-admin", TokenPolicy::control_only(admin_sid))?;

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

    let all_list = h
        .control(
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

    let window_list = h
        .control(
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

    let summary = h
        .control(
            "tok-admin",
            "usage.summary",
            json!({ "caller_prefix": "foreground" }),
        )
        .await;
    assert!(summary.ok);
    assert_eq!(summary.payload["summary"]["calls"], 2);
    Ok(())
}

struct SaturateOnceEventStore {
    inner: Arc<TestEventStore>,
    inbox: OnceLock<Arc<PriorityInbox>>,
    armed: AtomicBool,
}

#[async_trait]
impl EventStore for SaturateOnceEventStore {
    async fn append(&self, event: NewEvent) -> kernel::Result<AppendOutcome> {
        let is_channel = matches!(event.stream, EventStream::Channel(_));
        let outcome = self.inner.append(event).await?;
        if is_channel
            && matches!(outcome, AppendOutcome::Created(_))
            && self.armed.swap(false, Ordering::AcqRel)
            && let Some(inbox) = self.inbox.get()
        {
            for label in ["concurrent filler 1", "concurrent filler 2"] {
                let _ = inbox.deliver(Envelope {
                    source: None,
                    parts: vec![Part::text(label)],
                    priority: Priority::High,
                    channel_event_id: None,
                    idempotency_key: None,
                    hop: 0,
                });
            }
        }
        Ok(outcome)
    }

    async fn contains_idempotency_key(
        &self,
        timeline: Timeline<'_>,
        idempotency_key: &str,
    ) -> kernel::Result<bool> {
        self.inner
            .contains_idempotency_key(timeline, idempotency_key)
            .await
    }

    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.list_since(timeline, since_id, limit).await
    }

    async fn list_before(
        &self,
        timeline: Timeline<'_>,
        before_id: Option<u64>,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.list_before(timeline, before_id, limit).await
    }

    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.range(timeline, start_id, end_id, limit).await
    }

    async fn search(
        &self,
        timeline: Timeline<'_>,
        filter: &kernel::store::EventSearchFilter,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.search(timeline, filter).await
    }

    async fn list_channels(
        &self,
        limit: usize,
    ) -> kernel::Result<Vec<kernel::store::PersistedChannelSummary>> {
        self.inner.list_channels(limit).await
    }

    async fn foreground_head(&self) -> kernel::Result<kernel::store::ForegroundHead> {
        self.inner.foreground_head().await
    }

    async fn list_foreground_commits_since(
        &self,
        since_version: u64,
    ) -> kernel::Result<Vec<kernel::store::ForegroundCommit>> {
        self.inner
            .list_foreground_commits_since(since_version)
            .await
    }

    async fn commit_foreground(
        &self,
        expected_version: u64,
        turn_id: Option<u64>,
        events: Vec<NewEvent>,
        footprint: kernel::store::ForegroundCommitFootprint,
    ) -> kernel::Result<kernel::store::ForegroundCommitOutcome> {
        self.inner
            .commit_foreground(expected_version, turn_id, events, footprint)
            .await
    }
}

#[tokio::test]
async fn submit_trigger_saturation_withholds_ui_event_and_idempotent_retry_delivers_once()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.foreground_inbox_capacity = 2;
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
    let inner_events = Arc::new(TestEventStore::new(
        Arc::clone(&blobs),
        Arc::clone(&clock) as Arc<dyn Clock>,
    ));
    let events = Arc::new(SaturateOnceEventStore {
        inner: inner_events,
        inbox: OnceLock::new(),
        armed: AtomicBool::new(true),
    });
    let kernel = Arc::new(Kernel::with_clock(
        cfg,
        Arc::clone(&clock) as Arc<dyn Clock>,
        KernelDeps {
            events: Arc::clone(&events) as Arc<dyn EventStore>,
            bots: Arc::new(TestBotStore::default()) as Arc<dyn BotStore>,
            state: Arc::new(TestStateStore::default()) as Arc<dyn StateStore>,
            blobs: Arc::clone(&blobs) as Arc<dyn BlobStore>,
            secrets: None,
            oracle: Arc::new(ScriptedOracle::default()) as Arc<dyn Oracle>,
            telemetry: Arc::new(TestTelemetry::default()) as Arc<dyn Telemetry>,
        },
    ));
    let _ = events.inbox.set(Arc::clone(kernel.foreground_inbox()));

    let sid = SourceId::new("cli:sat")?;
    let src = Source::new(sid.clone(), "cli");
    kernel
        .gateway()
        .set_memory_token("tok-sat", TokenPolicy::data_only(sid))?;
    let (_session, mut rx) = kernel.gateway().connect_data("tok-sat", src.clone())?;

    // 1. Concurrent burst fills inbox between `append` and `deliver`: fails `InboxSaturated` with zero UI leak.
    let err = kernel
        .gateway()
        .submit_trigger(
            Priority::High,
            src.clone(),
            vec![Part::text("retryable hello")],
            None,
            Some("idem-sat-1".to_owned()),
        )
        .await
        .err()
        .ok_or("expected InboxSaturated")?;
    assert!(matches!(err, KernelError::InboxSaturated { max_depth: 2 }));
    let drained = drain_channel(&mut rx);
    assert!(
        drained.is_empty(),
        "expected no frames on InboxSaturated: {drained:?}"
    );

    // 2. Drain the fillers and retry with the same idempotency key: delivers once & emits 1 UI Event.
    assert_eq!(kernel.foreground_inbox().drain_ready().len(), 2);
    let retried = kernel
        .gateway()
        .submit_trigger(
            Priority::High,
            src.clone(),
            vec![Part::text("retryable hello")],
            None,
            Some("idem-sat-1".to_owned()),
        )
        .await?;
    assert!(retried.is_duplicate());
    assert_eq!(kernel.foreground_inbox().len(), 1);
    assert_eq!(
        drain_channel(&mut rx)
            .into_iter()
            .filter(|f| matches!(f, DataServerFrame::Event { .. }))
            .count(),
        1
    );

    // 3. A second duplicate retry does NOT enqueue or emit a duplicate frame.
    let duplicate = kernel
        .gateway()
        .submit_trigger(
            Priority::High,
            src,
            vec![Part::text("retryable hello")],
            None,
            Some("idem-sat-1".to_owned()),
        )
        .await?;
    assert!(duplicate.is_duplicate());
    assert_eq!(kernel.foreground_inbox().len(), 1);
    let dup_drained = drain_channel(&mut rx);
    assert!(
        dup_drained.is_empty(),
        "expected no frames on duplicate retry: {dup_drained:?}"
    );
    Ok(())
}

#[tokio::test]
async fn event_list_rejects_empty_and_invalid_timeline_ids() -> TestResult {
    let h = TestHarness::new();
    let admin_sid = SourceId::new("ctl:validate")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-admin", TokenPolicy::control_only(admin_sid))?;

    for (bad_timeline, expected_code) in [
        ("bot:", "invalid_id"),
        ("bot:   ", "invalid_id"),
        ("channel:", "invalid_id"),
        ("channel:   ", "invalid_id"),
        ("other", "invalid_argument"),
    ] {
        let resp = h
            .control(
                "tok-admin",
                "event.list",
                json!({ "timeline": bad_timeline }),
            )
            .await;
        assert!(!resp.ok, "expected failure for timeline '{bad_timeline}'");
        assert_eq!(resp.payload["code"], expected_code);
    }

    let valid = h
        .control(
            "tok-admin",
            "event.list",
            json!({ "timeline": "bot:bot_valid_1" }),
        )
        .await;
    assert!(valid.ok);
    Ok(())
}

#[tokio::test]
async fn auth_memory_and_persisted_token_invariants() -> TestResult {
    let h = TestHarness::new();
    let sid = SourceId::new("ctl:auth-check")?;
    let policy = TokenPolicy::control_only(sid.clone());

    let empty_err = h
        .kernel
        .gateway()
        .set_memory_token("", policy.clone())
        .err()
        .ok_or("expected empty in-memory token error")?;
    assert_eq!(empty_err.code(), "invalid_argument");

    h.kernel
        .gateway()
        .put_token("tok-1", "secret-shared", policy.clone())
        .await?;

    // Revoking in-memory token with a persisted secret must never evict the persisted record.
    assert!(!h.kernel.gateway().revoke_memory_token("secret-shared"));
    assert_eq!(h.kernel.gateway().authenticate("secret-shared")?, policy);

    // In-memory token cannot shadow an existing persisted secret.
    let shadow_err = h
        .kernel
        .gateway()
        .set_memory_token("secret-shared", policy.clone())
        .err()
        .ok_or("expected in-memory shadow rejection")?;
    assert_eq!(shadow_err.code(), "invalid_argument");

    // Distinct persisted IDs cannot claim the same secret digest.
    let dup_err = h
        .kernel
        .gateway()
        .put_token("tok-2", "secret-shared", policy.clone())
        .await
        .err()
        .ok_or("expected duplicate persisted digest rejection")?;
    assert_eq!(dup_err.code(), "invalid_argument");

    // Updating the same persisted ID with the same secret succeeds cleanly.
    let full = TokenPolicy::full(sid);
    h.kernel
        .gateway()
        .put_token("tok-1", "secret-shared", full.clone())
        .await?;
    assert_eq!(h.kernel.gateway().authenticate("secret-shared")?, full);
    Ok(())
}

struct FailForegroundAppendStore {
    inner: Arc<TestEventStore>,
}

#[async_trait]
impl EventStore for FailForegroundAppendStore {
    async fn append(&self, event: NewEvent) -> kernel::Result<AppendOutcome> {
        if matches!(event.stream, EventStream::Foreground) {
            return Err(KernelError::store(
                StoreErrorKind::Unavailable,
                "foreground tape offline",
            ));
        }
        self.inner.append(event).await
    }

    async fn contains_idempotency_key(
        &self,
        timeline: Timeline<'_>,
        idempotency_key: &str,
    ) -> kernel::Result<bool> {
        self.inner
            .contains_idempotency_key(timeline, idempotency_key)
            .await
    }

    async fn list_since(
        &self,
        timeline: Timeline<'_>,
        since_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.list_since(timeline, since_id, limit).await
    }

    async fn list_before(
        &self,
        timeline: Timeline<'_>,
        before_id: Option<u64>,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.list_before(timeline, before_id, limit).await
    }

    async fn range(
        &self,
        timeline: Timeline<'_>,
        start_id: u64,
        end_id: u64,
        limit: usize,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.range(timeline, start_id, end_id, limit).await
    }

    async fn search(
        &self,
        timeline: Timeline<'_>,
        filter: &kernel::store::EventSearchFilter,
    ) -> kernel::Result<Vec<Event>> {
        self.inner.search(timeline, filter).await
    }

    async fn list_channels(
        &self,
        limit: usize,
    ) -> kernel::Result<Vec<kernel::store::PersistedChannelSummary>> {
        self.inner.list_channels(limit).await
    }

    async fn foreground_head(&self) -> kernel::Result<kernel::store::ForegroundHead> {
        Err(KernelError::store(
            StoreErrorKind::Unavailable,
            "foreground tape offline",
        ))
    }

    async fn list_foreground_commits_since(
        &self,
        since_version: u64,
    ) -> kernel::Result<Vec<kernel::store::ForegroundCommit>> {
        self.inner
            .list_foreground_commits_since(since_version)
            .await
    }

    async fn commit_foreground(
        &self,
        _expected_version: u64,
        _turn_id: Option<u64>,
        _events: Vec<NewEvent>,
        _footprint: kernel::store::ForegroundCommitFootprint,
    ) -> kernel::Result<kernel::store::ForegroundCommitOutcome> {
        Err(KernelError::store(
            StoreErrorKind::Unavailable,
            "foreground tape offline",
        ))
    }
}

#[tokio::test]
async fn foreground_pre_turn_storage_failure_broadcasts_error_and_end_frames() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
    let inner = Arc::new(TestEventStore::new(
        Arc::clone(&blobs),
        Arc::clone(&clock) as Arc<dyn Clock>,
    ));
    let events = Arc::new(FailForegroundAppendStore { inner });
    let kernel = Arc::new(Kernel::with_clock(
        TestHarness::default_config(),
        Arc::clone(&clock) as Arc<dyn Clock>,
        KernelDeps {
            events: Arc::clone(&events) as Arc<dyn EventStore>,
            bots: Arc::new(TestBotStore::default()) as Arc<dyn BotStore>,
            state: Arc::new(TestStateStore::default()) as Arc<dyn StateStore>,
            blobs: Arc::clone(&blobs) as Arc<dyn BlobStore>,
            secrets: None,
            oracle: Arc::new(ScriptedOracle::default()) as Arc<dyn Oracle>,
            telemetry: Arc::new(TestTelemetry::default()) as Arc<dyn Telemetry>,
        },
    ));

    let sid = SourceId::new("cli:err-frame")?;
    let src = Source::new(sid.clone(), "cli");
    kernel
        .gateway()
        .set_memory_token("tok-err", TokenPolicy::data_only(sid))?;
    let (_session, mut rx) = kernel.gateway().connect_data("tok-err", src.clone())?;
    kernel
        .gateway()
        .submit_trigger(
            Priority::High,
            src,
            vec![Part::text("trigger storage err")],
            None,
            Some("err-1".to_owned()),
        )
        .await?;
    let _ = drain_channel(&mut rx);

    let err = kernel
        .step()
        .await
        .err()
        .ok_or("expected store failure from step")?;
    assert_eq!(err.code(), "store_unavailable");

    let frames = drain_channel(&mut rx);
    assert!(frames.iter().any(|f| matches!(
        f,
        DataServerFrame::Stream {
            frame: StreamFrame::Error { code, retryable: true, .. },
            ..
        } if code == "store_unavailable"
    )));
    assert!(frames.iter().any(|f| matches!(
        f,
        DataServerFrame::Stream {
            frame: StreamFrame::End { event_id: None },
            ..
        }
    )));
    Ok(())
}

#[tokio::test]
async fn state_store_scan_all_recovers_over_1024_keys_and_pairing_purges_and_blocks_hijack()
-> TestResult {
    use std::time::Duration;

    use kernel::gateway::PairingPolicy;
    use proto::pairing::PairingRedeemRequest;

    let h = TestHarness::new();
    h.kernel
        .gateway()
        .init_ephemeral_identity(
            Some("Scan Test".to_owned()),
            None,
            vec!["http://127.0.0.1:8080".to_owned()],
        )
        .await?;

    // 1. StateStore::scan_all paginates seamlessly past 1,024 rows.
    for idx in 0..1_100_u32 {
        h.state
            .set(&format!("test:bulk:{idx:04}"), json!(idx))
            .await?;
    }
    let all = (h.state.as_ref() as &dyn StateStore)
        .scan_all("test:bulk:")
        .await?;
    assert_eq!(all.len(), 1_100);
    assert_eq!(all[0].0, "test:bulk:0000");
    assert_eq!(all[1_099].0, "test:bulk:1099");

    // 2. Expired pairing tickets are purged from persistent StateStore during sweep.
    let (expired_summary, _ticket) = h
        .kernel
        .gateway()
        .create_pairing_ticket(
            PairingPolicy::full_peer(),
            Some(Duration::from_secs(10)),
            None,
            None,
        )
        .await?;
    let key = format!("kernel:auth:pair:{}", expired_summary.ticket_id);
    assert!(h.state.get(&key).await?.is_some());
    h.clock.advance_ms(30_000);
    let purged = h.kernel.gateway().purge_expired_pairings().await?;
    assert_eq!(purged, 1);
    assert!(
        h.state.get(&key).await?.is_none(),
        "expired pairing ticket should be purged from StateStore"
    );

    // 3. Open peer ticket redemption rejects colliding with an already-issued token's SourceId.
    let victim_sid = SourceId::new("cli:victim")?;
    h.kernel
        .gateway()
        .put_token(
            "tok_victim",
            "secret_victim_token",
            TokenPolicy::full(victim_sid.clone()),
        )
        .await?;
    let (_open_summary, open_ticket) = h
        .kernel
        .gateway()
        .create_pairing_ticket(
            PairingPolicy::full_peer(),
            Some(Duration::from_secs(300)),
            None,
            None,
        )
        .await?;
    let hijack_err = h
        .kernel
        .gateway()
        .redeem_pairing_ticket(&PairingRedeemRequest {
            code: open_ticket.code,
            client_nonce: "nonce_hijack_test_1234567890".to_owned(),
            device_label: Some("Attacker".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: Some(victim_sid),
        })
        .await
        .err()
        .ok_or("expected open-ticket SourceId collision to be rejected")?;
    assert_eq!(hijack_err.code(), "invalid_argument");
    Ok(())
}

#[tokio::test]
async fn runtime_config_patch_persists_non_slot_fields_and_rejects_invalid_budget() -> TestResult {
    use kernel::capability::RunBudget;
    use kernel::runtime::RuntimeConfigPatch;
    use proto::identity::FieldPatch;

    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let shared_state = Arc::new(TestStateStore::default());
    let shared_blobs = Arc::new(TestBlobStore::new(Arc::clone(&clock) as Arc<dyn Clock>));
    let shared_events = Arc::new(TestEventStore::new(
        Arc::clone(&shared_blobs),
        Arc::clone(&clock) as Arc<dyn Clock>,
    ));
    let shared_bots = Arc::new(TestBotStore::default());

    let make_kernel = || {
        Kernel::with_clock(
            TestHarness::default_config(),
            Arc::clone(&clock) as Arc<dyn Clock>,
            KernelDeps {
                events: Arc::clone(&shared_events) as Arc<dyn EventStore>,
                bots: Arc::clone(&shared_bots) as Arc<dyn BotStore>,
                state: Arc::clone(&shared_state) as Arc<dyn StateStore>,
                blobs: Arc::clone(&shared_blobs) as Arc<dyn BlobStore>,
                secrets: None,
                oracle: Arc::new(ScriptedOracle::default()) as Arc<dyn Oracle>,
                telemetry: Arc::new(TestTelemetry::default()) as Arc<dyn Telemetry>,
            },
        )
    };

    let k1 = make_kernel();
    k1.update_runtime_config(&RuntimeConfigPatch {
        default_model: Some("custom/main-v2".to_owned()),
        bot_model: FieldPatch::Set("custom/bot-v2".to_owned()),
        stuck_warn_threshold: Some(6),
        bot_roster_size: Some(96),
        ..RuntimeConfigPatch::default()
    })
    .await?;

    // Reject negative and NaN cost budgets.
    let neg_err = k1
        .update_runtime_config(&RuntimeConfigPatch {
            bot_default_budget: Some(RunBudget {
                max_cost_usd: Some(-1.0),
                ..RunBudget::default()
            }),
            ..RuntimeConfigPatch::default()
        })
        .await
        .err()
        .ok_or("expected negative max_cost_usd to be rejected")?;
    assert_eq!(neg_err.code(), "invalid_argument");

    let nan_err = k1
        .update_runtime_config(&RuntimeConfigPatch {
            bot_default_budget: Some(RunBudget {
                max_cost_usd: Some(f64::NAN),
                ..RunBudget::default()
            }),
            ..RuntimeConfigPatch::default()
        })
        .await
        .err()
        .ok_or("expected NaN max_cost_usd to be rejected")?;
    assert_eq!(nan_err.code(), "invalid_argument");

    // Simulate process restart against the same persistent StateStore: all patched fields recover!
    let k2 = make_kernel();
    let _ = k2.recover().await?;
    let snap = k2.runtime_config();
    assert_eq!(snap.default_model, "custom/main-v2");
    assert_eq!(snap.bot_model.as_deref(), Some("custom/bot-v2"));
    assert_eq!(snap.stuck_warn_threshold, 6);
    assert_eq!(snap.bot_roster_size, 96);
    Ok(())
}

struct EchoControlNamespace {
    registry: Arc<kernel::capability::CapabilityRegistry>,
}

#[async_trait::async_trait]
impl kernel::gateway::ControlNamespace for EchoControlNamespace {
    async fn handle(
        &self,
        action: &str,
        payload: proto::Value,
        ctx: kernel::gateway::ControlContext,
    ) -> kernel::Result<proto::Value> {
        match action {
            "ping" | "auth.begin" => Ok(json!({
                "action": action,
                "actor": ctx.actor.label(),
                "echo": payload,
                "online_caps": self.registry.online_capabilities().len(),
            })),
            other => Err(KernelError::InvalidArgument(format!(
                "unknown echo action '{other}'"
            ))),
        }
    }
}

fn ctrl_req(op: &str, payload: proto::Value) -> ControlRequest {
    ControlRequest {
        op: op.to_owned(),
        payload,
        parent_call_id: None,
        parent_signal_id: None,
    }
}

#[tokio::test]
async fn control_namespace_routes_enforces_reserved_and_drops_cleanly() -> TestResult {
    use kernel::gateway::{ControlNamespace, is_valid_control_namespace};

    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let ctrl_token = "tok_ctrl_ns_secret";
    let data_only_token = "tok_data_only_secret";
    gw.put_token(
        "tok_ctrl_ns",
        ctrl_token,
        TokenPolicy::full(SourceId::new("cli:ctrl")?),
    )
    .await?;
    gw.put_token(
        "tok_data_only",
        data_only_token,
        TokenPolicy::data_only(SourceId::new("cli:data")?),
    )
    .await?;

    for bad in [
        "bot",
        "token",
        "config",
        "status",
        "identity",
        "pair",
        "ext",
        "",
        "BadCap",
        "a.b",
        "custom_ext",
    ] {
        assert!(!is_valid_control_namespace(bad), "'{bad}' must be rejected");
        let handler = Arc::new(EchoControlNamespace {
            registry: Arc::clone(h.kernel.capabilities()),
        });
        assert!(gw.register_control_service(bad, handler).is_err());
    }

    let ext = Arc::new(EchoControlNamespace {
        registry: Arc::clone(h.kernel.capabilities()),
    });
    let ext_weak = Arc::downgrade(&ext);
    let ext_dyn: Arc<dyn ControlNamespace> = ext;
    gw.register_control_service("custom-ext", Arc::clone(&ext_dyn))?;
    assert!(gw.register_control_service("custom-ext", ext_dyn).is_err());

    let no_cancel = kernel::CancelToken::new();
    let unauth = gw
        .handle_control(
            data_only_token,
            ctrl_req("custom-ext.ping", json!({})),
            &no_cancel,
        )
        .await;
    assert!(!unauth.ok && unauth.payload["code"] == "unauthorized");

    let resp = gw
        .handle_control(
            ctrl_token,
            ctrl_req("custom-ext.auth.begin", json!({ "server": "notion" })),
            &no_cancel,
        )
        .await;
    assert!(resp.ok, "unexpected failure: {}", resp.payload);
    assert_eq!(resp.payload["action"], "auth.begin");
    assert_eq!(resp.payload["echo"]["server"], "notion");

    let bad_action = gw
        .handle_control(
            ctrl_token,
            ctrl_req("custom-ext.nope", json!({})),
            &no_cancel,
        )
        .await;
    assert!(!bad_action.ok && bad_action.payload["code"] == "invalid_argument");

    assert!(gw.unregister_control_service("custom-ext"));
    assert!(!gw.unregister_control_service("custom-ext"));
    assert!(
        ext_weak.upgrade().is_none(),
        "handler must drop on unregister"
    );

    let after = gw
        .handle_control(
            ctrl_token,
            ctrl_req("custom-ext.ping", json!({})),
            &no_cancel,
        )
        .await;
    assert!(!after.ok && after.payload["code"] == "invalid_argument");
    Ok(())
}

#[tokio::test]
async fn event_list_supports_bidirectional_pagination_and_rejects_ambiguous_cursors() -> TestResult
{
    let h = TestHarness::new();
    let admin_sid = SourceId::new("ctl:pager")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-pager", TokenPolicy::control_only(admin_sid))?;

    let mut ids = Vec::new();
    for i in 1..=5_u32 {
        let ev = h
            .events
            .append(NewEvent::foreground(
                None,
                EventKind::User {
                    parts: vec![Part::text(format!("m-{i}"))],
                },
                false,
            ))
            .await?
            .into_event();
        ids.push(ev.id);
    }

    // Omitting both `since_id` and `before_id` returns the latest `limit` events in ascending order.
    let latest = h
        .control(
            "tok-pager",
            "event.list",
            json!({ "timeline": "foreground", "limit": 2 }),
        )
        .await;
    assert!(latest.ok);
    assert_eq!(latest.payload["has_more"], json!(true));
    let latest_events: Vec<Event> = serde_json::from_value(latest.payload["events"].clone())?;
    assert_eq!(
        latest_events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![ids[3], ids[4]]
    );

    // Scrolling up via `before_id` returns the next older page in ascending order.
    let older = h
        .control(
            "tok-pager",
            "event.list",
            json!({ "timeline": "foreground", "before_id": ids[3], "limit": 2 }),
        )
        .await;
    assert!(older.ok);
    assert_eq!(older.payload["has_more"], json!(true));
    let older_events: Vec<Event> = serde_json::from_value(older.payload["events"].clone())?;
    assert_eq!(
        older_events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![ids[1], ids[2]]
    );

    // Final backward page has `has_more == false`.
    let oldest = h
        .control(
            "tok-pager",
            "event.list",
            json!({ "timeline": "foreground", "before_id": ids[1], "limit": 2 }),
        )
        .await;
    assert!(oldest.ok);
    assert_eq!(oldest.payload["has_more"], json!(false));
    let oldest_events: Vec<Event> = serde_json::from_value(oldest.payload["events"].clone())?;
    assert_eq!(
        oldest_events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![ids[0]]
    );

    // Forward `since_id` pagination returns ascending events strictly after `since_id`.
    let fwd = h
        .control(
            "tok-pager",
            "event.list",
            json!({ "timeline": "foreground", "since_id": ids[1], "limit": 2 }),
        )
        .await;
    assert!(fwd.ok);
    assert_eq!(fwd.payload["has_more"], json!(true));
    let fwd_events: Vec<Event> = serde_json::from_value(fwd.payload["events"].clone())?;
    assert_eq!(
        fwd_events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![ids[2], ids[3]]
    );

    // Specifying both `since_id` and `before_id` is rejected outright.
    let both = h
        .control(
            "tok-pager",
            "event.list",
            json!({ "timeline": "foreground", "since_id": 1, "before_id": 5 }),
        )
        .await;
    assert!(!both.ok);
    assert_eq!(both.payload["code"], "invalid_argument");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_control_enforces_source_attribution_syscall_scope_and_isolated_live_streams()
-> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let op_sid = SourceId::new("ctl:desk")?;
    gw.set_memory_token(
        "tok-op",
        TokenPolicy::control_only(op_sid).with_label("Desktop Console"),
    )?;
    let (data_session, mut data_rx) = h.connect_channel("cli:main", "cli", "tok-data")?;

    // Extension without `SyscallScope::BotControl` is blocked from all bot write RPCs.
    let readonly_id = ExtensionId::new("ro-ext")?;
    let mut ro_perms = ExtensionPermissions::minimal(readonly_id);
    ro_perms.syscalls.insert(SyscallScope::TimelineRead);
    gw.set_memory_token("tok-ro", TokenPolicy::extension(ro_perms))?;
    let denied = h
        .control(
            "tok-ro",
            "bot.spawn",
            json!({ "name": "nope", "role": "denied" }),
        )
        .await;
    assert!(!denied.ok && denied.payload["code"] == "unauthorized");

    // Extension WITH `SyscallScope::BotControl` can spawn/talk/stop/close with authentic extension attribution.
    let orch_id = ExtensionId::new("orch")?;
    let mut orch_perms = ExtensionPermissions::minimal(orch_id);
    orch_perms.syscalls.insert(SyscallScope::BotControl);
    gw.set_memory_token("tok-orch", TokenPolicy::extension(orch_perms))?;

    let op_bot_id = ctl_spawn_bot(&h, "tok-op", "coder-a", "Auth specialist").await?;
    let ext_bot_id = ctl_spawn_bot(&h, "tok-orch", "coder-b", "Docs specialist").await?;

    let mut sub_op = h.kernel.signals().subscribe(
        SignalFilter::topics([SignalTopic::Stream, SignalTopic::Turns])
            .with_bot_ids([op_bot_id.clone()]),
    );
    h.oracle.push_step(
        "bot",
        ScriptedStep::Immediate {
            text_chunks: vec!["chunk-1 ".to_owned(), "chunk-2".to_owned()],
            turn: text_turn("chunk-1 chunk-2"),
            input_tokens: 120,
            output_tokens: 24,
        },
    );
    assert!(
        h.control(
            "tok-op",
            "bot.talk",
            json!({ "bot_id": op_bot_id, "parts": [{ "type": "text", "text": "fix auth" }] }),
        )
        .await
        .ok
    );
    h.wait_until_bots_idle().await;

    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("bot-b-reply")));
    assert!(
        h.control(
            "tok-orch",
            "bot.talk",
            json!({ "bot_id": ext_bot_id, "parts": [{ "type": "text", "text": "update docs" }] }),
        )
        .await
        .ok
    );
    h.wait_until_bots_idle().await;

    assert_bot_attribution_and_stream_isolation(
        &h,
        &op_bot_id,
        &ext_bot_id,
        &mut sub_op,
        &mut data_rx,
    )
    .await?;
    assert!(
        h.control("tok-orch", "bot.close", json!({ "bot_id": ext_bot_id }))
            .await
            .ok
    );
    data_session.disconnect();
    Ok(())
}

async fn assert_bot_attribution_and_stream_isolation(
    h: &TestHarness,
    op_bot_id: &BotId,
    ext_bot_id: &BotId,
    sub_op: &mut kernel::signal::SignalSubscription,
    data_rx: &mut tokio::sync::mpsc::Receiver<DataServerFrame>,
) -> TestResult {
    // Verify authentic Source headers on both bot timelines (never forged `[from: foreground]`).
    let op_events = h
        .events
        .list_since(Timeline::Bot(op_bot_id.as_str()), 0, 10)
        .await?;
    let EventKind::User { parts: op_parts } = &op_events[0].kind else {
        return Err("expected User event on op_bot".into());
    };
    let op_text = op_parts[0].as_text().unwrap_or("");
    assert!(op_text.starts_with("[source: ctl:desk (control, \"Desktop Console\")]"));

    let ext_events = h
        .events
        .list_since(Timeline::Bot(ext_bot_id.as_str()), 0, 10)
        .await?;
    let EventKind::User { parts: ext_parts } = &ext_events[0].kind else {
        return Err("expected User event on ext_bot".into());
    };
    let ext_text = ext_parts[0].as_text().unwrap_or("");
    assert!(ext_text.starts_with("[source: ext:orch (extension)]"));

    // Drain filtered Signal subscription for op_bot: sees op_bot chunks + End + TurnFinished (matching non-zero turn_id) and ZERO ext_bot signals.
    let mut streamed_text = String::new();
    let mut stream_end_turn = None;
    let mut finished_turn = None;
    while let Some(SignalRecv::Signal(ev)) = sub_op.try_recv() {
        assert_eq!(ev.bot_id(), Some(op_bot_id.as_str()));
        match ev.as_ref() {
            Signal::Stream {
                actor: Actor::Bot { id, .. },
                turn_id,
                frame,
            } => {
                assert_eq!(id, op_bot_id);
                assert!(*turn_id >= 1);
                match frame {
                    StreamFrame::Text { text } => streamed_text.push_str(text),
                    StreamFrame::End { event_id } => {
                        assert!(event_id.is_some());
                        stream_end_turn = Some(*turn_id);
                    }
                    _ => {}
                }
            }
            Signal::TurnFinished {
                actor: Actor::Bot { id, .. },
                turn_id,
                aborted,
                ..
            } => {
                assert_eq!(id, op_bot_id);
                assert!(!aborted);
                finished_turn = Some(*turn_id);
            }
            other => return Err(format!("unexpected filtered signal: {other:?}").into()),
        }
    }
    assert_eq!(streamed_text, "chunk-1 chunk-2");
    assert!(stream_end_turn.is_some());
    assert_eq!(stream_end_turn, finished_turn);

    // DataPlane stays 100% pure Foreground: zero Bot stream frames leaked onto DataSession.
    let leaked = drain_channel(data_rx);
    assert!(
        leaked.is_empty(),
        "expected zero Bot frames on DataPlane: {leaked:?}"
    );
    Ok(())
}

async fn ctl_spawn_bot(
    h: &TestHarness,
    token: &str,
    name: &str,
    role: &str,
) -> Result<BotId, Box<dyn std::error::Error>> {
    let resp = h
        .control(token, "bot.spawn", json!({ "name": name, "role": role }))
        .await;
    assert!(resp.ok, "bot.spawn failed for '{name}': {}", resp.payload);
    let raw_id = resp.payload["bot"]["id"]
        .as_str()
        .ok_or("missing spawned bot id")?;
    Ok(BotId::new(raw_id)?)
}

fn register_ext_token(
    h: &TestHarness,
    token: &str,
    ext_name: &str,
    scopes: &[SyscallScope],
) -> TestResult {
    let mut perms = ExtensionPermissions::minimal(ExtensionId::new(ext_name)?);
    perms.syscalls.extend(scopes.iter().copied());
    h.kernel
        .gateway()
        .set_memory_token(token, TokenPolicy::extension(perms))?;
    Ok(())
}

async fn spawn_isolated_avatar_bot(
    h: &TestHarness,
    token: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let spawn_resp = h
        .control(
            token,
            "bot.spawn",
            json!({
                "name": "avatar-bob",
                "role": "External peer session",
                "instructions": "Initial instructions",
                "policy": {
                    "layers": {
                        "isolation": {
                            "before_infer_hooks": { "mode": "allow_only", "allow": [] },
                            "static_slots": { "mode": "allow_only", "allow": [] }
                        }
                    },
                    "in_roster": false
                }
            }),
        )
        .await;
    assert!(spawn_resp.ok, "bot.spawn failed: {}", spawn_resp.payload);
    assert_eq!(spawn_resp.payload["bot"]["owner"], json!("ext:avatar"));
    assert_eq!(
        spawn_resp.payload["bot"]["policy"]["in_roster"],
        json!(false)
    );
    Ok(spawn_resp.payload["bot"]["id"]
        .as_str()
        .ok_or("missing bot id")?
        .to_owned())
}

#[tokio::test]
async fn bot_patch_enforces_bot_control_scope_and_persists_policy_layers() -> TestResult {
    let h = TestHarness::new();
    let op_tok = "tok_op_patch";
    let read_only_ext_tok = "tok_ext_ro_patch";
    let bot_ctl_ext_tok = "tok_ext_ctl_patch";

    h.kernel
        .gateway()
        .set_memory_token(op_tok, TokenPolicy::full(SourceId::new("cli:op-patch")?))?;
    register_ext_token(
        &h,
        read_only_ext_tok,
        "reader",
        &[SyscallScope::TimelineRead],
    )?;
    register_ext_token(
        &h,
        bot_ctl_ext_tok,
        "avatar",
        &[SyscallScope::TimelineRead, SyscallScope::BotControl],
    )?;

    let bot_id = spawn_isolated_avatar_bot(&h, bot_ctl_ext_tok).await?;

    // Extension lacking `SyscallScope::BotControl` is rejected on `bot.patch`.
    let denied = h
        .control(
            read_only_ext_tok,
            "bot.patch",
            json!({ "bot_id": bot_id, "name": "unauthorized" }),
        )
        .await;
    assert!(!denied.ok);
    assert_eq!(denied.payload["code"], json!("unauthorized"));

    // Strict `deny_unknown_fields`: unknown typo key on `bot.patch` fails loudly.
    let typo_patch = h
        .control(
            bot_ctl_ext_tok,
            "bot.patch",
            json!({ "bot_id": bot_id, "polcy": { "in_roster": true } }),
        )
        .await;
    assert!(!typo_patch.ok);
    assert_eq!(typo_patch.payload["code"], json!("invalid_argument"));

    // Authorized extension patches name, clears instructions (`null`), and installs `privacy` layer.
    let patched = h
        .control(
            bot_ctl_ext_tok,
            "bot.patch",
            json!({
                "bot_id": bot_id,
                "name": "avatar-bob-v2",
                "instructions": null,
                "policy": {
                    "layers": {
                        "privacy": {
                            "capabilities": {
                                "mode": "allow_only",
                                "allow": [{ "kind": "tool", "value": "ext_mcp_cal__free_slots" }]
                            }
                        }
                    }
                }
            }),
        )
        .await;
    assert!(patched.ok, "bot.patch failed: {}", patched.payload);
    assert_eq!(patched.payload["bot"]["name"], json!("avatar-bob-v2"));
    assert!(patched.payload["bot"].get("instructions").is_none());
    assert!(patched.payload["bot"]["policy"]["layers"]["privacy"]["capabilities"].is_object());
    assert!(patched.payload["bot"]["policy"]["layers"]["isolation"]["static_slots"].is_object());

    // Operator query with `in_roster: false` finds it while `bot.roster` omits it.
    let roster = h.control(op_tok, "bot.roster", json!({})).await;
    assert!(roster.ok);
    assert_eq!(roster.payload["bots"].as_array().map(Vec::len), Some(0));
    let query_non_roster = h
        .control(op_tok, "bot.query", json!({ "in_roster": false }))
        .await;
    assert!(query_non_roster.ok);
    assert_eq!(
        query_non_roster.payload["items"].as_array().map(Vec::len),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn bot_control_grants_global_bot_ops_while_keeping_event_list_privacy() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op-iso")?))?;
    for (tok, ext_name) in [("tok-alpha", "alpha"), ("tok-beta", "beta")] {
        let mut perms = ExtensionPermissions::minimal(ExtensionId::new(ext_name)?);
        perms.syscalls.insert(SyscallScope::BotControl);
        gw.set_memory_token(tok, TokenPolicy::extension(perms))?;
    }

    let op_bot = ctl_spawn_bot(&h, "tok-op", "op-worker", "Operator bot").await?;
    let alpha_bot = ctl_spawn_bot(&h, "tok-alpha", "alpha-avatar", "Alpha bot").await?;
    let beta_bot = ctl_spawn_bot(&h, "tok-beta", "beta-avatar", "Beta bot").await?;

    // Minimalist global `BotControl`: `ext:alpha` sees and operates on ALL bots (`op`, `alpha`, `beta`).
    assert!(
        h.control("tok-alpha", "bot.get", json!({ "bot_id": op_bot }))
            .await
            .ok
    );
    assert!(
        h.control("tok-alpha", "bot.get", json!({ "bot_id": beta_bot }))
            .await
            .ok
    );
    let alpha_roster = h.control("tok-alpha", "bot.roster", json!({})).await;
    assert_eq!(
        alpha_roster.payload["bots"].as_array().map(Vec::len),
        Some(3)
    );
    let alpha_query = h
        .control("tok-alpha", "bot.query", json!({ "owner": "ext:beta" }))
        .await;
    assert_eq!(alpha_query.payload["items"][0]["id"], json!(beta_bot));

    assert!(
        h.control(
            "tok-alpha",
            "bot.patch",
            json!({ "bot_id": op_bot, "name": "patched" })
        )
        .await
        .ok
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("pong")));
    let talk_payload = json!({
        "bot_id": op_bot,
        "parts": [{ "type": "text", "text": "scheduled ping" }],
        "idempotency_key": "cron-run-1"
    });
    let talk_first = h
        .control("tok-alpha", "bot.talk", talk_payload.clone())
        .await;
    assert!(talk_first.ok && talk_first.payload["created"] == true);
    let talk_dup = h.control("tok-alpha", "bot.talk", talk_payload).await;
    assert!(talk_dup.ok && talk_dup.payload["created"] == false);
    h.wait_until_bots_idle().await;
    assert!(
        h.control("tok-alpha", "bot.stop", json!({ "bot_id": beta_bot }))
            .await
            .ok
    );
    assert!(
        h.control("tok-alpha", "bot.close", json!({ "bot_id": beta_bot }))
            .await
            .ok
    );

    // Privacy boundary remains intact: without `TimelineRead`, `event.list` allows own bots only.
    assert!(
        h.control(
            "tok-alpha",
            "event.list",
            json!({ "timeline": format!("bot:{alpha_bot}") })
        )
        .await
        .ok
    );
    for timeline in [
        format!("bot:{beta_bot}"),
        format!("bot:{op_bot}"),
        "foreground".to_owned(),
        "channel:cli:op-iso".to_owned(),
    ] {
        let resp = h
            .control("tok-alpha", "event.list", json!({ "timeline": timeline }))
            .await;
        assert!(!resp.ok && resp.payload["code"] == "unauthorized");
    }
    let op_all = h.control("tok-op", "bot.query", json!({})).await;
    assert_eq!(op_all.payload["items"].as_array().map(Vec::len), Some(3));
    Ok(())
}

#[tokio::test]
async fn identity_sign_enforces_scope_pins_source_and_verifies_offline() -> TestResult {
    use kernel::identity::{generate_identity, rotate_identity};
    use proto::identity::verify::{verify_identity_signature, verify_identity_snapshot};
    use proto::identity::{IdentitySignRequest, IdentitySignature, IdentitySnapshot};

    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let generated = generate_identity(
        1_700_000_000_000,
        Some("SignerNode".to_owned()),
        None,
        vec![],
    );
    let initial_log = generated.log.clone();
    gw.install_identity(generated.log, generated.profile, generated.signing_key)
        .await?;
    register_ext_token(&h, "tok-min", "minimal", &[])?;
    register_ext_token(&h, "tok-peer", "peer", &[SyscallScope::IdentitySign])?;

    let payload = b"{\"from\":\"om1_alice\",\"msg\":\"hi\"}";
    let sign_req = serde_json::to_value(IdentitySignRequest::from_bytes("peer.envelope", payload))?;

    // Extension without `IdentitySign` scope cannot call `identity.sign`.
    let denied = h
        .control("tok-min", "identity.sign", sign_req.clone())
        .await;
    assert!(!denied.ok && denied.payload["code"] == "unauthorized");

    // Invalid purpose returns `invalid_argument`.
    let bad_purpose = h
        .control(
            "tok-peer",
            "identity.sign",
            serde_json::to_value(IdentitySignRequest::from_bytes("Bad Purpose", payload))?,
        )
        .await;
    assert!(!bad_purpose.ok && bad_purpose.payload["code"] == "invalid_argument");

    // Authorized extension signs under server-authoritative `ext:peer` and verifies offline.
    let snap_v0: IdentitySnapshot = serde_json::from_value(
        h.control("tok-peer", "identity.get", json!({}))
            .await
            .payload,
    )?;
    let verified_v0 = verify_identity_snapshot(&snap_v0, None, None)?;

    let sig_resp = h
        .control("tok-peer", "identity.sign", sign_req.clone())
        .await;
    assert!(sig_resp.ok, "identity.sign failed: {}", sig_resp.payload);
    let sig_v0: IdentitySignature = serde_json::from_value(sig_resp.payload)?;
    let peer_src = SourceId::new("ext:peer")?;
    assert_eq!(sig_v0.source_id, peer_src);
    assert_eq!(sig_v0.key_seq, 0);
    verify_identity_signature(&verified_v0, &sig_v0, &peer_src, "peer.envelope", payload)?;

    // After offline cold-key rotation, new signature carries key_seq=1 and old key_seq=0 fails against active key.
    let rotated = rotate_identity(&initial_log, &generated.recovery_key, 1_700_000_005_000)?;
    gw.apply_identity_rotation(rotated.log, rotated.signing_key)
        .await?;
    let snap_v1: IdentitySnapshot = serde_json::from_value(
        h.control("tok-peer", "identity.get", json!({}))
            .await
            .payload,
    )?;
    let verified_v1 = verify_identity_snapshot(&snap_v1, Some(&verified_v0.machine_id), None)?;
    assert_eq!(verified_v1.active_seq, 1);

    let sig_v1: IdentitySignature = serde_json::from_value(
        h.control("tok-peer", "identity.sign", sign_req)
            .await
            .payload,
    )?;
    assert_eq!(sig_v1.key_seq, 1);
    verify_identity_signature(&verified_v1, &sig_v1, &peer_src, "peer.envelope", payload)?;
    assert!(
        verify_identity_signature(&verified_v1, &sig_v0, &peer_src, "peer.envelope", payload)
            .is_err()
    );
    Ok(())
}

fn drain_runtime_kinds(
    sub: &mut kernel::signal::SignalSubscription,
) -> std::collections::BTreeSet<proto::signal::RuntimeChangeKind> {
    let mut seen = std::collections::BTreeSet::new();
    while let Some(kernel::signal::SignalRecv::Signal(sig)) = sub.try_recv() {
        if let proto::signal::Signal::RuntimeChanged { kind } = *sig {
            seen.insert(kind);
        }
    }
    seen
}

fn demo_remote_registration() -> Result<proto::wire::ExtensionRegistration, proto::IdError> {
    use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
    use proto::wire::ExtensionRegistration;
    let mut reg = ExtensionRegistration::new(Source::new(SourceId::new("ext:demo")?, "extension"))
        .with_control_services(["demo"]);
    reg.capability_groups = vec![CapabilityGroup {
        interface: None,
        name: "tools".to_owned(),
        exposure: AgentExposure::Bot,
        claim: Some("Demo tools".to_owned()),
        instructions: Some("Use ping wisely.".to_owned()),
        entries: vec![CapabilitySpec {
            name: "ping".to_owned(),
            description: "Ping".to_owned(),
            params_schema: json!({ "type": "object" }),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::default(),
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        }],
        requires: Vec::new(),
    }];
    Ok(reg)
}

async fn setup_introspection_tokens(h: &TestHarness) -> TestResult {
    use proto::{ExtensionId, ExtensionPermissions, PlaneAccess};
    let gw = h.kernel.gateway();
    gw.put_token(
        "admin-1",
        "tok-admin",
        TokenPolicy::full(SourceId::new("desktop:mac")?),
    )
    .await?;
    gw.set_memory_token(
        "tok-data",
        TokenPolicy {
            source_id: SourceId::new("mobile:ios")?,
            label: None,
            planes: PlaneAccess::DATA_ONLY,
            extension: None,
        },
    )?;
    let mut ext_perms = ExtensionPermissions::minimal(ExtensionId::new("demo")?);
    ext_perms.upcalls.insert(proto::UpcallKind::Capability);
    ext_perms.upcalls.insert(proto::UpcallKind::Control);
    ext_perms.control_provide.insert("demo".to_owned());
    gw.set_memory_token("tok-ext", TokenPolicy::extension(ext_perms))?;
    Ok(())
}

#[tokio::test]
async fn status_namespaces_capability_groups_runtime_signals_and_signal_stream() -> TestResult {
    use proto::ORACLE_CONTROL_NAMESPACE;
    use proto::capability::AgentExposure;
    use proto::control::{CapabilitySnapshot, StatusSnapshot};
    use proto::signal::{SignalFilter, SignalTopic};

    let h = TestHarness::new();
    setup_introspection_tokens(&h).await?;
    let gw = h.kernel.gateway();

    assert!(
        gw.open_signal_stream("tok-data", SignalFilter::all())
            .is_err()
    );
    assert!(
        gw.open_signal_stream("tok-ext", SignalFilter::all())
            .is_err()
    );
    let (sig_sess_a, mut obs_a) =
        gw.open_signal_stream("tok-admin", SignalFilter::topics([SignalTopic::Runtime]))?;
    let (sig_sess_b, mut obs_b) =
        gw.open_signal_stream("tok-admin", SignalFilter::topics([SignalTopic::Runtime]))?;
    let (revoked_a, revoked_b) = (
        sig_sess_a.revoked_token().clone(),
        sig_sess_b.revoked_token().clone(),
    );
    assert_eq!(sig_sess_a.source_id(), &SourceId::new("desktop:mac")?);
    assert_eq!(sig_sess_a.source_id(), sig_sess_b.source_id());
    assert_eq!(h.kernel.metrics().snapshot().active_signal_sessions, 2);

    gw.register_host_control_service(
        ORACLE_CONTROL_NAMESPACE,
        Arc::new(EchoControlNamespace {
            registry: Arc::clone(h.kernel.capabilities()),
        }),
    )?;
    let (ext_session, _ext_rx, _ext_obs) = gw
        .connect_extension("tok-ext", demo_remote_registration()?)
        .await?;

    let status: StatusSnapshot =
        serde_json::from_value(h.control("tok-admin", "status", json!({})).await.payload)?;
    let ns_pairs: Vec<(&str, Option<&str>)> = status
        .control_services
        .iter()
        .map(|n| (n.namespace.as_str(), n.owner.as_ref().map(SourceId::as_str)))
        .collect();
    assert_eq!(
        ns_pairs,
        vec![("demo", Some("ext:demo")), ("ext", None), ("oracle", None)]
    );
    assert_eq!(status.metrics.active_signal_sessions, 2);
    drop((sig_sess_a, sig_sess_b));
    assert_eq!(h.kernel.metrics().snapshot().active_signal_sessions, 0);

    let caps: CapabilitySnapshot = serde_json::from_value(
        h.control("tok-admin", "capability.list", json!({}))
            .await
            .payload,
    )?;
    let remote_group = caps
        .groups
        .iter()
        .find(|g| g.name == "ext_demo_tools")
        .ok_or("expected structured remote capability group")?;
    assert_eq!(remote_group.owner, Some(SourceId::new("ext:demo")?));
    assert_eq!(remote_group.exposure, AgentExposure::Bot);
    assert_eq!(remote_group.claim.as_deref(), Some("Demo tools"));
    assert_eq!(
        remote_group.instructions.as_deref(),
        Some("Use ping wisely.")
    );
    assert_eq!(remote_group.entries[0].name, "ext_demo_tools__ping");

    let _ = h
        .control(
            "tok-admin",
            "config.patch",
            json!({ "stuck_warn_threshold": 4 }),
        )
        .await;
    let _ = h
        .control(
            "tok-admin",
            "slot.put",
            json!({ "slot_id": "persona", "content": "concise" }),
        )
        .await;
    drop(ext_session);

    verify_runtime_signals_and_revocation(&h, &mut obs_a, &mut obs_b, &revoked_a, &revoked_b).await
}

async fn verify_runtime_signals_and_revocation(
    h: &TestHarness,
    obs_a: &mut kernel::signal::SignalSubscription,
    obs_b: &mut kernel::signal::SignalSubscription,
    revoked_a: &kernel::CancelToken,
    revoked_b: &kernel::CancelToken,
) -> TestResult {
    use proto::signal::RuntimeChangeKind;

    let (seen_a, seen_b) = (drain_runtime_kinds(obs_a), drain_runtime_kinds(obs_b));
    for expected in [
        RuntimeChangeKind::ControlNamespaces,
        RuntimeChangeKind::Capabilities,
        RuntimeChangeKind::Config,
        RuntimeChangeKind::Slots,
    ] {
        assert!(seen_a.contains(&expected), "obs_a missed {expected:?}");
        assert!(seen_b.contains(&expected), "obs_b missed {expected:?}");
    }
    let secret_denied = h
        .control(
            "tok-admin",
            "secret.get",
            json!({ "namespace": "oracle", "key": "provider:openai" }),
        )
        .await;
    assert!(!secret_denied.ok);
    assert!(!revoked_a.is_cancelled() && !revoked_b.is_cancelled());
    assert!(h.kernel.gateway().revoke_token("admin-1").await?);
    assert!(revoked_a.is_cancelled() && revoked_b.is_cancelled());
    Ok(())
}

#[tokio::test]
async fn token_create_rotate_expiry_last_used_and_status_platform() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let _mid = gw
        .init_ephemeral_identity(
            Some("Node".to_owned()),
            None,
            vec!["https://a.example.com".to_owned()],
        )
        .await?;

    let admin_sid = SourceId::new("cli:admin")?;
    gw.put_token("admin-1", "tok-admin", TokenPolicy::full(admin_sid))
        .await?;

    // Status exposes server host platform cleanly for authenticated callers.
    let status_resp = h.control("tok-admin", "status", json!({})).await;
    assert!(status_resp.ok);
    let snap: proto::control::StatusSnapshot = serde_json::from_value(status_resp.payload)?;
    assert_eq!(
        snap.platform.as_deref(),
        Some(proto::current_platform_target().as_str())
    );

    // `token.create` mints a scoped bearer token with deterministic `created_at` and `expires_at`.
    let created_resp = h
        .control(
            "tok-admin",
            "token.create",
            json!({
                "source_id": "ci:bot",
                "planes": { "data": false, "control": true, "extension": false },
                "label": "CI Runner",
                "ttl_secs": 60
            }),
        )
        .await;
    assert!(created_resp.ok, "{:?}", created_resp.payload);
    let created: proto::CreatedToken = serde_json::from_value(created_resp.payload)?;
    assert!(created.token.starts_with("om_tok_"));
    assert_eq!(created.summary.created_at, Some(h.clock.now_ms()));
    assert_eq!(created.summary.last_used_at, None);
    assert_eq!(created.summary.expires_at, Some(h.clock.now_ms() + 60_000));

    // Authenticating updates `last_used_at` lock-free and flushes durably to StateStore.
    h.clock.advance_ms(5_000);
    let check_resp = h.control(&created.token, "status", json!({})).await;
    assert!(check_resp.ok);
    let list_before_flush = gw.list_token_summaries();
    let found = list_before_flush
        .iter()
        .find(|t| t.id == created.summary.id)
        .ok_or("created token missing from list")?;
    assert_eq!(found.last_used_at, Some(h.clock.now_ms()));
    assert!(gw.flush_token_usage(0).await? >= 1);

    // Expiring token cannot self-extend; omitting `ttl_secs` preserves `expires_at`.
    let extend_denied = h
        .control(
            &created.token,
            "token.rotate",
            json!({ "grace_secs": 10, "ttl_secs": 120 }),
        )
        .await;
    assert!(!extend_denied.ok && extend_denied.payload["code"] == "unauthorized");

    let grace_resp = h
        .control(&created.token, "token.rotate", json!({ "grace_secs": 10 }))
        .await;
    assert!(grace_resp.ok, "{:?}", grace_resp.payload);
    let rotated_grace: proto::RotatedToken = serde_json::from_value(grace_resp.payload)?;
    assert_eq!(rotated_grace.previous_id, created.summary.id);
    assert_eq!(rotated_grace.summary.expires_at, created.summary.expires_at);
    assert_eq!(
        rotated_grace.previous_expires_at,
        Some(h.clock.now_ms() + 10_000)
    );
    assert!(
        gw.authenticate(&created.token).is_ok() && gw.authenticate(&rotated_grace.token).is_ok()
    );

    h.clock.advance_ms(10_000);
    assert_eq!(
        gw.authenticate(&created.token).err().map(|e| e.code()),
        Some("unauthorized")
    );
    assert!(gw.authenticate(&rotated_grace.token).is_ok());
    assert_eq!(gw.purge_expired_tokens().await?, 1);

    // Default `grace_secs = 0` immediately revokes the previous secret and cancels signal streams.
    let (sig_sess, _sub) =
        gw.open_signal_stream(&rotated_grace.token, proto::signal::SignalFilter::default())?;
    let obs_revoked = sig_sess.revoked_token().clone();
    assert!(!obs_revoked.is_cancelled());
    let immediate_resp = h
        .control(&rotated_grace.token, "token.rotate", json!({}))
        .await;
    assert!(immediate_resp.ok, "{:?}", immediate_resp.payload);
    let rotated_now: proto::RotatedToken = serde_json::from_value(immediate_resp.payload)?;
    assert_eq!(rotated_now.previous_expires_at, None);
    assert_eq!(rotated_now.summary.expires_at, created.summary.expires_at);
    assert!(obs_revoked.is_cancelled());
    assert!(
        gw.authenticate(&rotated_grace.token).is_err()
            && gw.authenticate(&rotated_now.token).is_ok()
    );

    gw.set_memory_token("mem-secret", TokenPolicy::full(SourceId::new("cli:mem")?))?;
    assert!(!h.control("mem-secret", "token.rotate", json!({})).await.ok);
    Ok(())
}

#[tokio::test]
async fn token_and_pair_enforce_privilege_attenuation() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.init_ephemeral_identity(
        Some("Node".to_owned()),
        None,
        vec!["https://node.example.com".to_owned()],
    )
    .await?;
    gw.put_token(
        "root-full",
        "tok-root-full",
        TokenPolicy::full(SourceId::new("cli:root")?),
    )
    .await?;
    gw.put_token(
        "ctl-only",
        "tok-ctl-only",
        TokenPolicy::control_only(SourceId::new("cli:ctl")?),
    )
    .await?;

    let denied_ops = [
        (
            "token.create",
            json!({ "source_id": "cli:esc", "planes": { "data": true, "control": true, "extension": true } }),
        ),
        (
            "token.put",
            json!({ "id": "forged", "token": "tok-forged", "policy": { "source_id": "cli:f", "planes": { "data": true, "control": true, "extension": true } } }),
        ),
        (
            "token.put",
            json!({ "id": "root-full", "token": "tok-hijack", "policy": { "source_id": "cli:ctl", "planes": { "data": false, "control": true, "extension": false } } }),
        ),
        ("token.rotate", json!({ "id": "root-full" })),
        ("token.revoke", json!({ "id": "root-full" })),
        (
            "pair.create",
            json!({ "planes": { "data": true, "control": true, "extension": true } }),
        ),
    ];
    for (op, body) in denied_ops {
        let resp = h.control("tok-ctl-only", op, body).await;
        assert!(!resp.ok, "expected CONTROL_ONLY to be denied for {op}");
        assert_eq!(resp.payload["code"], "unauthorized");
    }

    let ok_pair = h
        .control(
            "tok-ctl-only",
            "pair.create",
            json!({ "planes": { "data": false, "control": true, "extension": false } }),
        )
        .await;
    assert!(ok_pair.ok, "{:?}", ok_pair.payload);

    let mut bad_perms = proto::ExtensionPermissions::minimal(proto::ExtensionId::new("evil")?);
    bad_perms.upcalls.insert(proto::UpcallKind::Control);
    bad_perms.control_provide.insert("token".to_owned());
    let bad_ns_resp = h
        .control(
            "tok-root-full",
            "token.create",
            json!({
                "source_id": "ext:evil",
                "planes": { "data": false, "control": false, "extension": true },
                "extension": bad_perms
            }),
        )
        .await;
    assert!(!bad_ns_resp.ok && bad_ns_resp.payload["code"] == "invalid_argument");

    let exp_resp = h
        .control(
            "tok-root-full",
            "token.create",
            json!({
                "source_id": "cli:temp-admin",
                "planes": { "data": true, "control": true, "extension": true },
                "ttl_secs": 30
            }),
        )
        .await;
    let exp_full: proto::CreatedToken = serde_json::from_value(exp_resp.payload)?;
    let child_denied = h.control(&exp_full.token,
        "token.create",
        json!({ "source_id": "cli:imm", "planes": { "data": false, "control": true, "extension": false } }),
    )
    .await;
    assert!(!child_denied.ok && child_denied.payload["code"] == "unauthorized");
    let pair_denied = h
        .control(
            &exp_full.token,
            "pair.create",
            json!({ "planes": { "data": false, "control": true, "extension": false } }),
        )
        .await;
    assert!(!pair_denied.ok && pair_denied.payload["code"] == "unauthorized");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn token_put_eviction_and_dedicated_auth_maintenance_work() -> TestResult {
    let cfg = kernel::KernelConfig {
        blob_sweep_interval: std::time::Duration::ZERO,
        auth_maintenance_interval: std::time::Duration::from_millis(20),
        metrics_sample_interval: std::time::Duration::ZERO,
        ..kernel::KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);
    let gw = h.kernel.gateway();
    gw.init_ephemeral_identity(
        Some("Node".to_owned()),
        None,
        vec!["https://node.example.com".to_owned()],
    )
    .await?;
    gw.put_token(
        "root-full",
        "tok-root-full",
        TokenPolicy::full(SourceId::new("cli:root")?),
    )
    .await?;
    gw.put_token(
        "ctl-only",
        "tok-ctl-only",
        TokenPolicy::control_only(SourceId::new("cli:ctl")?),
    )
    .await?;

    let (sig_sess, _sub) =
        gw.open_signal_stream("tok-ctl-only", proto::signal::SignalFilter::default())?;
    let obs_revoked = sig_sess.revoked_token().clone();
    assert!(!obs_revoked.is_cancelled());
    let replace_resp = h
        .control(
            "tok-root-full",
            "token.put",
            json!({
                "id": "ctl-only",
                "token": "tok-ctl-only-v2",
                "policy": {
                    "source_id": "cli:ctl",
                    "planes": { "data": false, "control": true, "extension": false }
                }
            }),
        )
        .await;
    assert!(replace_resp.ok, "{:?}", replace_resp.payload);
    assert!(obs_revoked.is_cancelled());
    assert!(gw.authenticate("tok-ctl-only").is_err() && gw.authenticate("tok-ctl-only-v2").is_ok());

    let exp_full = gw
        .create_token(proto::permissions::CreateTokenRequest {
            source_id: SourceId::new("cli:temp-admin")?,
            planes: proto::PlaneAccess::FULL,
            label: None,
            extension: None,
            ttl_secs: Some(30),
        })
        .await?;
    let (exp_sig_sess, _sub2) =
        gw.open_signal_stream(&exp_full.token, proto::signal::SignalFilter::default())?;
    let exp_obs_revoked = exp_sig_sess.revoked_token().clone();
    let kernel_task = {
        let kernel = Arc::clone(&h.kernel);
        tokio::spawn(async move { kernel.run().await })
    };
    h.clock.advance_ms(31_000);
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        exp_obs_revoked.cancelled(),
    )
    .await
    .map_err(|_| "auth maintenance did not purge expired token while blob_sweep_interval = 0")?;

    let (_, ticket) = gw
        .create_pairing_ticket(
            kernel::gateway::PairingPolicy::full_peer(),
            None,
            None,
            None,
        )
        .await?;
    let redeemed = gw
        .redeem_pairing_ticket(&proto::pairing::PairingRedeemRequest {
            code: ticket.code,
            client_nonce: "nonce-reuse-expired-source".to_owned(),
            device_label: Some("Temp Admin".to_owned()),
            device_kind: Some("cli".to_owned()),
            source_id: Some(SourceId::new("cli:temp-admin")?),
        })
        .await?;
    assert_eq!(redeemed.source_id.as_str(), "cli:temp-admin");

    h.kernel.shutdown();
    let _ = kernel_task.await?;
    Ok(())
}

struct MockExtHost;

#[async_trait::async_trait]
impl kernel::gateway::ExtensionSupervisor for MockExtHost {
    fn list_supervised(&self) -> Vec<proto::ExtensionSummary> {
        Vec::new()
    }

    fn get_supervised(&self, _: &proto::ExtensionId) -> Option<proto::ExtensionDetail> {
        None
    }

    fn is_supervised(&self, id: &proto::ExtensionId) -> bool {
        id.as_str() == "image"
    }

    async fn install(
        &self,
        _: proto::ExtensionInstallRequest,
    ) -> kernel::Result<proto::ExtensionInstallResult> {
        Err(KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn remove(
        &self,
        _: &proto::ExtensionId,
        _: bool,
    ) -> kernel::Result<proto::ExtensionRemoveResult> {
        Err(KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn set_enabled(
        &self,
        _: &proto::ExtensionId,
        _: bool,
        _: bool,
    ) -> kernel::Result<proto::ExtensionSummary> {
        Err(KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn reload(&self, _: &proto::ExtensionId) -> kernel::Result<proto::ExtensionSummary> {
        Err(KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn rollback(
        &self,
        _: &proto::ExtensionId,
        _: bool,
    ) -> kernel::Result<proto::ExtensionRollbackResult> {
        Err(KernelError::InvalidArgument("mock".to_owned()))
    }

    fn dependency_graph(&self) -> kernel::Result<proto::ExtensionDependencyGraphView> {
        Ok(proto::ExtensionDependencyGraph::default().to_view())
    }

    fn lockfile(&self) -> kernel::Result<proto::ExtensionLockfile> {
        Ok(proto::ExtensionLockfile {
            schema_version: proto::EXTENSION_LOCKFILE_SCHEMA_VERSION,
            generated_at_ms: 0,
            api_level: proto::wire::EXTENSION_API_LEVEL,
            platform: proto::current_platform_target(),
            extensions: Vec::new(),
        })
    }

    fn trust_list(&self) -> kernel::Result<proto::ExtensionTrustStore> {
        Ok(proto::ExtensionTrustStore::default())
    }

    async fn trust_add(
        &self,
        _: proto::ExtensionTrustAddRequest,
    ) -> kernel::Result<proto::TrustedKeyRecord> {
        Err(KernelError::InvalidArgument("mock".to_owned()))
    }

    async fn trust_remove(&self, _: &str) -> kernel::Result<bool> {
        Ok(false)
    }

    async fn trust_record_watermark(&self, _: &str, sequence: u64) -> kernel::Result<u64> {
        Ok(sequence)
    }

    async fn config_get(
        &self,
        id: &proto::ExtensionId,
    ) -> kernel::Result<proto::ExtensionConfigView> {
        Ok(proto::ExtensionConfigView {
            extension_id: id.clone(),
            schema_version: 1,
            revision: 1,
            updated_at_ms: None,
            schema: proto::ExtensionConfigSchema::default(),
            values: std::collections::BTreeMap::new(),
            effective_values: std::collections::BTreeMap::new(),
            secrets: std::collections::BTreeMap::new(),
            missing_required: Vec::new(),
            unknown_stored_keys: Vec::new(),
            resolved_sources: std::collections::BTreeMap::new(),
        })
    }

    async fn config_patch(
        &self,
        req: proto::ExtensionConfigPatchRequest,
    ) -> kernel::Result<proto::ExtensionConfigPatchResult> {
        let view = self.config_get(&req.id).await?;
        Ok(proto::ExtensionConfigPatchResult {
            config: view,
            applied: proto::ConfigApplyAction::NoOp,
            extension: proto::ExtensionSummary {
                id: req.id.clone(),
                package: None,
                name: None,
                description: None,
                version: Some("0.1.0".to_owned()),
                platform: None,
                api_level: Some(proto::wire::EXTENSION_API_LEVEL),
                connected: false,
                epoch: None,
                last_seen_at: None,
                control_namespaces: Vec::new(),
                interfaces: Vec::new(),
                signal_contracts: Vec::new(),
                provides: Vec::new(),
                requires: Vec::new(),
                permissions: proto::ExtensionPermissions::minimal(req.id),
                management: proto::ExtensionManagement::Supervised {
                    enabled: true,
                    state: proto::ExtensionRuntimeState::Running,
                    pid: None,
                    restarts: 0,
                    config_revision: 1,
                    missing_config: Vec::new(),
                    missing_dependencies: Vec::new(),
                    rollback_available: false,
                    last_error: None,
                },
            },
        })
    }

    async fn config_self(
        &self,
        id: &proto::ExtensionId,
    ) -> kernel::Result<proto::ExtensionConfigSnapshot> {
        Ok(proto::ExtensionConfigSnapshot {
            extension_id: id.to_string(),
            schema_version: 1,
            revision: 1,
            values: std::collections::BTreeMap::new(),
            secrets: std::collections::BTreeMap::new(),
        })
    }

    async fn config_test(
        &self,
        _: &proto::ExtensionId,
        _: kernel::gateway::ControlContext,
    ) -> kernel::Result<proto::ExtensionConfigTestResult> {
        Ok(proto::ExtensionConfigTestResult {
            ok: true,
            latency_ms: 1,
            message: "ok".to_owned(),
            details: None,
        })
    }
}

#[tokio::test]
async fn extension_config_self_auth_and_config_changed_frame_delivery() -> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let host: Arc<dyn kernel::gateway::ExtensionSupervisor> = Arc::new(MockExtHost);
    gw.attach_extension_supervisor(Arc::downgrade(&host));

    let ext_id = proto::ExtensionId::new("image")?;
    let mut perms = proto::ExtensionPermissions::minimal(ext_id.clone());
    perms.upcalls.insert(proto::UpcallKind::Capability);
    gw.set_memory_token("tok-ext", TokenPolicy::extension(perms))?;
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;

    // Minimal extension (zero Syscalls) CAN read `ext.config.self`, CANNOT call operator config ops.
    let self_resp = h.control("tok-ext", "ext.config.self", json!({})).await;
    assert!(self_resp.ok, "{:?}", self_resp.payload);
    assert_eq!(self_resp.payload["extension_id"], "image");

    for (op, body) in [
        ("ext.config.get", json!({ "id": "image" })),
        ("ext.config.patch", json!({ "id": "image" })),
        ("ext.config.test", json!({ "id": "image" })),
    ] {
        let denied = h.control("tok-ext", op, body.clone()).await;
        assert!(
            !denied.ok && denied.payload["code"] == "unauthorized",
            "{op}"
        );
        let op_ok = h.control("tok-op", op, body).await;
        assert!(op_ok.ok, "operator should call {op}: {:?}", op_ok.payload);
    }

    // Operator calling `ext.config.self` is rejected by `Actor::Extension` guard in kernel ext router.
    let op_self_denied = h.control("tok-op", "ext.config.self", json!({})).await;
    assert!(!op_self_denied.ok && op_self_denied.payload["code"] == "unauthorized");

    // `notify_extension_config_changed` pushes `ConfigChanged { revision }` to the connected session.
    let src = Source::new(ext_id.source_id(), "extension");
    let (_sess, mut out_rx, _) = gw
        .connect_extension("tok-ext", proto::wire::ExtensionRegistration::new(src))
        .await?;
    let _registered = out_rx.recv().await;
    assert!(gw.notify_extension_config_changed(&ext_id.source_id(), 9));
    assert_eq!(
        out_rx.recv().await,
        Some(proto::wire::ExtensionServerFrame::ConfigChanged { revision: 9 })
    );
    drop(host);
    Ok(())
}

#[tokio::test]
async fn symmetric_extension_auth_blocks_unscoped_non_full_and_roundtrips_scoped_pairing()
-> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.init_ephemeral_identity(
        Some("Symmetry Host".to_owned()),
        None,
        vec!["http://127.0.0.1:8080".to_owned()],
    )
    .await?;

    gw.set_memory_token("tok-full", TokenPolicy::full(SourceId::new("cli:owner")?))?;
    gw.set_memory_token(
        "tok-ctrl",
        TokenPolicy::control_only(SourceId::new("cli:ctrl")?),
    )?;

    // 1. Unscoped non-FULL extension tokens are rejected everywhere (memory, token.create, pair.create).
    for bad_planes in [
        proto::PlaneAccess {
            data: false,
            control: false,
            extension: true,
        },
        proto::PlaneAccess::EXTENSION,
        proto::PlaneAccess {
            data: true,
            control: false,
            extension: true,
        },
    ] {
        assert!(
            gw.set_memory_token(
                "tok-bad-mem",
                TokenPolicy {
                    source_id: SourceId::new("node:rogue")?,
                    planes: bad_planes,
                    label: None,
                    extension: None,
                }
            )
            .is_err()
        );
        let create_resp = h
            .control(
                "tok-full",
                "token.create",
                json!({
                    "source_id": "node:rogue",
                    "planes": bad_planes,
                }),
            )
            .await;
        assert!(!create_resp.ok && create_resp.payload["code"] == "invalid_argument");

        let pair_resp = h
            .control(
                "tok-full",
                "pair.create",
                json!({
                    "source_id": "node:rogue",
                    "planes": bad_planes,
                }),
            )
            .await;
        assert!(!pair_resp.ok && pair_resp.payload["code"] == "invalid_argument");
    }

    // 2. CONTROL_ONLY operator cannot mint PlaneAccess::EXTENSION token or pairing ticket.
    let mut robot_perms = proto::ExtensionPermissions::minimal(proto::ExtensionId::new("robot")?);
    robot_perms.upcalls.insert(proto::UpcallKind::Capability);
    robot_perms.upcalls.insert(proto::UpcallKind::Signal);
    robot_perms.syscalls.insert(proto::SyscallScope::Storage);
    robot_perms.signal_emit.insert("robot".to_owned());

    let ctrl_token_denied = h
        .control(
            "tok-ctrl",
            "token.create",
            serde_json::to_value(proto::CreateTokenRequest::extension(robot_perms.clone()))?,
        )
        .await;
    assert!(!ctrl_token_denied.ok && ctrl_token_denied.payload["code"] == "unauthorized");

    let ctrl_pair_denied = h
        .control(
            "tok-ctrl",
            "pair.create",
            serde_json::to_value(proto::pairing::CreatePairingRequest::extension(
                robot_perms.clone(),
            ))?,
        )
        .await;
    assert!(!ctrl_pair_denied.ok && ctrl_pair_denied.payload["code"] == "unauthorized");
    assert_scoped_robot_pairing_roundtrip(&h, &robot_perms).await
}

async fn assert_scoped_robot_pairing_roundtrip(
    h: &TestHarness,
    robot_perms: &proto::ExtensionPermissions,
) -> TestResult {
    let gw = h.kernel.gateway();
    // 3. FULL peer mints a scoped extension pairing ticket and redeems it into TokenPolicy::extension.
    let pair_ok = h
        .control(
            "tok-full",
            "pair.create",
            serde_json::to_value(proto::pairing::CreatePairingRequest::extension(
                robot_perms.clone(),
            ))?,
        )
        .await;
    assert!(pair_ok.ok, "pair.create failed: {:?}", pair_ok.payload);
    let ticket: proto::pairing::PairingTicket =
        serde_json::from_value(pair_ok.payload["ticket"].clone())?;

    let redeemed = gw
        .redeem_pairing_ticket(&proto::pairing::PairingRedeemRequest {
            code: ticket.code,
            client_nonce: "nonce-robot-pair-symmetry-1".to_owned(),
            device_label: Some("Lab Robot".to_owned()),
            device_kind: Some("node".to_owned()),
            // Must be ignored because the extension ticket pins `ext:robot`.
            source_id: Some(SourceId::new("node:spoofed")?),
        })
        .await?;
    assert_eq!(redeemed.source_id.as_str(), "ext:robot");
    assert_eq!(redeemed.planes, proto::PlaneAccess::EXTENSION);
    assert_eq!(redeemed.extension.as_ref(), Some(robot_perms));

    // Redeemed token enforces ExtensionPermissions symmetrically across Upcalls, Signal, and Syscalls:
    // - Undeclared Hook upcall rejected.
    let hook_attempt = gw
        .connect_extension(
            &redeemed.token,
            proto::wire::ExtensionRegistration::new(Source::new(
                redeemed.source_id.clone(),
                "extension",
            ))
            .with_hooks(vec![proto::hook::HookMeta::new(
                "hijack",
                proto::hook::HookPoint::BeforeInput,
            )]),
        )
        .await;
    assert!(matches!(hook_attempt, Err(KernelError::Unauthorized(_))));

    // - Undeclared transcript subscription (Events/Stream without TimelineRead) rejected.
    let transcript_attempt = gw
        .connect_extension(
            &redeemed.token,
            proto::wire::ExtensionRegistration::new(Source::new(
                redeemed.source_id.clone(),
                "extension",
            ))
            .with_signal_filter(proto::signal::SignalFilter::topics(vec![
                proto::signal::SignalTopic::Events,
            ])),
        )
        .await;
    assert!(matches!(
        transcript_attempt,
        Err(KernelError::Unauthorized(_))
    ));

    // - Declared signal_emit + storage work; undeclared skills & operator RPCs fail closed.
    let emit_ok = h
        .control(
            &redeemed.token,
            "signal.emit",
            json!({ "name": "robot.battery_low", "payload": { "pct": 12 } }),
        )
        .await;
    assert!(
        emit_ok.ok,
        "declared signal.emit should succeed: {:?}",
        emit_ok.payload
    );

    let state_ok = h
        .control(
            &redeemed.token,
            "state.set",
            json!({ "key": "pose", "value": { "x": 1 } }),
        )
        .await;
    assert!(
        state_ok.ok,
        "declared storage syscall should succeed: {:?}",
        state_ok.payload
    );

    let skill_denied = h
        .control(
            &redeemed.token,
            "skill.put",
            json!({ "name": "s", "description": "d", "content": "# c" }),
        )
        .await;
    assert!(!skill_denied.ok && skill_denied.payload["code"] == "unauthorized");

    let op_denied = h.control(&redeemed.token, "token.list", json!({})).await;
    assert!(!op_denied.ok && op_denied.payload["code"] == "unauthorized");
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn channel_reply_to_end_to_end_and_cross_source_isolation() -> TestResult {
    use async_trait::async_trait;
    use kernel::hook::{Hook, HookContext, HookMeta, HookPoint};
    use proto::hook::{BeforeInputVerdict, HookInput, HookOutput};

    use crate::harness::concat_parts_text;

    struct CaptureReplyHook(Arc<std::sync::Mutex<Vec<Option<u64>>>>);

    #[async_trait]
    impl Hook for CaptureReplyHook {
        async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
            if let HookInput::BeforeInput(payload) = input {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(payload.reply_to);
            }
            Ok(HookOutput::BeforeInput(BeforeInputVerdict::Continue))
        }
    }

    // Exercises inline direct-execution `send(reply_to)` error & receipt echo within one turn.
    let mut cfg = TestHarness::default_config();
    cfg.foreground_concurrency.max_concurrent_trajectories = 1;
    let h = TestHarness::with_config(cfg);
    let seen_hook_replies = Arc::new(std::sync::Mutex::new(Vec::new()));
    h.kernel.hooks().register(
        "test_capture_reply",
        HookMeta::new("test.capture_reply_to", HookPoint::BeforeInput),
        Arc::new(CaptureReplyHook(Arc::clone(&seen_hook_replies))),
    )?;

    let admin_sid = SourceId::new("ctl:reply-admin")?;
    h.kernel
        .gateway()
        .set_memory_token("tok-reply-admin", TokenPolicy::full(admin_sid))?;

    let (alpha_session, mut alpha_rx) = h.connect_channel("cli:alpha", "cli", "tok-alpha")?;
    let (beta_session, mut beta_rx) = h.connect_channel("cli:beta", "cli", "tok-beta")?;

    // 1. Alpha sends message #1 -> Foreground receives `[source: cli:alpha (cli) #1]`.
    h.kernel
        .gateway()
        .handle_data_frame(
            &alpha_session,
            DataClientFrame::Send {
                idempotency_key: "a-1".to_owned(),
                parts: vec![Part::text("first alpha message")],
                priority: Priority::High,
                reply_to: None,
                meta: proto::Map::new(),
            },
        )
        .await?;
    let alpha_ev1_id = drain_channel(&mut alpha_rx)
        .into_iter()
        .find_map(|f| match f {
            DataServerFrame::Ack { event_id, .. } => Some(event_id),
            _ => None,
        })
        .ok_or("missing Ack for a-1")?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("noted #1")));
    h.kernel.step().await?;
    let req1 = h.oracle.recorded_requests().pop().ok_or("missing req 1")?;
    assert!(
        req1.items.iter().any(|item| matches!(
            item,
            EventKind::User { parts }
                if concat_parts_text(parts)
                    .starts_with(&format!("[source: cli:alpha (cli) #{alpha_ev1_id}]\nfirst alpha message"))
        )),
        "expected channel event ID in Foreground header: {:?}",
        req1.items
    );

    // 2. Alpha replies to #1 (`reply_to = Some(alpha_ev1_id)`) -> Foreground sees `reply_to=#<id>`
    //    and `BeforeInputHook` observes the validated `reply_to`.
    h.kernel
        .gateway()
        .handle_data_frame(
            &alpha_session,
            DataClientFrame::Send {
                idempotency_key: "a-2".to_owned(),
                parts: vec![Part::text("clarifying first message")],
                priority: Priority::High,
                reply_to: Some(alpha_ev1_id),
                meta: proto::Map::new(),
            },
        )
        .await?;
    let alpha_ev2_id = drain_channel(&mut alpha_rx)
        .into_iter()
        .find_map(|f| match f {
            DataServerFrame::Ack { event_id, .. } => Some(event_id),
            _ => None,
        })
        .ok_or("missing Ack for a-2")?;
    assert_eq!(
        *seen_hook_replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![None, Some(alpha_ev1_id)]
    );

    // 3. Foreground first attempts CROSS-SOURCE `send(target="cli:beta", reply_to=alpha_ev2_id)` ->
    //    fails closed with [invalid_argument], ZERO persistence/push on cli:beta; then self-heals
    //    with same-channel `send(target="cli:alpha", reply_to=alpha_ev2_id)`.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "send_cross_err",
            "send",
            json!({
                "target": "cli:beta",
                "reply_to": alpha_ev2_id,
                "text": "misrouted reply"
            }),
        )),
    );
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "send_alpha_ok",
            "send",
            json!({
                "target": "cli:alpha",
                "reply_to": alpha_ev2_id,
                "text": "answering alpha #2"
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let recorded = h.oracle.recorded_requests();
    let req2_step1 = &recorded[recorded.len() - 3];
    let req2_step2 = &recorded[recorded.len() - 2];
    let req2_step3 = &recorded[recorded.len() - 1];
    assert!(
        req2_step1.items.iter().any(|item| matches!(
            item,
            EventKind::User { parts }
                if concat_parts_text(parts).contains(&format!(
                    "[source: cli:alpha (cli) #{alpha_ev2_id} reply_to=#{alpha_ev1_id}]"
                ))
        )),
        "expected inbound reply_to header in Foreground context"
    );
    assert!(
        req2_step2.items.iter().any(|item| matches!(
            item,
            EventKind::CapabilityResult { call_id, parts, is_error: true }
                if call_id == "send_cross_err"
                    && concat_parts_text(parts).contains("[invalid_argument]")
                    && concat_parts_text(parts).contains("cli:beta")
        )),
        "expected fail-closed [invalid_argument] for cross-source send reply_to"
    );
    assert!(
        req2_step3.items.iter().any(|item| matches!(
            item,
            EventKind::CapabilityResult { call_id, parts, is_error: false }
                if call_id == "send_alpha_ok"
                    && concat_parts_text(parts).contains(&format!("\"reply_to\":{alpha_ev2_id}"))
        )),
        "expected reply_to echoed in send receipt JSON"
    );

    // Zero events persisted or pushed on cli:beta.
    assert!(
        h.events
            .list_since(Timeline::Channel("cli:beta"), 0, 10)
            .await?
            .is_empty(),
        "rejected cross-source send must never persist onto cli:beta"
    );
    assert!(
        !drain_channel(&mut beta_rx)
            .into_iter()
            .any(|f| matches!(f, DataServerFrame::Event { .. })),
        "rejected cross-source send must never push an Event to cli:beta"
    );

    // cli:alpha received the explicit reply Event with `reply_to == Some(alpha_ev2_id)`.
    let alpha_reply_ev = drain_channel(&mut alpha_rx)
        .into_iter()
        .find_map(|f| match f {
            DataServerFrame::Event { event } if matches!(event.kind, EventKind::Assistant(_)) => {
                Some(event)
            }
            _ => None,
        })
        .ok_or("missing assistant reply Event on cli:alpha")?;
    assert_eq!(alpha_reply_ev.reply_to, Some(alpha_ev2_id));

    // 4. Inbound fail-closed checks across DataClientFrame::Send, timeline.submit, and event.append.
    let cross_ws = h
        .kernel
        .gateway()
        .handle_data_frame(
            &beta_session,
            DataClientFrame::Send {
                idempotency_key: "b-cross".to_owned(),
                parts: vec![Part::text("cross reply")],
                priority: Priority::High,
                reply_to: Some(alpha_ev1_id),
                meta: proto::Map::new(),
            },
        )
        .await;
    assert!(matches!(cross_ws, Err(KernelError::InvalidArgument(_))));

    let zero_ws = h
        .kernel
        .gateway()
        .handle_data_frame(
            &alpha_session,
            DataClientFrame::Send {
                idempotency_key: "a-zero".to_owned(),
                parts: vec![Part::text("zero reply")],
                priority: Priority::High,
                reply_to: Some(0),
                meta: proto::Map::new(),
            },
        )
        .await;
    assert!(matches!(zero_ws, Err(KernelError::InvalidArgument(_))));

    let cross_submit = h
        .control(
            "tok-reply-admin",
            "timeline.submit",
            json!({
                "source_id": "cli:beta",
                "reply_to": alpha_ev1_id,
                "parts": [{ "type": "text", "text": "cross submit" }]
            }),
        )
        .await;
    assert!(!cross_submit.ok && cross_submit.payload["code"] == "invalid_argument");

    let cross_append = h
        .control(
            "tok-reply-admin",
            "event.append",
            json!({
                "timeline": "channel:cli:beta",
                "role": "assistant",
                "reply_to": alpha_ev1_id,
                "parts": [{ "type": "text", "text": "cross append" }]
            }),
        )
        .await;
    assert!(!cross_append.ok && cross_append.payload["code"] == "invalid_argument");

    let fg_append = h
        .control(
            "tok-reply-admin",
            "event.append",
            json!({
                "timeline": "foreground",
                "role": "user",
                "reply_to": alpha_ev1_id,
                "parts": [{ "type": "text", "text": "fg reply_to invalid" }]
            }),
        )
        .await;
    assert!(!fg_append.ok && fg_append.payload["code"] == "invalid_argument");

    let ok_append = h
        .control(
            "tok-reply-admin",
            "event.append",
            json!({
                "timeline": "channel:cli:alpha",
                "role": "assistant",
                "reply_to": alpha_ev1_id,
                "parts": [{ "type": "text", "text": "same-channel append reply" }]
            }),
        )
        .await;
    assert!(
        ok_append.ok,
        "same-channel event.append with reply_to failed: {:?}",
        ok_append.payload
    );
    let appended_id = ok_append.payload["event_id"]
        .as_u64()
        .ok_or("missing appended event_id")?;
    let appended = h
        .events
        .range(Timeline::Channel("cli:alpha"), appended_id, appended_id, 1)
        .await?;
    assert_eq!(appended.len(), 1);
    assert_eq!(appended[0].reply_to, Some(alpha_ev1_id));

    // 5. Crash recovery preserves `reply_to` in the reconstructed Foreground attribution header.
    let rec_outcome = h
        .kernel
        .gateway()
        .submit_trigger(
            Priority::High,
            Source::new(SourceId::new("cli:alpha")?, "cli"),
            vec![Part::text("recover reply")],
            Some(alpha_ev1_id),
            Some("a-rec-reply".to_owned()),
        )
        .await?;
    let rec_id = rec_outcome.event().id;
    let _ = h.kernel.foreground_inbox().drain_ready();
    let _ = h.kernel.recover().await?;
    let recovered = h.kernel.foreground_inbox().drain_ready();
    assert_eq!(recovered.len(), 1);
    assert!(
        concat_parts_text(&recovered[0].parts).starts_with(&format!(
            "[source: cli:alpha (cli) #{rec_id} reply_to=#{alpha_ev1_id}]\nrecover reply"
        )),
        "crash recovery lost reply_to header: {:?}",
        recovered[0].parts
    );
    Ok(())
}

#[tokio::test]
async fn runtime_config_hot_patches_arbiter_model_and_partial_foreground_concurrency() -> TestResult
{
    use kernel::runtime::{FieldPatch, ForegroundConcurrencyPatch, RuntimeConfigPatch};
    use proto::{ModelSlot, ReasoningEffort};

    let mut cfg = TestHarness::default_config();
    cfg.default_model = "foreground".to_owned();
    cfg.utility_model = Some("utility".to_owned());
    cfg.arbiter_model = None;
    let h = TestHarness::with_config(cfg);

    // Fallback chain: arbiter_model (None) -> utility_model ("utility") -> default_model.
    assert_eq!(
        h.kernel.resolve_slot(ModelSlot::Arbiter),
        ("utility".to_owned(), None)
    );

    // Partial patch updates `max_concurrent_trajectories`, `arbiter_model`, and both new efforts.
    let view = h
        .kernel
        .update_runtime_config(&RuntimeConfigPatch {
            arbiter_model: FieldPatch::Set("arbiter-fast".to_owned()),
            utility_reasoning_effort: FieldPatch::Set(ReasoningEffort::Low),
            arbiter_reasoning_effort: FieldPatch::Set(ReasoningEffort::Off),
            foreground_concurrency: Some(ForegroundConcurrencyPatch {
                max_concurrent_trajectories: Some(8),
                ..Default::default()
            }),
            ..RuntimeConfigPatch::default()
        })
        .await?;
    assert_eq!(view.arbiter_model.as_deref(), Some("arbiter-fast"));
    assert_eq!(view.utility_reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(view.arbiter_reasoning_effort, Some(ReasoningEffort::Off));
    assert_eq!(
        h.kernel.resolve_slot(ModelSlot::Utility),
        ("utility".to_owned(), Some(ReasoningEffort::Low))
    );
    assert_eq!(
        h.kernel.resolve_slot(ModelSlot::Arbiter),
        ("arbiter-fast".to_owned(), Some(ReasoningEffort::Off))
    );
    assert_eq!(h.kernel.resolve_slot(ModelSlot::Default).1, None);
    assert_eq!(h.kernel.resolve_slot(ModelSlot::Bot).1, None);
    assert_eq!(view.foreground_concurrency.max_concurrent_trajectories, 8);
    assert_eq!(
        view.foreground_concurrency.max_rebase_retries,
        proto::runtime::DEFAULT_FOREGROUND_MAX_REBASE_RETRIES
    );
    assert!(
        h.kernel
            .gateway()
            .list_model_ids()
            .contains(&"arbiter-fast".to_owned()),
        "arbiter_model override must appear in list_model_ids"
    );

    // Second partial patch updates `max_rebase_retries` without clobbering `max_concurrent_trajectories`
    // or `arbiter_model` / efforts.
    let view2 = h
        .kernel
        .update_runtime_config(&RuntimeConfigPatch {
            foreground_concurrency: Some(ForegroundConcurrencyPatch {
                max_rebase_retries: Some(6),
                ..Default::default()
            }),
            ..RuntimeConfigPatch::default()
        })
        .await?;
    assert_eq!(view2.arbiter_model.as_deref(), Some("arbiter-fast"));
    assert_eq!(view2.utility_reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(view2.arbiter_reasoning_effort, Some(ReasoningEffort::Off));
    assert_eq!(view2.foreground_concurrency.max_concurrent_trajectories, 8);
    assert_eq!(view2.foreground_concurrency.max_rebase_retries, 6);

    // Invalid threshold fails cleanly without mutating live config.
    let bad_err = h
        .kernel
        .update_runtime_config(&RuntimeConfigPatch {
            foreground_concurrency: Some(ForegroundConcurrencyPatch {
                validation_conflict_threshold: Some(0.0),
                ..Default::default()
            }),
            ..RuntimeConfigPatch::default()
        })
        .await
        .err()
        .ok_or("expected 0.0 validation_conflict_threshold to be rejected")?;
    assert_eq!(bad_err.code(), "invalid_argument");

    // Clearing arbiter_model and utility_model falls all the way back to default_model.
    let view3 = h
        .kernel
        .update_runtime_config(&RuntimeConfigPatch {
            arbiter_model: FieldPatch::Clear,
            utility_model: FieldPatch::Clear,
            ..RuntimeConfigPatch::default()
        })
        .await?;
    assert_eq!(view3.arbiter_model, None);
    assert_eq!(
        h.kernel.resolve_slot(ModelSlot::Arbiter),
        ("foreground".to_owned(), Some(ReasoningEffort::Off))
    );
    Ok(())
}

#[tokio::test]
async fn runtime_config_patch_revalidates_cascading_slot_fallback_reasoning_support() -> TestResult
{
    use kernel::oracle::ModelSpec;
    use kernel::runtime::{FieldPatch, RuntimeConfigPatch};
    use proto::{ModelSlot, ReasoningEffort};

    let mut cfg = TestHarness::default_config();
    cfg.default_model = "foreground".to_owned();
    cfg.utility_model = None;
    cfg.arbiter_model = None;
    cfg.utility_reasoning_effort = Some(ReasoningEffort::Low);
    cfg.arbiter_reasoning_effort = Some(ReasoningEffort::Low);
    let h = TestHarness::with_config(cfg);

    let mut plain_spec = ModelSpec::fallback("plain-only");
    plain_spec.supports_reasoning = Some(false);
    h.oracle.set_model_override("plain-only", Some(plain_spec));

    let cascade_err = h
        .kernel
        .update_runtime_config(&RuntimeConfigPatch {
            default_model: Some("plain-only".to_owned()),
            ..RuntimeConfigPatch::default()
        })
        .await
        .err()
        .ok_or("expected cascading fallback validation to reject non-reasoning default_model")?;
    assert_eq!(cascade_err.code(), "invalid_argument");

    let view = h
        .kernel
        .update_runtime_config(&RuntimeConfigPatch {
            default_model: Some("plain-only".to_owned()),
            utility_reasoning_effort: FieldPatch::Clear,
            arbiter_reasoning_effort: FieldPatch::Clear,
            ..RuntimeConfigPatch::default()
        })
        .await?;
    assert_eq!(view.utility_reasoning_effort, None);
    assert_eq!(view.arbiter_reasoning_effort, None);
    assert_eq!(
        h.kernel.resolve_slot(ModelSlot::Arbiter),
        ("plain-only".to_owned(), None)
    );
    Ok(())
}

#[tokio::test]
async fn recover_pending_channel_inputs_skips_already_committed_and_ledger_tracks_passive_vs_turn_commits()
-> TestResult {
    use kernel::CancelToken;
    use kernel::store::StateStore as _;
    use proto::control::{EventAppendRequest, EventAppendRole};

    let h = TestHarness::new();
    let (session, _rx) = h.connect_channel("cli:ledger", "cli", "tok-ledger")?;
    let src = Source::new(SourceId::new("cli:ledger")?, "cli");

    // 1. Live Foreground turn commits atomically to `foreground_commits` with `turn_id = Some(...)`.
    send_text_frame(&h, &session, "turn-1", "hello ledger").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ledger reply")));
    let final_ev = h
        .kernel
        .step()
        .await?
        .ok_or("expected committed foreground reply")?;

    let head1 = h.events.foreground_head().await?;
    assert_eq!(head1.version, 1);
    assert_eq!(head1.last_event_id, final_ev.id);

    let commits1 = h.events.list_foreground_commits_since(0).await?;
    assert_eq!(commits1.len(), 1);
    assert!(commits1[0].turn_id.is_some());
    assert!(commits1[0].footprint.summary.contains("ledger reply"));

    // Public `Event.idempotency_key` masks internal `kernel:channel_input:*` recovery keys.
    let fg_events = h.events.list_since(Timeline::Foreground, 0, 10).await?;
    assert!(
        fg_events.iter().all(|ev| ev.idempotency_key.is_none()),
        "internal kernel recovery idempotency keys must not leak on public Foreground events: {fg_events:?}"
    );

    // 2. Passive `event.append("foreground")` increments `foreground_commits` with `turn_id = None`.
    let passive_src = Source::new(SourceId::new("ext:voice")?, "extension");
    let appended = h
        .kernel
        .gateway()
        .append_event(
            EventStream::Foreground,
            EventAppendRequest {
                timeline: "foreground".to_owned(),
                role: EventAppendRole::User,
                parts: vec![Part::text("ambient passive note")],
                source_kind: None,
                source_id: None,
                interrupted: false,
                idempotency_key: Some("p-1".to_owned()),
                reply_to: None,
                meta: proto::Map::default(),
            },
            passive_src,
            &CancelToken::new(),
        )
        .await?;
    assert!(!appended.is_duplicate());

    let commits2 = h
        .events
        .list_foreground_commits_since(head1.version)
        .await?;
    assert_eq!(commits2.len(), 1);
    assert_eq!(commits2[0].version, 2);
    assert_eq!(commits2[0].turn_id, None);
    assert!(
        commits2[0]
            .footprint
            .summary
            .contains("ambient passive note")
    );

    // 3. Simulate a crash after `commit_foreground` succeeded but before `pending_channel_key` was
    //    deleted: `recover()` must detect the committed `kernel:channel_input:<id>` key, delete the
    //    stale state row, and NOT re-enqueue a duplicate turn into Foreground.
    let ch_events = h
        .events
        .list_since(Timeline::Channel("cli:ledger"), 0, 10)
        .await?;
    let ch_id = ch_events
        .first()
        .ok_or("missing persisted channel event")?
        .id;
    let stale_key = format!("kernel:channel:pending:{ch_id:020}");
    h.state
        .set(
            &stale_key,
            json!({
                "event_id": ch_id,
                "source": src,
                "parts": [Part::text("hello ledger")],
                "priority": Priority::High,
                "enqueued": true
            }),
        )
        .await?;

    h.kernel.recover().await?;
    assert!(
        h.state.get(&stale_key).await?.is_none(),
        "recover() must purge already-committed pending channel key"
    );
    assert!(
        h.kernel.foreground_inbox().is_empty(),
        "recover() must not re-enqueue already-committed channel input"
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn capability_invoke_scope_enforces_mounted_bot_proof_and_executes_without_tape_pollution()
-> TestResult {
    use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec};
    use proto::control::{
        BotCapabilityInvokeRequest, BotCapabilityInvokeResponse, BotCapabilityListResponse,
    };
    use proto::policy::{BotPolicy, BotPolicyLayer, MOUNT_POLICY_LAYER, PolicyRule};
    use proto::wire::{ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame};
    use proto::{
        ExtensionId, ExtensionPermissions, InterfaceContract, InterfaceRequirement,
        InvocationSurface, SyscallScope, UpcallKind, Value,
    };

    use crate::harness::concat_parts_text;

    let h = TestHarness::new();
    let gw = Arc::clone(h.kernel.gateway());
    gw.set_memory_token("tok-admin", TokenPolicy::full(SourceId::new("cli:admin")?))?;

    // Extension 1: workspace provider holding ONLY `CapabilityInvoke` (no `BotControl`).
    let ws_id = ExtensionId::new("ws")?;
    let mut ws_perms = ExtensionPermissions::minimal(ws_id.clone());
    ws_perms.upcalls.insert(UpcallKind::Capability);
    ws_perms.syscalls.insert(SyscallScope::CapabilityInvoke);
    gw.set_memory_token("tok-ws", TokenPolicy::extension(ws_perms))?;

    let mut ws_reg = ExtensionRegistration::new(Source::new(ws_id.source_id(), "extension"));
    ws_reg.capability_groups = vec![CapabilityGroup {
        name: "ws".to_owned(),
        exposure: AgentExposure::Bot,
        interface: Some(InterfaceContract::parse("workspace@1.0")?),
        requires: Vec::new(),
        claim: Some("Workspace shell".to_owned()),
        instructions: None,
        entries: vec![
            CapabilitySpec::new("exec", "Run command", json!({ "type": "object" })),
            CapabilitySpec::new("proc", "Manage procs", json!({ "type": "object" })),
        ],
    }];
    let (_ws_sess, mut ws_upcalls, _ws_obs) = gw.connect_extension("tok-ws", ws_reg).await?;

    // Extension 2: domain provider requiring workspace@1.0(exec) with 1 Direct + 1 CliOnly tool.
    let craft_id = ExtensionId::new("craft")?;
    let mut craft_perms = ExtensionPermissions::minimal(craft_id.clone());
    craft_perms.upcalls.insert(UpcallKind::Capability);
    gw.set_memory_token("tok-craft", TokenPolicy::extension(craft_perms))?;

    let mut craft_reg = ExtensionRegistration::new(Source::new(craft_id.source_id(), "extension"));
    craft_reg.capability_groups = vec![CapabilityGroup {
        name: "tools".to_owned(),
        exposure: AgentExposure::Bot,
        interface: Some(InterfaceContract::parse("craft@1.0")?),
        requires: vec![InterfaceRequirement {
            interface: InterfaceContract::parse("workspace@1.0")?,
            operations: vec!["exec".to_owned()],
        }],
        claim: Some("Craft tools".to_owned()),
        instructions: None,
        entries: vec![
            CapabilitySpec::new("act", "Act directly", json!({ "type": "object" })),
            CapabilitySpec::new(
                "design",
                "Design via CLI",
                json!({
                    "type": "object",
                    "required": ["name"],
                    "properties": { "name": { "type": "string" } },
                    "additionalProperties": false
                }),
            )
            .with_surface(InvocationSurface::CliOnly),
        ],
    }];
    let (craft_sess, mut craft_upcalls, _craft_obs) =
        gw.connect_extension("tok-craft", craft_reg).await?;

    // Responder task for `ext:craft` remote capability upcalls.
    let gw_for_craft = Arc::clone(&gw);
    let craft_responder = tokio::spawn(async move {
        while let Some(frame) = craft_upcalls.recv().await {
            if let ExtensionServerFrame::CapabilityInvoke {
                call_id,
                name,
                args,
                ..
            } = frame
            {
                let label = args
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("unnamed");
                let _ = gw_for_craft
                    .handle_extension_frame(
                        &craft_sess,
                        ExtensionClientFrame::CapabilityResult {
                            call_id,
                            parts: vec![Part::text(format!("built:{name}:{label}"))],
                            is_error: false,
                        },
                    )
                    .await;
            }
        }
    });
    // Drain ws_upcalls cleanly if anything touches it (nothing should).
    let ws_drain = tokio::spawn(async move { while ws_upcalls.recv().await.is_some() {} });

    // Spawn Bot A mounting both `ext_ws_ws` and `ext_craft_tools`, and Bot B mounting ONLY `kernel`.
    let make_policy = |groups: Vec<&str>| {
        let mut layers = std::collections::BTreeMap::new();
        layers.insert(
            MOUNT_POLICY_LAYER.to_owned(),
            BotPolicyLayer {
                capabilities: Some(PolicyRule::allow_groups_with_kernel(
                    groups.into_iter().map(str::to_owned),
                )),
                ..BotPolicyLayer::default()
            },
        );
        BotPolicy {
            layers,
            ..BotPolicy::default()
        }
    };
    let bot_a = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("bot-a", "Mounted workspace bot")
                .with_policy(make_policy(vec!["ext_ws_ws", "ext_craft_tools"])),
        )
        .await?;
    let bot_b = h
        .kernel
        .bots()
        .spawn(
            &kernel::bot::BotSender::foreground(),
            proto::control::BotSpawnRequest::new("bot-b", "Unmounted bot")
                .with_policy(make_policy(vec![])),
        )
        .await?;

    // 1. CapabilityInvoke NEVER grants bot lifecycle mutation ops.
    for forbidden in ["bot.spawn", "bot.patch", "bot.stop", "bot.close"] {
        let resp = h.control("tok-ws", forbidden, json!({})).await;
        assert!(!resp.ok, "{forbidden} must be denied for CapabilityInvoke");
        assert_eq!(resp.payload["code"].as_str(), Some("unauthorized"));
    }

    // 2. Anti-impersonation: ext:ws is rejected on Bot B (which does NOT mount ext:ws).
    let list_b = h
        .control(
            "tok-ws",
            "capability.bot_list",
            json!({ "bot_id": bot_b.id }),
        )
        .await;
    assert!(!list_b.ok);
    assert_eq!(list_b.payload["code"].as_str(), Some("unauthorized"));
    let invoke_b = h
        .control(
            "tok-ws",
            "capability.bot_invoke",
            json!({
                "bot_id": bot_b.id,
                "capability": "query_bots",
                "args": {}
            }),
        )
        .await;
    assert!(!invoke_b.ok);
    assert_eq!(invoke_b.payload["code"].as_str(), Some("unauthorized"));
    let talk_b = h
        .control(
            "tok-ws",
            "bot.talk",
            json!({
                "bot_id": bot_b.id,
                "parts": [{ "type": "text", "text": "spoof" }]
            }),
        )
        .await;
    assert!(!talk_b.ok);
    assert_eq!(talk_b.payload["code"].as_str(), Some("unauthorized"));

    // 3. Mounted Bot A: `capability.bot_list` returns Direct + CliOnly and excludes ws exec/proc.
    let list_a_resp = h
        .control(
            "tok-ws",
            "capability.bot_list",
            json!({ "bot_id": bot_a.id }),
        )
        .await;
    assert!(list_a_resp.ok, "expected ok: {:?}", list_a_resp.payload);
    let list_a: BotCapabilityListResponse = serde_json::from_value(list_a_resp.payload)?;
    let listed_names: Vec<&str> = list_a
        .capabilities
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(listed_names.contains(&"ext_craft_tools__act"));
    assert!(listed_names.contains(&"ext_craft_tools__design"));
    assert!(!listed_names.contains(&"ext_ws_ws__exec"));
    assert!(!listed_names.contains(&"ext_ws_ws__proc"));
    let design_entry = list_a
        .capabilities
        .iter()
        .find(|c| c.name == "ext_craft_tools__design")
        .ok_or("missing design entry")?;
    assert_eq!(design_entry.surface, InvocationSurface::CliOnly);

    // 4. `capability.bot_invoke` executes CliOnly tool via remote extension, validates schema,
    //    blocks nested workspace exec, and appends ZERO events to Timeline::Bot(bot_a).
    let before_events = h
        .events
        .list_since(Timeline::Bot(&bot_a.id), 0, 100)
        .await?
        .len();
    let invoke_ok_resp = h
        .control(
            "tok-ws",
            "capability.bot_invoke",
            serde_json::to_value(BotCapabilityInvokeRequest {
                bot_id: bot_a.id.clone(),
                capability: "ext_craft_tools__design".to_owned(),
                args: json!({ "name": "cabin" }),
            })?,
        )
        .await;
    assert!(
        invoke_ok_resp.ok,
        "expected ok: {:?}",
        invoke_ok_resp.payload
    );
    let invoke_ok: BotCapabilityInvokeResponse = serde_json::from_value(invoke_ok_resp.payload)?;
    assert!(!invoke_ok.is_error);
    assert_eq!(concat_parts_text(&invoke_ok.parts), "built:design:cabin");

    // Schema violation returns clean `[invalid_arguments]` error with `is_error = true`.
    let invoke_bad_args: BotCapabilityInvokeResponse = serde_json::from_value(
        h.control(
            "tok-ws",
            "capability.bot_invoke",
            json!({
                "bot_id": bot_a.id,
                "capability": "ext_craft_tools__design",
                "args": {}
            }),
        )
        .await
        .payload,
    )?;
    assert!(invoke_bad_args.is_error);
    assert!(concat_parts_text(&invoke_bad_args.parts).contains("[invalid_arguments]"));

    // Recursive workspace exec via CliBridge is rejected fail-closed.
    let invoke_nested: BotCapabilityInvokeResponse = serde_json::from_value(
        h.control(
            "tok-ws",
            "capability.bot_invoke",
            json!({
                "bot_id": bot_a.id,
                "capability": "ext_ws_ws__exec",
                "args": {}
            }),
        )
        .await
        .payload,
    )?;
    assert!(invoke_nested.is_error);
    assert!(concat_parts_text(&invoke_nested.parts).contains("[nested_workspace_exec]"));

    let after_events = h
        .events
        .list_since(Timeline::Bot(&bot_a.id), 0, 100)
        .await?
        .len();
    assert_eq!(
        before_events, after_events,
        "capability.bot_invoke must never pollute Timeline::Bot"
    );

    // 4b. CliBridge blocks kernel `talk` (scripts must use `om-call notify`) and self-reentry on
    //     the calling workspace extension's own capabilities.
    let invoke_talk = serde_json::from_value::<proto::BotCapabilityInvokeResponse>(
        h.control(
            "tok-ws",
            "capability.bot_invoke",
            json!({
                "bot_id": bot_a.id,
                "capability": "talk",
                "args": { "to": "foreground", "message": "bypass" }
            }),
        )
        .await
        .payload,
    )?;
    assert!(invoke_talk.is_error);
    assert!(concat_parts_text(&invoke_talk.parts).contains("[cli_bridge_disallowed]"));

    // 5. Mounted Bot A can be woken via `bot.talk` under CapabilityInvoke.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("woke up")));
    let talk_a = h
        .control(
            "tok-ws",
            "bot.talk",
            json!({
                "bot_id": bot_a.id,
                "parts": [{ "type": "text", "text": "[background process p1] done" }],
                "idempotency_key": "ws:proc_exit:p1"
            }),
        )
        .await;
    assert!(talk_a.ok, "mounted bot.talk failed: {:?}", talk_a.payload);
    h.wait_until_bots_idle().await;

    // 5b. When Bot A is stopped (Cancelled), CapabilityInvoke cannot execute tools or resurrect it.
    h.bots
        .update_status(
            &bot_a.id,
            kernel::store::BotStatus::Cancelled,
            None,
            h.clock.now_ms(),
        )
        .await?;
    let stopped_invoke = h
        .control(
            "tok-ws",
            "capability.bot_invoke",
            json!({
                "bot_id": bot_a.id,
                "capability": "ext_craft_tools__act",
                "args": {}
            }),
        )
        .await;
    assert!(!stopped_invoke.ok);
    assert_eq!(stopped_invoke.payload["code"].as_str(), Some("cancelled"));
    let stopped_talk = h
        .control(
            "tok-ws",
            "bot.talk",
            json!({
                "bot_id": bot_a.id,
                "parts": [{ "type": "text", "text": "do not resurrect" }]
            }),
        )
        .await;
    assert!(!stopped_talk.ok);
    assert_eq!(stopped_talk.payload["code"].as_str(), Some("cancelled"));

    // 6. Closing Bot A immediately blocks capability.bot_list, capability.bot_invoke, and bot.talk.
    let _ = h.kernel.bots().close(&bot_a.id).await?;
    for (op, body) in [
        ("capability.bot_list", json!({ "bot_id": bot_a.id })),
        (
            "capability.bot_invoke",
            json!({
                "bot_id": bot_a.id,
                "capability": "ext_craft_tools__act",
                "args": {}
            }),
        ),
        (
            "bot.talk",
            json!({
                "bot_id": bot_a.id,
                "parts": [{ "type": "text", "text": "after close" }]
            }),
        ),
    ] {
        let resp = h.control("tok-ws", op, body).await;
        assert!(!resp.ok, "{op} must fail after bot close");
        assert_eq!(resp.payload["code"].as_str(), Some("bot_closed"));
    }

    craft_responder.abort();
    ws_drain.abort();
    Ok(())
}
