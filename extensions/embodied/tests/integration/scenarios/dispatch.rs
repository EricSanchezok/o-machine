// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, ActiveExecution, BodyExecutePayload, BodyTransportSpec, BodyUpsertRequest,
    CerebellumProtocol, CerebellumUpsertRequest, DEFAULT_EMBODIED_GROUP,
    EmbodiedControlClient as _, EmbodiedRuntimeConfig, HysteresisDecisionKind, SessionState,
    SessionTraceRequest, TOOL_ATTACH, TOOL_SET_DIRECTIVE, TOOL_STOP,
};
use proto::capability::{CapabilityCall, encode_remote_capability_name};
use proto::control::BotSpawnRequest;
use proto::event::Part;
use serde_json::{Map, json};
use tempfile::tempdir;

use crate::harness::{
    EmbodiedHarness, MockCerebellumConfig, MockCerebellumServer, MockWsBody, TestResult,
    make_handshake, wait_until,
};

use crate::harness::coordination::simple_perception;

/// Scenarios 1 & 2:
/// - `directive_revision` staleness drop when slow Cerebellum returns after `stop` / new directive
/// - Single in-flight backpressure + Latest-Wins (15 burst frames -> zero backlog, consumes latest)
/// - Discrete hysteresis (`HeldByCommitWindow`, `HeldByNonInterruptible`) + `preempt_hysteresis`
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_1_and_2_stale_revision_backpressure_and_hysteresis() -> TestResult {
    let tmp = tempdir()?;
    let cfg = EmbodiedRuntimeConfig {
        default_max_rate_hz: 20,
        default_switch_margin: 0.25,
        default_min_commit_ms: 500,
        default_cerebellum_timeout_ms: 2_000,
        ..EmbodiedRuntimeConfig::default()
    };

    let harness = EmbodiedHarness::start(tmp.path(), cfg).await?;
    let cereb_cfg = MockCerebellumConfig::default();
    let mock_cereb = MockCerebellumServer::start(cereb_cfg.clone()).await?;

    // Register local DecisionEvaluate cerebellum + body + mint Bearer token.
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "djev_fast".to_owned(),
            display_name: Some("Mock DJev".to_owned()),
            protocol: CerebellumProtocol::DecisionEvaluate,
            endpoint: Some(mock_cereb.base_url.clone()),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("djev-secret-key".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: Some(ActionMode::DiscreteChoice),
        })
        .await?;

    let probe = harness.admin.embodied_cerebellum_test("djev_fast").await?;
    assert!(probe.ok, "probe failed: {}", probe.message);

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "body_hyst".to_owned(),
            display_name: Some("Hysteresis Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("djev_fast".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("body_hyst")
        .await?;

    let body = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "body_hyst",
            false,
            vec![ActionMode::DiscreteChoice],
            Vec::new(),
        ),
    )
    .await?;

    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("body_hyst")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    // Spawn specialist Bot that attaches and sets a directive.
    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    let cap_stop =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_STOP);

    harness.oracle.push_turn(vec![
        CapabilityCall::new("c1", cap_attach, json!({ "body_id": "body_hyst" })),
        CapabilityCall::new(
            "c2",
            cap_dir.clone(),
            json!({ "intent": "Move forward smoothly" }),
        ),
    ]);

    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("embodied-pilot", "Drive body_hyst")
                .with_parts(vec![Part::text("Attach and start moving.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // --- Part A: Hysteresis commit window & non-interruptible hold + preempt_hysteresis ---
    // Cerebellum prefers opt_b (0.55) over active opt_a (0.45): margin 0.10 < switch_margin 0.25!
    *cereb_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_b".to_owned();
    *cereb_cfg
        .probabilities
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        BTreeMap::from([("opt_b".to_owned(), 0.55), ("opt_a".to_owned(), 0.45)]);
    body.send_perception(simple_perception(
        1,
        "running opt_a within commit window",
        Some(ActiveExecution {
            action_id: "opt_a".to_owned(),
            elapsed_ms: 100,
            progress: Some(0.2),
            interruptible: true,
            stalled: false,
        }),
    ))
    .await?;

    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_trace(&SessionTraceRequest {
                    body_id: "body_hyst".to_owned(),
                    limit: Some(10),
                    after_step_sequence: None,
                })
                .await
                .is_ok_and(|t| !t.entries.is_empty())
        })
        .await
    );
    let trace1 = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "body_hyst".to_owned(),
            limit: Some(10),
            after_step_sequence: None,
        })
        .await?;
    assert_eq!(
        trace1
            .entries
            .last()
            .ok_or("missing trace entry")?
            .disposition,
        HysteresisDecisionKind::HeldByCommitWindow
    );
    assert!(
        body.executes.lock().await.is_empty(),
        "held tick must not execute"
    );

    // Now test `preempt_hysteresis == true` even when active_execution is NOT interruptible!
    *cereb_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_escape".to_owned();
    *cereb_cfg
        .probabilities
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        BTreeMap::from([("opt_escape".to_owned(), 0.95), ("opt_a".to_owned(), 0.05)]);
    body.send_perception(simple_perception(
        2,
        "non-interruptible action active, emergency option available",
        Some(ActiveExecution {
            action_id: "opt_a".to_owned(),
            elapsed_ms: 50,
            progress: Some(0.1),
            interruptible: false,
            stalled: false,
        }),
    ))
    .await?;

    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body.executes.lock().await.is_empty()
        })
        .await
    );
    {
        let execs = body.executes.lock().await;
        assert_eq!(execs.len(), 1);
        assert_eq!(execs[0].source_perception_sequence, 2);
        assert_eq!(execs[0].control_revision, 0);
        match &execs[0].payload {
            BodyExecutePayload::Discrete {
                option_id,
                axis_choices,
                ..
            } => {
                assert_eq!(option_id, "opt_escape");
                // Verify dynamic Body-declared decision axis was evaluated and passed through!
                assert!(axis_choices.contains_key("speed_mode"));
            }
            other @ BodyExecutePayload::ActionChunk { .. } => {
                panic!("expected Discrete payload, got {other:?}")
            }
        }
    }

    // --- Part B1: Stale directive_revision drop when slow Cerebellum returns after `stop` ---
    *cereb_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_a".to_owned();
    *cereb_cfg
        .probabilities
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        BTreeMap::from([("opt_a".to_owned(), 0.92), ("opt_b".to_owned(), 0.08)]);

    let (step10_entered, step10_release) = cereb_cfg.arm_step_gate().await;
    body.send_perception(simple_perception(10, "slow tick 10", None))
        .await?;
    // Deterministically wait until tick 10 enters the remote Cerebellum HTTP call, then issue Bot `stop`!
    tokio::time::timeout(Duration::from_secs(5), step10_entered).await??;
    let completed_before_stop = cereb_cfg.step_responses_completed.load(Ordering::Acquire);
    let exec_count_before_stop = body.executes.lock().await.len();

    harness.oracle.push_turn(vec![CapabilityCall::new(
        "c3",
        cap_stop,
        json!({ "reason": "preempt slow step" }),
    )]);
    harness
        .admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Stop now.")],
            priority: proto::event::Priority::Urgent,
            idempotency_key: None,
        })
        .await?;
    let _ = harness.wait_bot_call_idle(&bot.id, "c3").await?;

    // Release the held Cerebellum handler and synchronize across handler exit, perception
    // ingestion, and a reverse-WS sense roundtrip so any errant body.execute would be observed.
    let _ = step10_release.send(());
    assert!(
        wait_until(Duration::from_secs(5), || async {
            cereb_cfg.step_responses_completed.load(Ordering::Acquire) > completed_before_stop
        })
        .await,
        "held cerebellum handler must finish after release"
    );
    body.send_perception(simple_perception(11, "post-stop fence frame", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("body_hyst")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 11)
        })
        .await
    );
    let _ = harness
        .admin
        .embodied_body_sense(&om_ext_embodied::BodySenseRpcRequest {
            body_id: "body_hyst".to_owned(),
            include_media: false,
            stream_ids: Vec::new(),
        })
        .await?;
    assert_eq!(
        body.executes.lock().await.len(),
        exec_count_before_stop,
        "stale slow cerebellum response must never emit body.execute after stop"
    );

    // --- Part B2: Single in-flight Latest-Wins backpressure (15-frame burst -> jumps to seq=35) ---
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "c4",
        cap_dir,
        json!({ "intent": "Resume and track latest perception" }),
    )]);
    harness
        .admin
        .bots()
        .talk(&proto::control::BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Resume.")],
            priority: proto::event::Priority::High,
            idempotency_key: None,
        })
        .await?;
    let _ = harness.wait_bot_call_idle(&bot.id, "c4").await?;

    // Send seq=20 (holds inside Cerebellum HTTP call), then burst seq=21..=35 while in flight!
    let (step20_entered, step20_release) = cereb_cfg.arm_step_gate().await;
    body.send_perception(simple_perception(20, "in-flight seed frame", None))
        .await?;
    tokio::time::timeout(Duration::from_secs(5), step20_entered).await??;
    for seq in 21..=35 {
        body.send_perception(simple_perception(seq, &format!("burst frame {seq}"), None))
            .await?;
    }
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("body_hyst")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 35)
        })
        .await,
        "burst frames 21..=35 must reach perception slot before releasing in-flight step 20"
    );
    let _ = step20_release.send(());

    assert!(
        wait_until(Duration::from_secs(5), || async {
            body.executes.lock().await.len() >= exec_count_before_stop + 2
        })
        .await
    );
    let trace_after = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "body_hyst".to_owned(),
            limit: Some(50),
            after_step_sequence: None,
        })
        .await?;
    let last_entry = trace_after.entries.last().ok_or("missing last trace")?;
    assert_eq!(
        last_entry.perception_sequence, 35,
        "Latest-Wins must jump directly to newest burst frame (seq=35) with zero backlog"
    );

    // --- Part C: Gate-2 High-Entropy Escalation wakes Bot and halts Cerebellum ---
    *cereb_cfg
        .probabilities
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        BTreeMap::from([("opt_a".to_owned(), 0.50), ("opt_b".to_owned(), 0.50)]);
    body.send_perception(simple_perception(40, "uncertain tick 1", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_trace(&SessionTraceRequest {
                    body_id: "body_hyst".to_owned(),
                    limit: Some(50),
                    after_step_sequence: None,
                })
                .await
                .is_ok_and(|t| t.entries.iter().any(|e| e.perception_sequence == 40))
        })
        .await,
        "uncertain tick 1 (seq=40) must complete before sending tick 2"
    );
    body.send_perception(simple_perception(41, "uncertain tick 2", None))
        .await?;

    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("body_hyst")
                .await
                .is_ok_and(|s| s.total_escalations >= 1 && s.state == SessionState::ReadyIdle)
        })
        .await,
        "2 consecutive high-entropy ticks must trigger Gate-2 escalation and halt Cerebellum"
    );

    body.disconnect().await;
    mock_cereb.shutdown().await;
    harness.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn scenario_16_temporal_cue_merge_trajectory_memory_and_axis_hysteresis() -> TestResult {
    let dir = tempfile::tempdir()?;
    let harness = EmbodiedHarness::start(dir.path(), EmbodiedRuntimeConfig::default()).await?;

    let cereb_cfg = MockCerebellumConfig::default();
    let mock_cereb = MockCerebellumServer::start(cereb_cfg.clone()).await?;
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "s16_djev".to_owned(),
            display_name: Some("S16 DJev".to_owned()),
            protocol: CerebellumProtocol::DecisionEvaluate,
            endpoint: Some(mock_cereb.base_url.clone()),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: serde_json::Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "s16_body".to_owned(),
            display_name: Some("S16 Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("s16_djev".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness.admin.embodied_body_token_create("s16_body").await?;
    let mut hs = make_handshake(
        "s16_body",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.decision_axes = vec![om_ext_embodied::DecisionAxisSpec {
        name: "gaze".to_owned(),
        instructions: "Choose gaze".to_owned(),
        choices: BTreeMap::from([
            ("natural".to_owned(), "Natural baseline gaze".to_owned()),
            ("sight_a".to_owned(), "Look at sight A".to_owned()),
        ]),
        min_hold_ms: Some(10_000),
        switch_margin: Some(0.25),
    }];
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("s16_body")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    harness.oracle.push_turn(vec![
        CapabilityCall::new(
            "s16_attach",
            encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH),
            json!({ "body_id": "s16_body" }),
        ),
        CapabilityCall::new(
            "s16_dir",
            encode_remote_capability_name(
                &harness.ext_source,
                DEFAULT_EMBODIED_GROUP,
                TOOL_SET_DIRECTIVE,
            ),
            json!({ "body_id": "s16_body", "intent": "Walk naturally" }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("s16-bot", "Test axis hysteresis and cues")
                .with_parts(vec![Part::text("Attach s16_body and walk.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // Tick 1: commit gaze = "natural".
    cereb_cfg
        .axis_answers
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "gaze".to_owned(),
            (
                "natural".to_owned(),
                BTreeMap::from([("natural".to_owned(), 0.70), ("sight_a".to_owned(), 0.30)]),
            ),
        );
    body.send_perception(simple_perception(1, "Walking along path", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body.executes.lock().await.is_empty()
        })
        .await
    );
    {
        let cmds = body.executes.lock().await;
        let BodyExecutePayload::Discrete { axis_choices, .. } = &cmds[0].payload else {
            panic!("expected discrete payload");
        };
        assert_eq!(
            axis_choices.get("gaze").map(String::as_str),
            Some("natural")
        );
    }

    // Tick 2: weak coin-flip toward "sight_a" (0.55 vs 0.45 -> margin 0.10 < 0.25) inside 10s hold
    // MUST hold "natural", AND second DJev prompt MUST contain compressed Recent Decisions!
    // Also test cross-frame cue preservation by delaying tick 2 slightly while pushing seq 2 + seq 3.
    cereb_cfg
        .axis_answers
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "gaze".to_owned(),
            (
                "sight_a".to_owned(),
                BTreeMap::from([("natural".to_owned(), 0.45), ("sight_a".to_owned(), 0.55)]),
            ),
        );
    let mut p2 = simple_perception(2, "Walking past oak", None);
    p2.cues.push(om_ext_embodied::SensoryCue {
        source: "minecraft_audio".to_owned(),
        text: "creeper hiss 6m behind".to_owned(),
        age_ms: 80,
    });
    let mut p3 = simple_perception(3, "Walking past river", None);
    p3.cues.push(om_ext_embodied::SensoryCue {
        source: "minecraft_world".to_owned(),
        text: "river ahead".to_owned(),
        age_ms: 40,
    });
    // Hold p2 on a Cerebellum barrier while pushing p3 (with cue "river ahead") and cue-less p4
    // so p3 is deterministically overwritten in the Latest-Wins slot and its cue merges into p4!
    let (p2_entered, p2_release) = cereb_cfg.arm_step_gate().await;
    body.send_perception(p2).await?;
    tokio::time::timeout(Duration::from_secs(5), p2_entered).await??;
    body.send_perception(p3).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("s16_body")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 3)
        })
        .await,
        "p3 must reach perception slot while p2 is held"
    );
    let mut p4 = simple_perception(4, "Still walking", None);
    p4.cues.clear();
    body.send_perception(p4).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("s16_body")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 4)
        })
        .await,
        "cue-less p4 must overwrite p3 in perception slot while p2 is held"
    );
    let _ = p2_release.send(());

    assert!(
        wait_until(Duration::from_secs(5), || async {
            body.executes.lock().await.len() >= 3 && cereb_cfg.step_requests.lock().await.len() >= 3
        })
        .await
    );
    {
        let cmds = body.executes.lock().await;
        let BodyExecutePayload::Discrete { axis_choices, .. } = &cmds[1].payload else {
            panic!("expected discrete payload");
        };
        assert_eq!(
            axis_choices.get("gaze").map(String::as_str),
            Some("natural"),
            "weak coin-flip inside min_hold_ms must keep committed axis value"
        );
    }
    {
        let reqs = cereb_cfg.step_requests.lock().await;
        assert!(reqs.len() >= 3);
        let all_suffixes: String = reqs
            .iter()
            .filter_map(|r| r.get("suffix").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all_suffixes.contains("Recent Decisions (oldest -> newest):"),
            "expected compressed recent decisions in DJev prompt suffix, got: {all_suffixes}"
        );
        assert!(
            all_suffixes.contains("creeper hiss 6m behind"),
            "expected p2 sensory cue in DJev prompt suffix: {all_suffixes}"
        );
        let last_suffix = reqs
            .last()
            .and_then(|r| r.get("suffix"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        assert!(
            last_suffix.contains("river ahead"),
            "transient cue from skipped p3 must be preserved across Latest-Wins overwrite into p4: {last_suffix}"
        );
    }

    // Tick 3: strong confident switch to "sight_a" (0.85 vs 0.15 -> margin 0.70 >= 0.25) MUST switch immediately!
    let prev_exec_count = body.executes.lock().await.len();
    cereb_cfg
        .axis_answers
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            "gaze".to_owned(),
            (
                "sight_a".to_owned(),
                BTreeMap::from([("natural".to_owned(), 0.15), ("sight_a".to_owned(), 0.85)]),
            ),
        );
    body.send_perception(simple_perception(5, "Clear landmark ahead", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.len() > prev_exec_count
        })
        .await
    );
    {
        let cmds = body.executes.lock().await;
        let last = cmds.last().ok_or("missing final execute command")?;
        let BodyExecutePayload::Discrete { axis_choices, .. } = &last.payload else {
            panic!("expected discrete payload");
        };
        assert_eq!(
            axis_choices.get("gaze").map(String::as_str),
            Some("sight_a"),
            "high-margin axis switch must break min_hold_ms immediately"
        );
    }

    body.disconnect().await;
    mock_cereb.shutdown().await;
    harness.shutdown().await;
    Ok(())
}

/// Scenario 36: Hysteresis-rejected options (`HeldByNonInterruptible` / `HeldByCommitWindow`) must
/// NEVER overwrite `CommittedDecision` for steady-state continuation or inflate
/// `recent_trajectory_runs` (`recent_steps`); only `Executed` and `Preempted` ticks qualify.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn scenario_36_hysteresis_rejected_never_commits_steady_state_or_trajectory_runs()
-> TestResult {
    let tmp = tempdir()?;
    let cfg = EmbodiedRuntimeConfig {
        default_max_rate_hz: 20,
        default_switch_margin: 0.40,
        default_min_commit_ms: 5_000,
        ..EmbodiedRuntimeConfig::default()
    };
    let harness = EmbodiedHarness::start(tmp.path(), cfg).await?;
    let cereb_cfg = MockCerebellumConfig::default();
    let mock_cereb = MockCerebellumServer::start(cereb_cfg.clone()).await?;

    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "custom_hyst".to_owned(),
            display_name: Some("Mock Custom Hysteresis".to_owned()),
            protocol: CerebellumProtocol::HttpCustom,
            endpoint: Some(format!("{}/custom", mock_cereb.base_url)),
            model: None,
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: None,
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: Some(ActionMode::DiscreteChoice),
        })
        .await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "hyst_guard".to_owned(),
            display_name: Some("Hysteresis Guard Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("custom_hyst".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(20),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("hyst_guard")
        .await?;
    let body = MockWsBody::connect(
        harness.ws_addr,
        &tok.bearer_token,
        make_handshake(
            "hyst_guard",
            false,
            vec![ActionMode::DiscreteChoice],
            Vec::new(),
        ),
    )
    .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_body_get("hyst_guard")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_dir = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![
        CapabilityCall::new("h1", cap_attach, json!({ "body_id": "hyst_guard" })),
        CapabilityCall::new(
            "h2",
            cap_dir,
            json!({ "body_id": "hyst_guard", "intent": "Hold steady safely" }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new(
                "hyst-guard-bot",
                "Verify hysteresis commit & trajectory guard",
            )
            .with_parts(vec![Part::text("Attach and start.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    // Tick 1: opt_a executes cleanly.
    *cereb_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_a".to_owned();
    body.send_perception(simple_perception(1, "initial idle state", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body.executes.lock().await.is_empty()
        })
        .await
    );

    // Ticks 2..=5: Body is running non-interruptible `opt_a`, while Cerebellum repeatedly proposes
    // `opt_b`. Every tick must be `HeldByNonInterruptible`, must NOT enter steady-state coasting
    // on `opt_b`, and must NEVER inject `opt_b` into `recent_steps`.
    *cereb_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_b".to_owned();
    for seq in 2..=5 {
        let mut frame = simple_perception(
            seq,
            "holding non-interruptible opt_a",
            Some(ActiveExecution {
                action_id: "opt_a".to_owned(),
                elapsed_ms: 100,
                progress: Some(0.4),
                interruptible: false,
                stalled: false,
            }),
        );
        // Keep substantive state identical across ticks 2..=5 to prove steady-state continuation
        // would have falsely coasted if HeldByNonInterruptible had updated CommittedDecision.
        frame.state = json!({ "phase": "steady_non_interruptible" });
        body.send_perception(frame).await?;
        assert!(
            wait_until(Duration::from_secs(3), || async {
                cereb_cfg.step_requests.lock().await.len() >= usize::try_from(seq).unwrap_or(0)
            })
            .await,
            "hysteresis-rejected tick {seq} must still evaluate remote cerebellum (never coast on rejected opt_b)"
        );
    }

    assert_eq!(
        body.executes.lock().await.len(),
        1,
        "hysteresis-rejected opt_b must never dispatch body.execute or steady-state keepalive"
    );
    let snap_after_held = harness.admin.embodied_session_inspect("hyst_guard").await?;
    assert_eq!(
        snap_after_held.steady_state_continued_ticks, 0,
        "hysteresis-rejected options must never enter steady-state continuation"
    );

    {
        let reqs = cereb_cfg.step_requests.lock().await;
        let last_req = reqs
            .last()
            .ok_or("expected recorded cerebellum step request")?;
        let recent_steps = last_req
            .get("recent_steps")
            .and_then(serde_json::Value::as_array)
            .ok_or("expected recent_steps array on custom step request")?;
        assert_eq!(
            recent_steps.len(),
            1,
            "only executed opt_a should appear: {recent_steps:?}"
        );
        assert_eq!(
            recent_steps[0]
                .get("action_id")
                .and_then(serde_json::Value::as_str),
            Some("opt_a")
        );
        assert_eq!(
            recent_steps[0]
                .get("tick_count")
                .and_then(serde_json::Value::as_u64),
            Some(1),
            "held ticks must not inflate trajectory run counts"
        );
    }

    // Tick 6: Urgent preempt (`opt_escape`) MUST execute AND appear in Tick 7's `recent_steps`.
    *cereb_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "opt_escape".to_owned();
    body.send_perception(simple_perception(
        6,
        "urgent hazard while running opt_a",
        Some(ActiveExecution {
            action_id: "opt_a".to_owned(),
            elapsed_ms: 150,
            progress: Some(0.5),
            interruptible: false,
            stalled: false,
        }),
    ))
    .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.iter().any(|e| {
                matches!(&e.payload, BodyExecutePayload::Discrete { option_id, .. } if option_id == "opt_escape")
            })
        })
        .await,
        "Preempted opt_escape must execute"
    );

    body.send_perception(simple_perception(7, "post-escape observation", None))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            cereb_cfg.step_requests.lock().await.len() >= 7
        })
        .await
    );
    {
        let reqs = cereb_cfg.step_requests.lock().await;
        let seventh_step = reqs.get(6).ok_or("expected 7th cerebellum step request")?;
        let recent_steps = seventh_step
            .get("recent_steps")
            .and_then(serde_json::Value::as_array)
            .ok_or("expected recent_steps on tick 7")?;
        let ids: Vec<&str> = recent_steps
            .iter()
            .filter_map(|r| r.get("action_id").and_then(serde_json::Value::as_str))
            .collect();
        assert_eq!(
            ids,
            vec!["opt_a", "opt_escape"],
            "recent_steps must record only Executed and Preempted actions, never held opt_b"
        );
    }

    body.disconnect().await;
    mock_cereb.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
