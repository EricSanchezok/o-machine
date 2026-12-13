// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for cold-cache monotonic media pruning and Stage-0 `ContextOverflow` media healing.

use kernel::oracle::Context;
use kernel::runtime::{
    advance_cold_media_watermark, prune_event_media, prune_historical_media_for_overflow,
};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part};
use proto::{BlobId, BotId};
use serde_json::json;

use crate::TestResult;

fn sample_blob_id(hex_digit: char) -> Result<BlobId, Box<dyn std::error::Error>> {
    Ok(BlobId::new(format!(
        "sha256:{}",
        hex_digit.to_string().repeat(64)
    ))?)
}

fn fg_event(id: u64, created_at: i64, kind: EventKind) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        source: None,
        kind,
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at,
    }
}

fn bot_event(bot: &BotId, id: u64, created_at: i64, kind: EventKind) -> Event {
    Event {
        id,
        stream: EventStream::Bot(bot.clone()),
        source: None,
        kind,
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at,
    }
}

fn user_text(text: &str) -> EventKind {
    EventKind::User {
        parts: vec![Part::text(text)],
    }
}

fn user_with_blob(text: &str, id: &BlobId, name: &str) -> EventKind {
    EventKind::User {
        parts: vec![
            Part::text(text),
            Part::blob(id.clone(), "image/png", Some(name.to_owned())),
        ],
    }
}

fn assistant_text(text: &str) -> EventKind {
    EventKind::Assistant(AssistantTurn {
        parts: vec![Part::text(text)],
        reasoning: Vec::new(),
        calls: Vec::new(),
    })
}

fn assistant_call(cid: &str) -> EventKind {
    EventKind::Assistant(AssistantTurn {
        parts: Vec::new(),
        reasoning: Vec::new(),
        calls: vec![CapabilityCall::new(cid, "screenshot", json!({}))],
    })
}

fn tool_blob(cid: &str, id: &BlobId, name: &str) -> EventKind {
    EventKind::CapabilityResult {
        call_id: cid.to_owned(),
        parts: vec![
            Part::text("captured"),
            Part::blob(id.clone(), "image/png", Some(name.to_owned())),
        ],
        is_error: false,
    }
}

#[test]
fn cold_watermark_protects_warm_cache_and_stays_monotonic_without_oscillation() {
    let ttl_ms = 300_000_i64;
    let history = vec![
        fg_event(1, 1_000, user_text("turn 1")),
        fg_event(2, 2_000, assistant_text("reply 1")),
        fg_event(3, 3_000, user_text("turn 2")),
        fg_event(4, 4_000, assistant_text("reply 2")),
        fg_event(5, 5_000, user_text("turn 3")),
        fg_event(6, 6_000, assistant_text("reply 3")),
    ];

    // Warm cache (idle = 10s < 300s): watermark must stay 0.
    assert_eq!(
        advance_cold_media_watermark(&history, 0, 16_000, ttl_ms, 2, false),
        0
    );

    // Cold cache (idle = 350s >= 300s) with keep_recent_turns=2: protects turns 2..3 (ids 3..6),
    // pruning turn 1 (through id=2).
    let cold_watermark = advance_cold_media_watermark(&history, 0, 356_000, ttl_ms, 2, false);
    assert_eq!(cold_watermark, 2);

    // Next turn arrives 5s later (warm cache): watermark MUST stay 2 (no un-prune oscillation!).
    let next_history = [
        history.as_slice(),
        &[
            fg_event(7, 356_000, user_text("turn 4")),
            fg_event(8, 357_000, assistant_text("reply 4")),
        ],
    ]
    .concat();
    assert_eq!(
        advance_cold_media_watermark(&next_history, cold_watermark, 362_000, ttl_ms, 2, false),
        2
    );

    // Disabled (ttl = 0) resets even a previously advanced watermark; keep_recent_turns = 0
    // prunes entire history on cold cache.
    assert_eq!(
        advance_cold_media_watermark(&history, cold_watermark, 999_999, 0, 2, false),
        0
    );
    assert_eq!(
        advance_cold_media_watermark(&history, 0, 356_000, ttl_ms, 0, false),
        6
    );
}

#[test]
fn bot_single_user_chain_falls_back_to_atomic_step_cut_on_cold_cache() -> TestResult {
    let bid = BotId::new("bot_media")?;
    let b1 = sample_blob_id('a')?;
    let b2 = sample_blob_id('b')?;
    let b3 = sample_blob_id('c')?;

    let history = vec![
        bot_event(&bid, 10, 1_000, user_text("inspect pages")),
        bot_event(&bid, 11, 2_000, assistant_call("c1")),
        bot_event(&bid, 12, 3_000, tool_blob("c1", &b1, "s1.png")),
        bot_event(&bid, 13, 4_000, assistant_call("c2")),
        bot_event(&bid, 14, 5_000, tool_blob("c2", &b2, "s2.png")),
        bot_event(&bid, 15, 6_000, assistant_call("c3")),
        bot_event(&bid, 16, 7_000, tool_blob("c3", &b3, "s3.png")),
    ];

    // Single User turn -> Foreground cut is None, so Bot falls back to `select_bot_cut`:
    // Units: [10], [11..12], [13..14], [15..16]. Keeping 2 recent units cuts at id=12.
    let wm = advance_cold_media_watermark(&history, 0, 500_000, 300_000, 2, true);
    assert_eq!(wm, 12);
    Ok(())
}

#[test]
fn prune_event_media_leaves_restorable_blob_id_placeholder() -> TestResult {
    let b1 = sample_blob_id('1')?;
    let pruned = prune_event_media(tool_blob("call_9", &b1, "ui.png"));
    let EventKind::CapabilityResult {
        call_id,
        parts,
        is_error,
    } = pruned
    else {
        return Err("expected CapabilityResult".into());
    };
    assert_eq!(call_id, "call_9");
    assert!(!is_error);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], Part::text("captured"));
    let placeholder = parts[1].as_text().ok_or("expected text placeholder")?;
    assert!(placeholder.contains(b1.as_ref()));
    assert!(placeholder.contains("name=ui.png"));
    assert!(placeholder.contains("mime=image/png"));
    assert!(placeholder.contains("read_blob"));
    Ok(())
}

#[test]
fn overflow_micro_pruning_protects_active_turn_and_handles_single_turn_loops() -> TestResult {
    let b1 = sample_blob_id('1')?;
    let b2 = sample_blob_id('2')?;
    let b3 = sample_blob_id('3')?;

    // Multi-turn: strips Turn 1's image while preserving active Turn 2's image.
    let mut multi = Context {
        system: Vec::new(),
        items: vec![
            user_with_blob("turn 1", &b1, "old.png"),
            assistant_text("saw old"),
            user_with_blob("turn 2", &b2, "new.png"),
        ],
    };
    assert!(prune_historical_media_for_overflow(&mut multi));
    assert!(matches!(&multi.items[0], EventKind::User { parts } if parts[1].as_text().is_some()));
    assert!(
        matches!(&multi.items[2], EventKind::User { parts } if matches!(parts[1], Part::Blob { .. }))
    );
    // Second call has no more older blobs to strip.
    assert!(!prune_historical_media_for_overflow(&mut multi));

    // Single-turn multi-step screenshot loop: strips step 1's screenshot, keeps step 2 intact.
    let mut single_loop = Context {
        system: Vec::new(),
        items: vec![
            user_text("browse site"),
            assistant_call("s1"),
            tool_blob("s1", &b1, "step1.png"),
            assistant_call("s2"),
            tool_blob("s2", &b3, "step2.png"),
        ],
    };
    assert!(prune_historical_media_for_overflow(&mut single_loop));
    assert!(
        matches!(&single_loop.items[2], EventKind::CapabilityResult { parts, .. } if parts[1].as_text().is_some())
    );
    assert!(
        matches!(&single_loop.items[4], EventKind::CapabilityResult { parts, .. } if matches!(parts[1], Part::Blob { .. }))
    );

    // Single brand-new User upload with no prior turns/steps: returns false (never blinds Turn 1!).
    let mut fresh = Context {
        system: Vec::new(),
        items: vec![user_with_blob("only message", &b1, "fresh.png")],
    };
    assert!(!prune_historical_media_for_overflow(&mut fresh));
    Ok(())
}
