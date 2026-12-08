// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Context window alignment, Foreground/Bot compaction cut-points, and emergency overflow trimming.

use kernel::oracle::Context;
use kernel::runtime::{
    align_context_items, select_bot_cut, select_foreground_cut, trim_context_for_overflow,
};
use proto::BotId;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part};
use serde_json::json;

use crate::TestResult;

fn user_item(text: &str) -> EventKind {
    EventKind::User {
        parts: vec![Part::text(text)],
    }
}

fn assistant_text(text: &str) -> EventKind {
    EventKind::Assistant(AssistantTurn {
        parts: vec![Part::text(text)],
        reasoning: Vec::new(),
        calls: Vec::new(),
    })
}

fn assistant_calls(ids: &[&str]) -> EventKind {
    EventKind::Assistant(AssistantTurn {
        parts: Vec::new(),
        reasoning: Vec::new(),
        calls: ids
            .iter()
            .map(|&cid| CapabilityCall::new(cid, "fs__read", json!({})))
            .collect(),
    })
}

fn cap_result(call_id: &str, text: &str) -> EventKind {
    EventKind::CapabilityResult {
        call_id: call_id.to_owned(),
        parts: vec![Part::text(text)],
        is_error: false,
    }
}

#[test]
fn align_context_items_strips_sliced_prefixes_and_pairs_tool_batches() {
    let mut items = vec![
        cap_result("sliced_old_call", "orphan head"),
        assistant_text("sliced assistant reply"),
        user_item("turn 1"),
        assistant_calls(&["c1", "c2"]),
        cap_result("c2", "second tool ok"),
        cap_result("unexpected_id", "stray result"),
        user_item("turn 2"),
        cap_result("dangling_mid", "orphan mid"),
        assistant_text("done"),
    ];

    align_context_items(&mut items);

    assert_eq!(items.len(), 6);
    assert_eq!(items[0], user_item("turn 1"));
    assert!(matches!(&items[1], EventKind::Assistant(t) if t.calls.len() == 2));
    assert!(matches!(
        &items[2],
        EventKind::CapabilityResult { call_id, is_error: true, .. } if call_id == "c1"
    ));
    assert_eq!(items[3], cap_result("c2", "second tool ok"));
    assert_eq!(items[4], user_item("turn 2"));
    assert_eq!(items[5], assistant_text("done"));
}

#[test]
fn cut_point_selectors_preserve_atomic_tool_pairs_for_foreground_and_bot() -> TestResult {
    let fg_events = vec![
        Event {
            id: 1,
            stream: EventStream::Foreground,
            source: None,
            kind: user_item("u1"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 2,
            stream: EventStream::Foreground,
            source: None,
            kind: assistant_text("a1"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 3,
            stream: EventStream::Foreground,
            source: None,
            kind: user_item("u2"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 4,
            stream: EventStream::Foreground,
            source: None,
            kind: assistant_text("a2"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 5,
            stream: EventStream::Foreground,
            source: None,
            kind: user_item("u3"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
    ];
    // Keeping 2 recent User groups retains [u2, a2, u3] and cuts at id=2 (slice [0..2]).
    assert_eq!(select_foreground_cut(&fg_events, 2), Some((2, 2)));
    assert_eq!(select_foreground_cut(&fg_events, 3), None);

    // Single-User Bot run with 3 atomic (Assistant(calls), CapabilityResult) step units:
    let bid = BotId::new("bot_1")?;
    let bot_events = vec![
        Event {
            id: 10,
            stream: EventStream::Bot(bid.clone()),
            source: None,
            kind: user_item("[from: foreground]\nbuild index"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 11,
            stream: EventStream::Bot(bid.clone()),
            source: None,
            kind: assistant_calls(&["s1"]),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 12,
            stream: EventStream::Bot(bid.clone()),
            source: None,
            kind: cap_result("s1", "ok1"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 13,
            stream: EventStream::Bot(bid.clone()),
            source: None,
            kind: assistant_calls(&["s2"]),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
        Event {
            id: 14,
            stream: EventStream::Bot(bid),
            source: None,
            kind: cap_result("s2", "ok2"),
            interrupted: false,
            idempotency_key: None,
            created_at: 0,
        },
    ];
    // Units: [0..1] (User), [1..3] (Step 1), [3..5] (Step 2). Keeping 1 unit cuts at id=12 (idx 3),
    // never splitting id=11 from id=12!
    assert_eq!(select_bot_cut(&bot_events, 1), Some((12, 3)));
    Ok(())
}

#[test]
fn trim_context_for_overflow_sheds_oldest_groups_without_splitting_tools_or_tail() {
    let mut ctx = Context {
        system: vec![Part::text("sys")],
        items: vec![
            user_item("g0"),
            assistant_calls(&["g0_c1"]),
            cap_result("g0_c1", "ok"),
            user_item("g1"),
            assistant_text("r1"),
            user_item("g2"),
            assistant_text("r2"),
            user_item("g3_part1"),
            user_item("g3_part2"),
        ],
    };

    assert!(trim_context_for_overflow(&mut ctx));
    assert_eq!(
        ctx.items,
        vec![
            user_item("g2"),
            assistant_text("r2"),
            user_item("g3_part1"),
            user_item("g3_part2"),
        ]
    );

    assert!(trim_context_for_overflow(&mut ctx));
    assert_eq!(
        ctx.items,
        vec![user_item("g3_part1"), user_item("g3_part2")]
    );
    assert!(!trim_context_for_overflow(&mut ctx));
}

#[test]
fn trim_context_for_overflow_sheds_atomic_tool_steps_in_single_user_bot_chain() {
    let mut ctx = Context {
        system: vec![Part::text("bot-sys")],
        items: vec![
            user_item("[from: foreground]\nmigrate 50 services"),
            assistant_calls(&["s1"]),
            cap_result("s1", "ok1"),
            assistant_calls(&["s2"]),
            cap_result("s2", "ok2"),
            assistant_calls(&["s3"]),
            cap_result("s3", "ok3"),
            assistant_calls(&["s4"]),
            cap_result("s4", "ok4"),
        ],
    };

    // First trim keeps the leading User goal intact and drops oldest 2 of 4 atomic tool units.
    assert!(trim_context_for_overflow(&mut ctx));
    assert_eq!(
        ctx.items,
        vec![
            user_item("[from: foreground]\nmigrate 50 services"),
            assistant_calls(&["s3"]),
            cap_result("s3", "ok3"),
            assistant_calls(&["s4"]),
            cap_result("s4", "ok4"),
        ]
    );

    // Second trim drops s3, preserving User goal + s4 pair without splitting.
    assert!(trim_context_for_overflow(&mut ctx));
    assert_eq!(
        ctx.items,
        vec![
            user_item("[from: foreground]\nmigrate 50 services"),
            assistant_calls(&["s4"]),
            cap_result("s4", "ok4"),
        ]
    );

    // Only 1 trailing unit remains: refuses to drop the active step.
    assert!(!trim_context_for_overflow(&mut ctx));
}
