// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for Layer 2 speculative trajectory sandbox, scoped resource extraction,
//! `StagedActionBuffer`, Agent-Native staged receipts, KV-prefix-preserving coalescing,
//! and commit normalization.

use std::collections::BTreeSet;

use kernel::capability::{
    ExecutionMode, ResourceAccess, StagedAction, StagedActionBuffer, format_staged_receipt,
    resolve_scoped_access,
};
use kernel::foreground::{ForegroundHistorySnapshot, SpeculativeTrajectory, TrajectoryEntry};
use kernel::runtime::Envelope;
use proto::SourceId;
use proto::capability::{CapabilityCall, CapabilityEffect};
use proto::event::{AssistantTurn, EventKind, Part, Priority, Source};
use serde_json::json;

use crate::TestResult;

fn channel_envelope(id: u64, text: &str) -> Result<Envelope, Box<dyn std::error::Error>> {
    let src = Source::new(SourceId::new("cli:mac")?, "cli");
    Ok(Envelope {
        source: Some(src),
        parts: vec![Part::text(text)],
        priority: Priority::High,
        channel_event_id: Some(id),
        idempotency_key: None,
        hop: 0,
    })
}

#[test]
fn staging_buffer_preserves_fifo_order_prunes_selectively_and_formats_agent_native_receipt()
-> TestResult {
    // Kernel-scoped vs extension-scoped resource extraction (including wildcard widening on omission).
    let read_bots = CapabilityEffect::read_only(vec!["bot:{bot_id}".to_owned()]);
    assert_eq!(
        resolve_scoped_access(None, &read_bots, &json!({})),
        ResourceAccess {
            reads: vec!["kernel:bot:*".to_owned()],
            writes: Vec::new(),
        }
    );
    assert_eq!(
        resolve_scoped_access(None, &read_bots, &json!({"bot_id": "b1"})),
        ResourceAccess {
            reads: vec!["kernel:bot:b1".to_owned()],
            writes: Vec::new(),
        }
    );

    let ext_scope = SourceId::new("ext:calendar")?;
    let write_cal = CapabilityEffect::deferrable(
        vec!["cal:{calendar}".to_owned()],
        vec!["cal:{calendar}".to_owned()],
    );
    assert_eq!(
        resolve_scoped_access(Some(&ext_scope), &write_cal, &json!({"calendar": "work"})),
        ResourceAccess {
            reads: vec!["ext:calendar:cal:work".to_owned()],
            writes: vec!["ext:calendar:cal:work".to_owned()],
        }
    );

    // FIFO staging buffer + deterministic idempotency keys + selective pruning.
    let mut buf = StagedActionBuffer::default();
    assert!(buf.is_empty());
    let a1 = StagedAction::new(
        11,
        "c1".to_owned(),
        "send".to_owned(),
        json!({"target": "cli:mac"}),
        ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:channel:cli:mac".to_owned()],
        },
    );
    let a2 = StagedAction::new(
        11,
        "c2".to_owned(),
        "talk".to_owned(),
        json!({"to": "bot_1"}),
        ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:bot:bot_1".to_owned()],
        },
    );
    let a3 = StagedAction::new(
        11,
        "c3".to_owned(),
        "send".to_owned(),
        json!({"target": "tg:main"}),
        ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:channel:tg:main".to_owned()],
        },
    );
    assert_eq!(a1.idempotency_key, "traj:11:call:c1");
    assert_eq!(a2.idempotency_key, "traj:11:call:c2");
    buf.push(a1);
    buf.push(a2);
    buf.push(a3);
    assert_eq!(buf.len(), 3);

    let pruned = buf.prune_calls(&BTreeSet::from(["c2".to_owned(), "missing".to_owned()]));
    assert_eq!(pruned.len(), 1);
    assert_eq!(pruned[0].call_id, "c2");
    assert_eq!(
        buf.actions()
            .iter()
            .map(|a| a.call_id.as_str())
            .collect::<Vec<_>>(),
        vec!["c1", "c3"]
    );

    let flushed = buf.take_all();
    assert_eq!(flushed.len(), 2);
    assert!(buf.is_empty());
    buf.clear();
    assert!(buf.is_empty());

    // Agent-Native staged receipt: flat JSON, honest status, zero internal jargon, no fake IDs.
    let receipt_raw = format_staged_receipt("send");
    let receipt: serde_json::Value = serde_json::from_str(&receipt_raw)?;
    assert_eq!(receipt["status"], "staged");
    assert_eq!(receipt["tool"], "send");
    assert!(receipt.get("event_id").is_none());
    let note = receipt["note"].as_str().ok_or("missing note")?;
    assert!(note.contains("do not repeat"));
    assert!(
        !note.contains("StagedActionBuffer") && !note.contains("CAS") && !note.contains("lease"),
        "staged receipt must avoid internal implementation jargon: {note}"
    );
    Ok(())
}

fn seed_two_staged_calls(traj: &mut SpeculativeTrajectory) {
    traj.record_event(
        None,
        EventKind::Assistant(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("c1", "send", json!({"target": "cli:mac"})),
                CapabilityCall::new("c2", "talk", json!({"to": "bot_1"})),
            ],
        }),
        false,
    );
    traj.stage_action(StagedAction::new(
        7,
        "c1".to_owned(),
        "send".to_owned(),
        json!({"target": "cli:mac"}),
        ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:channel:cli:mac".to_owned()],
        },
    ));
    traj.stage_action(StagedAction::new(
        7,
        "c2".to_owned(),
        "talk".to_owned(),
        json!({"to": "bot_1"}),
        ResourceAccess {
            reads: vec!["kernel:bot:bot_1".to_owned()],
            writes: vec!["kernel:bot:bot_1".to_owned()],
        },
    ));
    traj.record_event(
        None,
        EventKind::CapabilityResult {
            call_id: "c1".to_owned(),
            parts: vec![Part::text(format_staged_receipt("send"))],
            is_error: false,
        },
        false,
    );
    traj.record_event(
        None,
        EventKind::CapabilityResult {
            call_id: "c2".to_owned(),
            parts: vec![Part::text(format_staged_receipt("talk"))],
            is_error: false,
        },
        false,
    );
}

#[test]
fn speculative_trajectory_coalescing_preserves_kv_prefix_and_normalizes_for_commit() -> TestResult {
    let snapshot = ForegroundHistorySnapshot {
        version: 4,
        head_event_id: 20,
        compaction: None,
    };
    let mut traj = SpeculativeTrajectory::new(
        7,
        snapshot,
        false,
        vec![channel_envelope(42, "send update to cli and ping bot_1")?],
    );
    assert_eq!(
        traj.execution_mode(),
        ExecutionMode::Speculative { turn_id: 7 }
    );
    seed_two_staged_calls(&mut traj);

    let prefix_before = traj.context_items();

    // Coalesce a new user revision revoking only `c1`: KV prefix stays byte-identical!
    let pruned = traj.append_coalesced_arrival(
        &BTreeSet::from(["c1".to_owned()]),
        vec![channel_envelope(43, "actually skip cli message")?],
    );
    assert_eq!(pruned.len(), 1);
    assert_eq!(pruned[0].call_id, "c1");
    assert_eq!(traj.staged_actions().len(), 1);
    assert_eq!(traj.staged_actions()[0].call_id, "c2");

    let items_after = traj.context_items();
    assert_eq!(
        &items_after[..prefix_before.len()],
        prefix_before.as_slice(),
        "append_coalesced_arrival must preserve exact prior KV-cache prefix"
    );
    assert!(matches!(
        &traj.entries()[prefix_before.len()],
        TrajectoryEntry::RevocationNote { text }
            if text.contains("<revocation_note>") && text.contains("c1") && !text.contains("c2")
    ));

    // Final assistant reply + flush real output for surviving `c2`.
    traj.record_event(
        None,
        EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("Skipped cli send and notified bot_1.")],
            reasoning: Vec::new(),
            calls: Vec::new(),
        }),
        false,
    );
    assert!(traj.record_flushed_result(
        "c2",
        vec![Part::text(r#"{"status":"delivered","to":"bot_1"}"#)],
        false,
    ));

    // Normalize for durable commit: strips `<revocation_note>`, rewrites pruned `c1`, keeps flushed `c2`.
    let batch = traj.normalize_for_commit();
    assert_eq!(batch.channel_event_ids, vec![42, 43]);
    assert_eq!(
        batch.events.len(),
        6,
        "RevocationNote must be stripped while all 6 tape events stay intact"
    );
    assert_eq!(
        batch.events[0].idempotency_key.as_deref(),
        Some("kernel:channel_input:42")
    );
    assert_eq!(
        batch.events[4].idempotency_key.as_deref(),
        Some("kernel:channel_input:43")
    );
    assert!(matches!(
        &batch.events[2].kind,
        EventKind::CapabilityResult { call_id, parts, is_error: true }
            if call_id == "c1" && matches!(parts.as_slice(), [Part::Text { text }] if text == "[cancelled before commit]")
    ));
    assert!(matches!(
        &batch.events[3].kind,
        EventKind::CapabilityResult { call_id, parts, is_error: false }
            if call_id == "c2" && matches!(parts.as_slice(), [Part::Text { text }] if text.contains("delivered"))
    ));
    assert_eq!(batch.footprint.reads, vec!["kernel:bot:bot_1".to_owned()]);
    assert_eq!(
        batch.footprint.writes,
        vec![
            "kernel:bot:bot_1".to_owned(),
            "kernel:channel:cli:mac".to_owned(),
        ]
    );
    assert!(batch.footprint.summary.len() <= 512);
    assert!(batch.footprint.summary.contains("Skipped cli send"));
    Ok(())
}

#[test]
fn speculative_trajectory_rebase_resets_delta_and_increments_retry_count() -> TestResult {
    let snap1 = ForegroundHistorySnapshot {
        version: 1,
        head_event_id: 5,
        compaction: None,
    };
    let mut traj = SpeculativeTrajectory::new(9, snap1, false, vec![channel_envelope(10, "hi")?]);
    traj.stage_action(StagedAction::new(
        9,
        "c_stale".to_owned(),
        "send".to_owned(),
        json!({"target": "cli:mac"}),
        ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:channel:cli:mac".to_owned()],
        },
    ));
    traj.record_event(
        None,
        EventKind::CapabilityResult {
            call_id: "c_stale".to_owned(),
            parts: vec![Part::text(format_staged_receipt("send"))],
            is_error: false,
        },
        false,
    );

    // Discarding un-flushed staged actions rewrites their placeholders on commit normalization.
    let discarded = traj.discard_staged_actions();
    assert_eq!(discarded.len(), 1);
    let aborted_batch = traj.normalize_for_commit();
    assert!(matches!(
        &aborted_batch.events[1].kind,
        EventKind::CapabilityResult { call_id, parts, is_error: true }
            if call_id == "c_stale"
                && matches!(parts.as_slice(), [Part::Text { text }] if text == "[cancelled before commit]")
    ));

    // Rebase onto newer snapshot clears all stale state and increments retry_count.
    let snap2 = ForegroundHistorySnapshot {
        version: 3,
        head_event_id: 12,
        compaction: None,
    };
    traj.reset_for_rebase(snap2.clone(), vec![channel_envelope(10, "hi")?]);
    assert_eq!(traj.retry_count(), 1);
    assert_eq!(traj.snapshot(), &snap2);
    assert!(traj.staged_actions().is_empty());
    assert!(traj.read_resources().is_empty());
    assert!(traj.write_resources().is_empty());
    assert_eq!(traj.entries().len(), 1);

    traj.mark_leased();
    assert_eq!(traj.execution_mode(), ExecutionMode::Direct);
    Ok(())
}
