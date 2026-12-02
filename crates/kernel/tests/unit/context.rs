// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Structural `tool_use`/`tool_result` window alignment and emergency `ContextOverflow` compaction.

use kernel::engine::{align_context_items, compact_context_for_overflow};
use kernel::oracle::Context;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part};
use serde_json::json;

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
            .map(|&cid| CapabilityCall {
                call_id: cid.to_owned(),
                name: "dispatch".to_owned(),
                target: None,
                args: json!({}),
            })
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
fn compact_context_for_overflow_sheds_oldest_groups_without_splitting_tools_or_tail() {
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

    // 4 groups -> drops oldest 2 groups (g0, g1), keeping g2 and coalesced g3.
    assert!(compact_context_for_overflow(&mut ctx));
    assert_eq!(
        ctx.items,
        vec![
            user_item("g2"),
            assistant_text("r2"),
            user_item("g3_part1"),
            user_item("g3_part2"),
        ]
    );

    // 2 groups -> drops g2, keeping coalesced trailing prompt g3 intact.
    assert!(compact_context_for_overflow(&mut ctx));
    assert_eq!(
        ctx.items,
        vec![user_item("g3_part1"), user_item("g3_part2")]
    );

    // Only active prompt group remains -> cannot shed further.
    assert!(!compact_context_for_overflow(&mut ctx));
    assert_eq!(
        ctx.items,
        vec![user_item("g3_part1"), user_item("g3_part2")]
    );
}
