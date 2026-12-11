// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure unit tests for Layer 3 `TrajectoryFootprint`, Tier-1 structural validation filter,
//! and strict Tier-2 arbiter JSON response parsers.

use std::collections::BTreeSet;

use kernel::capability::{ResourceAccess, StagedAction};
use kernel::foreground::{
    ForegroundHistorySnapshot, MAX_VALIDATION_COMMITS, SpeculativeTrajectory,
    Tier1ValidationVerdict, TrajectoryFootprint, check_tier1_validation, parse_arrival_response,
    parse_validation_response,
};
use kernel::runtime::Envelope;
use proto::SourceId;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, Priority, ReasoningBlock, Source};
use proto::store::{ForegroundCommit, ForegroundCommitFootprint};
use serde_json::json;

use crate::TestResult;

fn make_envelope(text: &str) -> Result<Envelope, Box<dyn std::error::Error>> {
    Ok(Envelope {
        source: Some(Source::new(SourceId::new("cli:mac")?, "cli")),
        parts: vec![Part::text(text)],
        priority: Priority::High,
        channel_event_id: None,
        idempotency_key: None,
        hop: 0,
    })
}

fn make_commit(version: u64, reads: &[&str], writes: &[&str], summary: &str) -> ForegroundCommit {
    ForegroundCommit {
        version,
        turn_id: Some(version),
        first_event_id: version * 2,
        last_event_id: version * 2 + 1,
        footprint: ForegroundCommitFootprint {
            reads: reads.iter().map(|s| (*s).to_owned()).collect(),
            writes: writes.iter().map(|s| (*s).to_owned()).collect(),
            summary: summary.to_owned(),
        },
        committed_at: 1_700_000_000_000,
    }
}

#[test]
fn trajectory_footprint_omits_reasoning_and_tool_outputs_bounds_text_and_keeps_lossless_resources()
-> TestResult {
    let long_cjk = format!(
        "开头约束：{}结尾约束：绝对不要直接发送",
        "中文长输入内容".repeat(140)
    );
    let mut traj = SpeculativeTrajectory::new(
        1,
        ForegroundHistorySnapshot::default(),
        false,
        vec![make_envelope(&long_cjk)?],
    );

    // Record >32 read resources to verify Tier-1 resource sets remain 100% lossless.
    let many_reads: Vec<String> = (0..40).map(|i| format!("kernel:blob:b{i:02}")).collect();
    traj.record_access(&ResourceAccess {
        reads: many_reads,
        writes: Vec::new(),
    });

    // Record Assistant step with reasoning (must be omitted!), one executed direct/read call
    // (must appear in `executed_actions`), plus raw tool output (must be omitted!).
    traj.record_event(
        None,
        EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("准备给老板发周报")],
            reasoning: vec![ReasoningBlock {
                text: Some("SECRET_INTERNAL_CHAIN_OF_THOUGHT".to_owned()),
                signature: None,
            }],
            calls: vec![
                CapabilityCall::new("r1", "query_bots", json!({"status": "running"})),
                CapabilityCall::new("c1", "send", json!({"target": "cli:boss"})),
                CapabilityCall::new("c2", "talk", json!({"to": "bot_1"})),
            ],
        }),
        false,
    );
    traj.record_event(
        None,
        EventKind::CapabilityResult {
            call_id: "r1".to_owned(),
            parts: vec![Part::text("HUGE_RAW_TOOL_OUTPUT_PAYLOAD")],
            is_error: false,
        },
        false,
    );

    // Stage 2 actions, then coalesce-prune c1 so only c2 remains in footprint & writes, while
    // `r1` appears in `executed_actions` (neither staged nor pruned).
    traj.stage_action(StagedAction {
        call_id: "c1".to_owned(),
        name: "send".to_owned(),
        args: json!({"target": "cli:boss", "parts": "draft"}),
        access: ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:channel:cli:boss".to_owned()],
        },
    });
    traj.stage_action(StagedAction {
        call_id: "c2".to_owned(),
        name: "talk".to_owned(),
        args: json!({"to": "bot_1", "body": format!("HEAD_{}_TAIL", "a".repeat(1200))}),
        access: ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:bot:bot_1".to_owned()],
        },
    });
    let _ = traj.append_coalesced_arrival(
        &BTreeSet::from(["c1".to_owned()]),
        vec![make_envelope("只通知 bot_1")?],
    );

    let fp = TrajectoryFootprint::from_trajectory(&traj);
    assert_eq!(fp.inputs.len(), 2);
    assert!(fp.inputs[0].len() <= 2048);
    assert!(fp.inputs[0].contains("开头约束"));
    assert!(fp.inputs[0].contains("绝对不要直接发送"));
    assert_eq!(fp.reads.len(), 40, "Tier-1 reads must remain lossless");
    assert_eq!(fp.writes, vec!["kernel:bot:bot_1".to_owned()]);
    assert_eq!(fp.executed_actions.len(), 1);
    assert!(fp.executed_actions[0].starts_with("query_bots("));
    assert_eq!(fp.staged_actions.len(), 1);
    assert_eq!(fp.staged_actions[0].call_id, "c2");
    assert!(fp.staged_actions[0].args_preview.len() <= 1024);
    assert!(fp.staged_actions[0].args_preview.contains("HEAD_"));
    assert!(fp.staged_actions[0].args_preview.contains("_TAIL"));
    assert_eq!(fp.latest_reply.as_deref(), Some("准备给老板发周报"));

    let serialized = format!("{fp:?}");
    assert!(!serialized.contains("SECRET_INTERNAL_CHAIN_OF_THOUGHT"));
    assert!(!serialized.contains("HUGE_RAW_TOOL_OUTPUT_PAYLOAD"));
    assert!(!serialized.contains("<revocation_note>"));
    Ok(())
}

#[test]
fn tier1_validation_short_circuits_empty_stale_and_write_overlaps_while_routing_semantic_deltas() {
    let candidate = TrajectoryFootprint {
        inputs: vec!["update bot_1".to_owned()],
        reads: vec!["kernel:bot:bot_1".to_owned()],
        writes: vec!["kernel:channel:cli:mac".to_owned()],
        executed_actions: Vec::new(),
        staged_actions: Vec::new(),
        latest_reply: Some("done".to_owned()),
    };

    // 1. Empty delta -> zero-cost Commute.
    assert_eq!(
        check_tier1_validation(&[], &candidate),
        Tier1ValidationVerdict::Commute
    );

    // 2. Stale commit window (> MAX_VALIDATION_COMMITS) -> zero-cost Conflict.
    let stale: Vec<ForegroundCommit> = (1..=(MAX_VALIDATION_COMMITS as u64 + 1))
        .map(|v| make_commit(v, &[], &[], "unrelated"))
        .collect();
    assert_eq!(
        check_tier1_validation(&stale, &candidate),
        Tier1ValidationVerdict::Conflict
    );

    // 3. Explicit RW overlap (wildcard `kernel:bot:*` overlaps `kernel:bot:bot_1`) -> Conflict.
    let rw_commit = make_commit(1, &[], &["kernel:bot:*"], "spawned bot");
    assert_eq!(
        check_tier1_validation(&[rw_commit], &candidate),
        Tier1ValidationVerdict::Conflict
    );

    // 4. Explicit WW overlap -> Conflict.
    let ww_commit = make_commit(2, &[], &["kernel:channel:cli:mac"], "sent msg");
    assert_eq!(
        check_tier1_validation(&[ww_commit], &candidate),
        Tier1ValidationVerdict::Conflict
    );

    // 5. RR-only overlap, disjoint namespaces, and empty-write conversational/passive commits
    //    must route to Tier 2 (never falsely short-circuited to Commute).
    let read_only_commit = make_commit(3, &["kernel:bot:bot_1"], &[], "queried bot_1");
    let disjoint_ns = make_commit(4, &[], &["ext:calendar:*"], "added calendar event");
    let pref_commit = make_commit(5, &[], &[], "reply in English from now on");
    assert_eq!(
        check_tier1_validation(&[read_only_commit], &candidate),
        Tier1ValidationVerdict::NeedsSemanticCheck
    );
    assert_eq!(
        check_tier1_validation(&[disjoint_ns], &candidate),
        Tier1ValidationVerdict::NeedsSemanticCheck
    );
    assert_eq!(
        check_tier1_validation(&[pref_commit], &candidate),
        Tier1ValidationVerdict::NeedsSemanticCheck
    );
}

#[test]
fn tier2_response_parsers_handle_fences_filter_phantom_call_ids_and_reject_invalid_payloads()
-> TestResult {
    let valid_ids = BTreeSet::from(["c1", "c2"]);

    // Accepts fenced ```json block and filters hallucinated call IDs strictly against B_u.
    let fenced = "```json\n{\"conflict_probability\": 0.91, \"revoked_call_ids\": [\"c1\", \"hallucinated\"], \"reason\": \"cancels c1\"}\n```";
    let parsed_arr = parse_arrival_response(fenced, &valid_ids)?;
    assert!((parsed_arr.conflict_probability - 0.91).abs() < 1e-9);
    assert_eq!(
        parsed_arr.revoked_call_ids,
        BTreeSet::from(["c1".to_owned()])
    );
    assert_eq!(parsed_arr.reason.as_deref(), Some("cancels c1"));

    // Accepts raw validation JSON.
    let parsed_val =
        parse_validation_response(r#"{"conflict_probability": 0.03, "reason": "disjoint"}"#)?;
    assert!((parsed_val.conflict_probability - 0.03).abs() < 1e-9);
    assert_eq!(parsed_val.reason.as_deref(), Some("disjoint"));

    // Rejects invalid ranges, missing fields, non-JSON prose, and wrong fence languages.
    for bad in [
        r#"{"conflict_probability": -0.1}"#,
        r#"{"conflict_probability": 1.01}"#,
        r#"{"reason": "missing probability"}"#,
        r#"Sure! Here is JSON: {"conflict_probability": 0.0}"#,
        "```yaml\nconflict_probability: 0.0\n```",
        "not json at all",
    ] {
        assert!(
            parse_arrival_response(bad, &valid_ids).is_err(),
            "arrival parser must reject invalid payload: {bad}"
        );
        assert!(
            parse_validation_response(bad).is_err(),
            "validation parser must reject invalid payload: {bad}"
        );
    }
    Ok(())
}
