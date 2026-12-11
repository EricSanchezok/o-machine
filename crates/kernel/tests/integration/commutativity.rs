// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for Layer 3 [`CommutativityArbiter`]: Tier-1 zero-LLM short-circuits,
//! Tier-2 arrival & validation arbitration via `ScriptedOracle`, asymmetric dual thresholds,
//! telemetry/usage metering, explicit `arbiter_reasoning_effort` pass-through, and Fail-Closed vs
//! cooperative `CancelToken` separation.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use kernel::capability::{ResourceAccess, StagedAction};
use kernel::foreground::{
    ArrivalVerdict, CommutativityArbiter, ForegroundHistorySnapshot, SpeculativeTrajectory,
    TrajectoryFootprint, ValidationVerdict,
};
use kernel::oracle::{ModelSpec, ReasoningEffort};
use kernel::runtime::{Envelope, ForegroundConcurrencyConfig};
use kernel::telemetry::Telemetry as _;
use kernel::{CancelToken, Clock, KernelError, OracleErrorKind};
use proto::SourceId;
use proto::event::{AssistantTurn, EventKind, Part, Priority, ReasoningBlock, Source};
use proto::store::{ForegroundCommit, ForegroundCommitFootprint};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, text_turn};

fn make_arbiter(h: &TestHarness) -> CommutativityArbiter {
    CommutativityArbiter::new(
        Arc::clone(&h.oracle) as Arc<dyn kernel::oracle::Oracle>,
        Arc::clone(&h.blobs) as Arc<dyn kernel::store::BlobStore>,
        Arc::clone(&h.telemetry) as Arc<dyn kernel::telemetry::Telemetry>,
        Arc::clone(&h.clock) as Arc<dyn Clock>,
        Arc::clone(h.kernel.metrics()),
        Arc::clone(h.kernel.signals()),
    )
}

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

fn make_commit(version: u64, writes: &[&str], summary: &str) -> ForegroundCommit {
    ForegroundCommit {
        version,
        turn_id: Some(version),
        first_event_id: version * 2,
        last_event_id: version * 2 + 1,
        footprint: ForegroundCommitFootprint {
            reads: Vec::new(),
            writes: writes.iter().map(|s| (*s).to_owned()).collect(),
            summary: summary.to_owned(),
        },
        committed_at: 1_700_000_000_000,
    }
}

fn sample_boss_footprint() -> Result<TrajectoryFootprint, Box<dyn std::error::Error>> {
    let mut traj = SpeculativeTrajectory::new(
        1,
        ForegroundHistorySnapshot::default(),
        false,
        vec![make_envelope("给老板发周报并通知 bot_1")?],
    );
    traj.stage_action(StagedAction {
        call_id: "c1".to_owned(),
        name: "send".to_owned(),
        args: json!({"target": "cli:boss", "parts": [{"type": "text", "text": "本周进度"}]}),
        access: ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:channel:cli:boss".to_owned()],
        },
    });
    traj.stage_action(StagedAction {
        call_id: "c2".to_owned(),
        name: "talk".to_owned(),
        args: json!({"to": "bot_1", "parts": [{"type": "text", "text": "同步进度"}]}),
        access: ResourceAccess {
            reads: Vec::new(),
            writes: vec!["kernel:bot:bot_1".to_owned()],
        },
    });
    traj.record_event(
        None,
        EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("已准备中文周报并准备通知 bot_1。")],
            reasoning: vec![ReasoningBlock {
                text: Some("PRIVATE_REASONING_NEVER_SENT_TO_ARBITER".to_owned()),
                signature: None,
            }],
            calls: Vec::new(),
        }),
        false,
    );
    Ok(TrajectoryFootprint::from_trajectory(&traj))
}

#[tokio::test]
async fn tier1_validation_short_circuits_without_invoking_oracle_and_records_trace() -> TestResult {
    let h = TestHarness::new();
    let arbiter = make_arbiter(&h);
    let cfg = ForegroundConcurrencyConfig::default();
    let candidate = sample_boss_footprint()?;

    // Empty intervening commits -> Commute with 0 Oracle calls and 0 noise traces.
    let empty_verdict = arbiter
        .check_validation("arbiter", None, &cfg, &[], &candidate, &CancelToken::new())
        .await?;
    assert_eq!(empty_verdict, ValidationVerdict::Commute);
    assert!(h.oracle.recorded_requests().is_empty());

    // Explicit write overlap on `kernel:channel:cli:boss` -> Conflict with 0 Oracle calls + tier1 trace.
    let conflict_commit = make_commit(2, &["kernel:channel:cli:boss"], "sent urgent notice");
    let conflict_verdict = arbiter
        .check_validation(
            "arbiter",
            None,
            &cfg,
            &[conflict_commit],
            &candidate,
            &CancelToken::new(),
        )
        .await?;
    assert_eq!(conflict_verdict, ValidationVerdict::Conflict);
    assert!(
        h.oracle.recorded_requests().is_empty(),
        "Tier-1 structural conflict must not invoke Tier-2 Oracle"
    );
    let traces = h
        .telemetry
        .query_traces(0, i64::MAX, Some("foreground.arbiter_decision"), 10)
        .await?;
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].payload["tier"], "tier1");
    assert_eq!(traces[0].payload["verdict"], "conflict");
    Ok(())
}

#[tokio::test]
async fn tier2_arrival_classifies_independent_vs_coalesce_and_filters_phantom_revocations()
-> TestResult {
    let h = TestHarness::new();
    let arbiter = make_arbiter(&h);
    let cfg = ForegroundConcurrencyConfig::default();
    let active = sample_boss_footprint()?;

    // 1. Unrelated arrival -> Commute.
    h.oracle.push_step(
        "generate:arbiter",
        ScriptedStep::turn(text_turn(
            r#"{"conflict_probability": 0.08, "revoked_call_ids": ["c1"], "reason": "unrelated weather check"}"#,
        )),
    );
    let commute = arbiter
        .check_arrival(
            "arbiter",
            None,
            &cfg,
            &make_envelope("明天北京天气怎么样")?,
            &active,
            &CancelToken::new(),
        )
        .await?;
    assert_eq!(commute, ArrivalVerdict::Commute);

    // 2. Mid-flight revision -> Coalesce with phantom IDs stripped cleanly.
    h.oracle.push_step(
        "generate:arbiter",
        ScriptedStep::turn(text_turn(
            r#"{"conflict_probability": 0.94, "revoked_call_ids": ["c1", "invented_id"], "reason": "cancels boss send"}"#,
        )),
    );
    let coalesce = arbiter
        .check_arrival(
            "arbiter",
            None,
            &cfg,
            &make_envelope("算了别发给老板了，只通知 bot_1")?,
            &active,
            &CancelToken::new(),
        )
        .await?;
    assert_eq!(
        coalesce,
        ArrivalVerdict::Coalesce {
            revoked_call_ids: BTreeSet::from(["c1".to_owned()])
        }
    );

    // Verify private reasoning never leaked into the Tier-2 arbiter prompt.
    let reqs = h.oracle.recorded_requests();
    assert_eq!(reqs.len(), 2);
    for req in &reqs {
        assert!(req.is_generate);
        let serialized = format!("{:?}", req.items);
        assert!(!serialized.contains("PRIVATE_REASONING_NEVER_SENT_TO_ARBITER"));
    }
    Ok(())
}

#[tokio::test]
async fn asymmetric_thresholds_dispatch_parallel_on_arrival_yet_block_risky_commit() -> TestResult {
    let h = TestHarness::new();
    let arbiter = make_arbiter(&h);
    let cfg = ForegroundConcurrencyConfig {
        arrival_conflict_threshold: 0.80,
        validation_conflict_threshold: 0.05,
        ..ForegroundConcurrencyConfig::default()
    };
    let active = sample_boss_footprint()?;
    let pref_commit = make_commit(5, &[], "input: 以后给老板发英文 => reply: 好的");

    // Same moderate conflict_probability = 0.35:
    // - Arrival (0.35 <= 0.80) dispatches concurrently (Commute).
    // - Validation (0.35 > 0.05) blocks commit fail-closed (Conflict) and meters Usage.
    h.oracle.push_step(
        "generate:arbiter",
        ScriptedStep::turn(text_turn(
            r#"{"conflict_probability": 0.35, "revoked_call_ids": [], "reason": "ambiguous overlap"}"#,
        )),
    );
    h.oracle.push_step(
        "generate:arbiter",
        ScriptedStep::turn(text_turn(
            r#"{"conflict_probability": 0.35, "reason": "possible language preference impact"}"#,
        )),
    );

    let arr = arbiter
        .check_arrival(
            "arbiter",
            None,
            &cfg,
            &make_envelope("顺便提醒我下周开会")?,
            &active,
            &CancelToken::new(),
        )
        .await?;
    let val = arbiter
        .check_validation(
            "arbiter",
            None,
            &cfg,
            &[pref_commit],
            &active,
            &CancelToken::new(),
        )
        .await?;
    assert_eq!(arr, ArrivalVerdict::Commute);
    assert_eq!(val, ValidationVerdict::Conflict);

    let usage_rows = h.telemetry.query_usage(0, i64::MAX, None, 10).await?;
    assert!(
        usage_rows
            .iter()
            .any(|r| r.caller == "kernel:arbiter:arrival")
    );
    assert!(
        usage_rows
            .iter()
            .any(|r| r.caller == "kernel:arbiter:validation")
    );
    Ok(())
}

#[tokio::test]
async fn arbiter_fails_closed_on_oracle_error_bad_json_and_timeout_but_propagates_cancel()
-> TestResult {
    let h = TestHarness::new();
    let arbiter = make_arbiter(&h).with_timeout(Duration::from_millis(25));
    let cfg = ForegroundConcurrencyConfig::default();
    let active = sample_boss_footprint()?;
    let pref_commit = make_commit(5, &[], "conversational preference update");

    // 1. Oracle transport error -> Fail-Closed ValidationVerdict::Conflict.
    h.oracle.push_step(
        "generate:arbiter",
        ScriptedStep::Fail(KernelError::oracle(
            OracleErrorKind::RateLimited {
                retry_after_ms: None,
            },
            "429 busy",
        )),
    );
    assert_eq!(
        arbiter
            .check_validation(
                "arbiter",
                None,
                &cfg,
                std::slice::from_ref(&pref_commit),
                &active,
                &CancelToken::new()
            )
            .await?,
        ValidationVerdict::Conflict
    );

    // 2. Malformed / out-of-range JSON -> Fail-Closed Coalesce { empty } (preserves B_u).
    h.oracle.push_step(
        "generate:arbiter",
        ScriptedStep::turn(text_turn(r#"{"conflict_probability": 1.8}"#)),
    );
    assert_eq!(
        arbiter
            .check_arrival(
                "arbiter",
                None,
                &cfg,
                &make_envelope("follow up")?,
                &active,
                &CancelToken::new()
            )
            .await?,
        ArrivalVerdict::Coalesce {
            revoked_call_ids: BTreeSet::new()
        }
    );

    // 3. Arbiter timeout (25ms) -> Fail-Closed Conflict without failing caller.
    let gate_release = Arc::new(Notify::new());
    h.oracle.push_step(
        "generate:arbiter",
        ScriptedStep::Gated {
            started: None,
            release: Arc::clone(&gate_release),
            turn: text_turn(r#"{"conflict_probability": 0.0}"#),
        },
    );
    assert_eq!(
        arbiter
            .check_validation(
                "arbiter",
                None,
                &cfg,
                std::slice::from_ref(&pref_commit),
                &active,
                &CancelToken::new()
            )
            .await?,
        ValidationVerdict::Conflict
    );

    // 4. Cooperative caller CancelToken -> propagates Err(KernelError::Cancelled), never Fail-Closed!
    let pre_cancelled = CancelToken::new();
    pre_cancelled.cancel();
    let err = arbiter
        .check_validation(
            "arbiter",
            None,
            &cfg,
            &[pref_commit],
            &active,
            &pre_cancelled,
        )
        .await
        .err()
        .ok_or("expected Cancelled on pre-cancelled token")?;
    assert!(matches!(err, KernelError::Cancelled));

    let fallback_traces = h
        .telemetry
        .query_traces(0, i64::MAX, Some("foreground.arbiter_decision"), 10)
        .await?;
    assert!(
        fallback_traces
            .iter()
            .filter(|t| t.payload["tier"] == "fallback")
            .count()
            >= 3
    );
    Ok(())
}

#[tokio::test]
async fn arbiter_forwards_explicit_reasoning_effort_without_hardcoded_off() -> TestResult {
    let h = TestHarness::new();
    let arbiter = make_arbiter(&h);
    let cfg = ForegroundConcurrencyConfig::default();
    let active = sample_boss_footprint()?;
    let commit = make_commit(1, &[], "note");

    let mut thinking_spec = ModelSpec::fallback("flash-think");
    thinking_spec.supports_reasoning = Some(true);
    h.oracle
        .set_model_override("flash-think", Some(thinking_spec));

    for _ in 0..3 {
        h.oracle.push_step(
            "generate:flash-think",
            ScriptedStep::turn(text_turn(r#"{"conflict_probability": 0.01}"#)),
        );
    }

    assert_eq!(
        arbiter
            .check_validation(
                "flash-think",
                None,
                &cfg,
                std::slice::from_ref(&commit),
                &active,
                &CancelToken::new()
            )
            .await?,
        ValidationVerdict::Commute
    );
    assert_eq!(
        arbiter
            .check_validation(
                "flash-think",
                Some(ReasoningEffort::Off),
                &cfg,
                std::slice::from_ref(&commit),
                &active,
                &CancelToken::new()
            )
            .await?,
        ValidationVerdict::Commute
    );
    assert_eq!(
        arbiter
            .check_validation(
                "flash-think",
                Some(ReasoningEffort::Low),
                &cfg,
                &[commit],
                &active,
                &CancelToken::new()
            )
            .await?,
        ValidationVerdict::Commute
    );

    let reqs = h.oracle.recorded_requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].reasoning_effort, None);
    assert_eq!(reqs[1].reasoning_effort, Some(ReasoningEffort::Off));
    assert_eq!(reqs[2].reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(
        reqs[0].max_tokens, None,
        "arbiter must leave max_tokens unset so providers apply native output limits without mid-JSON truncation"
    );
    Ok(())
}
