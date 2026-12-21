// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::capability::Caller;
use om_ext_embodied::{
    ActionMode, BodyPerceptionFrame, BodyTransportSpec, BodyUpsertRequest, CerebellumProtocol,
    CerebellumUpsertRequest, DEFAULT_EMBODIED_GROUP, DiscreteOption, EmbodiedControlClient as _,
    EmbodiedRuntimeConfig, HysteresisDecisionKind, SessionTraceRequest, TOOL_ATTACH,
    TOOL_SET_DIRECTIVE,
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

/// Verifies ADR 0044 + ADR 0048 domain-agnostic 3-tick steady-state decision continuation:
/// 1. 3 consecutive frames with identical substantive context (despite ticking clocks, `t=`,
///    `~Ns` countdowns, `revision`, `time_of_day`, `age_ms`, `elapsed_ms`, `despawn_eta_s`,
///    `directive_ttl_remaining_s`, `look_angles_radians`, gravity-floor `velocity.y` dust, and
///    axis duration text) invoke the remote Cerebellum 3 times.
/// 2. Frames 4..=7 enter `SteadyStateContinued`: zero additional remote Cerebellum calls,
///    exactly one `SteadyStateContinued` trace entry (zero trace-ring flood), local keepalive
///    `body.execute` dispatched on entry, and `steady_state_continued_ticks >= 4`.
/// 3. Frame 8 introduces a substantive state shift (`+0.3m` position change) and wakes the
///    remote Cerebellum immediately.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn steady_state_decision_continuation_and_wakeup() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    let djev_cfg = MockCerebellumConfig::default();
    let djev_server = MockCerebellumServer::start(djev_cfg.clone()).await?;
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "openrouter_steady".to_owned(),
            display_name: Some("Steady OpenRouter".to_owned()),
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(format!("{}/api/alpha/decisions", djev_server.base_url)),
            model: Some("liquid/d1.3-ultra".to_owned()),
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("or_test_key".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "steady_bot".to_owned(),
            display_name: Some("Steady Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("openrouter_steady".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(50),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("steady_bot")
        .await?;

    let mut hs = make_handshake(
        "steady_bot",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.supports_projection_context = true;
    hs.decision_axes = Vec::new();
    hs.escalation_codes = Vec::new();
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;

    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_body_get("steady_bot")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_directive = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![
        CapabilityCall::new("st_att", cap_attach, json!({ "body_id": "steady_bot" })),
        CapabilityCall::new(
            "st_dir",
            cap_directive,
            json!({ "body_id": "steady_bot", "intent": "Hold calmly outside the porch." }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("steady-brain", "Verify steady-state continuation")
                .with_parts(vec![Part::text("Attach and hold calmly.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    let dir_rev = harness
        .admin
        .embodied_session_inspect("steady_bot")
        .await?
        .directive_revision;

    let make_frame = |seq: u64, pos_x: f64| BodyPerceptionFrame {
        projection: Some(om_ext_embodied::BodyProjection {
            directive_revision: dir_rev,
            decision_axes: vec![om_ext_embodied::DecisionAxisSpec {
                name: "gaze".to_owned(),
                instructions: format!(
                    "Facing E for {:.1}s. Standing still.",
                    f64::from(u32::try_from(seq).unwrap_or(0)) * 0.5
                ),
                choices: BTreeMap::from([
                    ("natural".to_owned(), "Natural idle gaze".to_owned()),
                    ("keep".to_owned(), "Hold exact angle".to_owned()),
                ]),
                min_hold_ms: Some(2_500),
                switch_margin: Some(0.22),
            }],
            topics: BTreeMap::new(),
            suppress_confidence_escalation: true,
            request_directive_resume: false,
        }),
        control_revision: 0,
        sequence: seq,
        timestamp_ms: 1_796_740_000_000 + i64::try_from(seq).unwrap_or(0) * 500,
        summary_text: format!(
            "MC day(t={}) surface pos=(-612,153,-1645) hp=20/20 food=20/20 drop ~{}s",
            5_000 + seq * 10,
            300_u64.saturating_sub(seq)
        ),
        state: json!({
            "revision": seq,
            "directive_ttl_remaining_s": 60_u64.saturating_sub(seq),
            "despawn_eta_s": 300_u64.saturating_sub(seq),
            "self": {
                "pos": { "x": pos_x, "y": 153.0, "z": -1645.5 },
                "time_phase": "day",
                "time_of_day": 5_000 + seq * 10,
                "velocity": {
                    "x": 0.0,
                    "y": if seq.is_multiple_of(2) { -0.0784 } else { 0.0 },
                    "z": 0.0
                },
                "look_angles_radians": { "yaw": f64::from(u32::try_from(seq).unwrap_or(0)) * 0.03, "pitch": 0.0 },
                "movement": { "gaze_age_ms": seq * 500 }
            }
        }),
        tensors: Vec::new(),
        frames: Vec::new(),
        cues: vec![om_ext_embodied::SensoryCue {
            source: "minecraft_world".to_owned(),
            text: "calm breeze".to_owned(),
            age_ms: seq * 500,
        }],
        active_execution: Some(om_ext_embodied::ActiveExecution {
            action_id: "opt_a".to_owned(),
            elapsed_ms: seq * 500,
            progress: None,
            interruptible: true,
            stalled: false,
        }),
        options: vec![
            DiscreteOption {
                id: "opt_a".to_owned(),
                label: "Hold position".to_owned(),
                tags: vec!["hold".to_owned()],
                target_ref: None,
                interruptible: true,
                preempt_hysteresis: false,
                estimated_duration_ms: None,
            },
            DiscreteOption {
                id: "opt_b".to_owned(),
                label: format!("Recover drops (despawn ~{}s)", 300_u64.saturating_sub(seq)),
                tags: vec!["move".to_owned()],
                target_ref: None,
                interruptible: true,
                preempt_hysteresis: false,
                estimated_duration_ms: None,
            },
        ],
    };

    // 1. Send 3 unchanged frames (only volatile clocks/countdowns/ages/gravity dust tick) -> 3 remote calls.
    for seq in 1..=3_u64 {
        body.send_perception(make_frame(seq, -612.501)).await?;
        assert!(
            wait_until(Duration::from_secs(3), || async {
                djev_cfg.step_requests.lock().await.len() >= usize::try_from(seq).unwrap_or(0)
            })
            .await,
            "frame {seq} must evaluate remote cerebellum"
        );
    }
    assert_eq!(djev_cfg.step_requests.lock().await.len(), 3);

    // 2. Frames 4..=7 continue in steady state: zero extra remote calls, one entry trace, keepalive dispatched.
    let execs_before_coast = body.executes.lock().await.len();
    for seq in 4..=7_u64 {
        body.send_perception(make_frame(seq, -612.502)).await?;
        assert!(
            wait_until(Duration::from_secs(3), || async {
                harness
                    .admin
                    .embodied_session_inspect("steady_bot")
                    .await
                    .is_ok_and(|s| s.steady_state_continued_ticks >= seq - 3)
            })
            .await,
            "frame {seq} must coast in steady state"
        );
    }
    assert_eq!(
        djev_cfg.step_requests.lock().await.len(),
        3,
        "steady-state frames must make zero remote cerebellum calls"
    );
    assert!(
        body.executes.lock().await.len() > execs_before_coast,
        "steady-state entry must dispatch a local keepalive body.execute"
    );
    let trace = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "steady_bot".to_owned(),
            limit: Some(64),
            after_step_sequence: None,
        })
        .await?;
    let steady_entries: Vec<_> = trace
        .entries
        .iter()
        .filter(|e| e.disposition == HysteresisDecisionKind::SteadyStateContinued)
        .collect();
    assert_eq!(
        steady_entries.len(),
        1,
        "steady-state continuation must record exactly one entry trace without flooding the ring"
    );
    assert_eq!(steady_entries[0].latency_ms, 0);
    assert!(steady_entries[0].usage.is_none());
    assert_eq!(
        steady_entries[0].selected_option_id.as_deref(),
        Some("opt_a")
    );

    // 3. Frame 8 shifts position by +0.3m -> wakes remote cerebellum immediately.
    body.send_perception(make_frame(8, -612.2)).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 4
        })
        .await,
        "substantive position change must immediately wake remote cerebellum"
    );

    body.disconnect().await;
    djev_server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}

/// Verifies ADR 0048 single-option quiet continuation and event-driven smooth-cruise throttling:
/// 1. Single-option quiet (`options.len()==1`, 0 topics, 0 cues, multi-choice gaze axis):
///    1 remote call establishes the choice; subsequent frames with drifting background telemetry
///    coast locally (0 remote calls); adding a gaze choice or a 2nd option wakes in 0ms.
/// 2. Event-driven smooth cruise (`active_execution` progressing across frames, unchanged menu):
///    2 remote confirmations enter cruise throttling within `CRUISE_RECHECK_MS`; adding a new
///    option or a sensory cue immediately wakes remote evaluation in 0ms.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn single_option_quiet_and_event_driven_cruise_continuation() -> TestResult {
    let tmp = tempdir()?;
    let harness = EmbodiedHarness::start(tmp.path(), EmbodiedRuntimeConfig::default()).await?;

    let djev_cfg = MockCerebellumConfig::default();
    let djev_server = MockCerebellumServer::start(djev_cfg.clone()).await?;
    harness
        .admin
        .embodied_cerebellum_upsert(&CerebellumUpsertRequest {
            id: "openrouter_adr48".to_owned(),
            display_name: Some("ADR 0048 OpenRouter".to_owned()),
            protocol: CerebellumProtocol::OpenRouterDecisions,
            endpoint: Some(format!("{}/api/alpha/decisions", djev_server.base_url)),
            model: Some("liquid/d1.3-ultra".to_owned()),
            supported_action_modes: vec![ActionMode::DiscreteChoice],
            supports_vision: false,
            action_space_id: None,
            stateful_session: false,
            timeout_ms: Some(2_000),
            max_tokens: None,
            reasoning_effort: None,
            fallback_id: None,
            api_key: Some("or_test_key".to_owned()),
            clear_api_key: false,
            auth_header_name: None,
            extra: Map::new(),
            set_default_for_mode: None,
        })
        .await?;

    harness
        .admin
        .embodied_body_upsert(&BodyUpsertRequest {
            body_id: "cruise_bot".to_owned(),
            display_name: Some("Cruise Body".to_owned()),
            transport: BodyTransportSpec::ReverseWs,
            default_cerebellum_id: Some("openrouter_adr48".to_owned()),
            cerebellum_disabled: false,
            force_require_safety_unlock: false,
            hysteresis_override: None,
            max_rate_hz_override: Some(50),
            ..Default::default()
        })
        .await?;
    let tok = harness
        .admin
        .embodied_body_token_create("cruise_bot")
        .await?;

    let mut hs = make_handshake(
        "cruise_bot",
        false,
        vec![ActionMode::DiscreteChoice],
        Vec::new(),
    );
    hs.supports_projection_context = true;
    hs.decision_axes = Vec::new();
    hs.escalation_codes = Vec::new();
    let body = MockWsBody::connect(harness.ws_addr, &tok.bearer_token, hs).await?;

    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_body_get("cruise_bot")
                .await
                .is_ok_and(|b| b.online)
        })
        .await
    );

    let cap_attach =
        encode_remote_capability_name(&harness.ext_source, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let cap_directive = encode_remote_capability_name(
        &harness.ext_source,
        DEFAULT_EMBODIED_GROUP,
        TOOL_SET_DIRECTIVE,
    );
    harness.oracle.push_turn(vec![
        CapabilityCall::new("c48_att", cap_attach, json!({ "body_id": "cruise_bot" })),
        CapabilityCall::new(
            "c48_dir",
            cap_directive,
            json!({ "body_id": "cruise_bot", "intent": "Hold and then walk home smoothly." }),
        ),
    ]);
    let bot = harness
        .kernel
        .bots()
        .spawn(
            &BotSender::Agent(Caller::Foreground),
            BotSpawnRequest::new("cruise-brain", "Verify ADR 0048 continuation")
                .with_parts(vec![Part::text("Attach and proceed.")]),
        )
        .await?;
    let _ = harness.wait_bot_idle(&bot.id).await?;

    let dir_rev = harness
        .admin
        .embodied_session_inspect("cruise_bot")
        .await?
        .directive_revision;

    let make_opt = |id: &str, label: &str| DiscreteOption {
        id: id.to_owned(),
        label: label.to_owned(),
        tags: Vec::new(),
        target_ref: None,
        interruptible: true,
        preempt_hysteresis: false,
        estimated_duration_ms: None,
    };

    let make_quiet_frame =
        |seq: u64, mob_dist: f64, include_partner_gaze: bool, extra_opt: bool| {
            let mut gaze_choices = BTreeMap::from([
                ("natural".to_owned(), "Natural idle gaze".to_owned()),
                ("scan".to_owned(), "Scan horizon".to_owned()),
            ]);
            if include_partner_gaze {
                gaze_choices.insert("with_partner".to_owned(), "Look at partner".to_owned());
            }
            let mut options = vec![make_opt("hold_position", "Hold position")];
            if extra_opt {
                options.push(make_opt("eat_ration", "Eat ration"));
            }
            BodyPerceptionFrame {
                projection: Some(om_ext_embodied::BodyProjection {
                    directive_revision: dir_rev,
                    decision_axes: vec![om_ext_embodied::DecisionAxisSpec {
                        name: "gaze".to_owned(),
                        instructions: "Select gaze".to_owned(),
                        choices: gaze_choices,
                        min_hold_ms: None,
                        switch_margin: None,
                    }],
                    topics: BTreeMap::new(),
                    suppress_confidence_escalation: true,
                    request_directive_resume: false,
                }),
                control_revision: 0,
                sequence: seq,
                timestamp_ms: 1_796_750_000_000 + i64::try_from(seq).unwrap_or(0) * 500,
                summary_text: format!("Quiet hold; distant background entity at {mob_dist:.1}m"),
                state: json!({ "background_dist_m": mob_dist }),
                tensors: Vec::new(),
                frames: Vec::new(),
                cues: Vec::new(),
                active_execution: Some(om_ext_embodied::ActiveExecution {
                    action_id: "hold_position".to_owned(),
                    elapsed_ms: seq * 500,
                    progress: None,
                    interruptible: true,
                    stalled: false,
                }),
                options,
            }
        };

    // Part A1: Frame 1 evaluates remote once; Frames 2..=4 coast locally despite background drift.
    body.send_perception(make_quiet_frame(1, 16.2, false, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 1
        })
        .await
    );
    for (seq, dist) in [(2_u64, 16.8), (3_u64, 17.5), (4_u64, 18.4)] {
        body.send_perception(make_quiet_frame(seq, dist, false, false))
            .await?;
        assert!(
            wait_until(Duration::from_secs(3), || async {
                harness
                    .admin
                    .embodied_session_inspect("cruise_bot")
                    .await
                    .is_ok_and(|s| s.steady_state_continued_ticks >= seq - 1)
            })
            .await,
            "single-option quiet frame {seq} must coast locally"
        );
    }
    assert_eq!(
        djev_cfg.step_requests.lock().await.len(),
        1,
        "single-option quiet frames must make zero extra remote calls"
    );

    // Part A2: Adding a gaze choice wakes remote immediately (0ms).
    body.send_perception(make_quiet_frame(5, 18.5, true, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 2
        })
        .await,
        "new gaze choice must wake single-option quiet continuation immediately"
    );

    // Part A3: Adding a second option wakes remote immediately (0ms).
    body.send_perception(make_quiet_frame(6, 18.6, true, true))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 3
        })
        .await,
        "adding a second option must wake single-option quiet continuation immediately"
    );

    // Part B: Event-driven smooth cruise during active motion.
    *djev_cfg
        .selected_option
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "visit_home".to_owned();

    let make_cruise_frame = |seq: u64, pos_x: f64, with_hazard: bool, with_cue: bool| {
        let mut options = vec![
            make_opt("visit_home", &format!("Walk home ({:.1}m)", 30.0 - pos_x)),
            make_opt("hold_position", "Hold position"),
        ];
        if with_hazard {
            options.push(make_opt("engage_threat", "Engage nearby hostile"));
        }
        let cues = if with_cue {
            vec![om_ext_embodied::SensoryCue {
                source: "chat".to_owned(),
                text: "Partner: wait up!".to_owned(),
                age_ms: 50,
            }]
        } else {
            Vec::new()
        };
        BodyPerceptionFrame {
            projection: Some(om_ext_embodied::BodyProjection {
                directive_revision: dir_rev,
                decision_axes: Vec::new(),
                topics: BTreeMap::new(),
                suppress_confidence_escalation: true,
                request_directive_resume: false,
            }),
            control_revision: 0,
            sequence: seq,
            timestamp_ms: 1_796_750_010_000 + i64::try_from(seq).unwrap_or(0) * 500,
            summary_text: format!("Cruising home pos=({pos_x:.1},64,0)"),
            state: json!({ "self": { "pos": { "x": pos_x, "y": 64.0, "z": 0.0 } } }),
            tensors: Vec::new(),
            frames: Vec::new(),
            cues,
            active_execution: Some(om_ext_embodied::ActiveExecution {
                action_id: "visit_home".to_owned(),
                elapsed_ms: seq * 500,
                progress: None,
                interruptible: true,
                stalled: false,
            }),
            options,
        }
    };

    // Capture tick baseline BEFORE frames 7..=8 so zero HTTP RPC sits inside the 2s cruise window.
    let continued_before_cruise = harness
        .admin
        .embodied_session_inspect("cruise_bot")
        .await?
        .steady_state_continued_ticks;

    // Two consecutive moving frames establish cruise_streak == 2 (remote calls 4 and 5).
    body.send_perception(make_cruise_frame(7, 0.0, false, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 4
        })
        .await,
        "frame 7 expected step_requests=4, got={}, snap={:?}",
        djev_cfg.step_requests.lock().await.len(),
        harness.admin.embodied_session_inspect("cruise_bot").await
    );
    body.send_perception(make_cruise_frame(8, 2.0, false, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 5
        })
        .await,
        "frame 8 expected step_requests=5, got={}, trace={:?}",
        djev_cfg.step_requests.lock().await.len(),
        harness
            .admin
            .embodied_session_trace(&SessionTraceRequest {
                body_id: "cruise_bot".to_owned(),
                limit: Some(32),
                after_step_sequence: None,
            })
            .await
    );

    // Frames 9..=11 continue cruising within CRUISE_RECHECK_MS -> 0 extra remote calls!
    for (idx, (seq, x)) in [(9_u64, 4.0), (10_u64, 6.0), (11_u64, 8.0)]
        .into_iter()
        .enumerate()
    {
        body.send_perception(make_cruise_frame(seq, x, false, false))
            .await?;
        let target_ticks = continued_before_cruise + u64::try_from(idx + 1).unwrap_or(1);
        assert!(
            wait_until(Duration::from_secs(3), || async {
                harness
                    .admin
                    .embodied_session_inspect("cruise_bot")
                    .await
                    .is_ok_and(|s| s.steady_state_continued_ticks >= target_ticks)
            })
            .await,
            "smooth cruise frame {seq} must throttle locally"
        );
    }
    assert_eq!(
        djev_cfg.step_requests.lock().await.len(),
        5,
        "smooth cruise frames within 2000ms must make zero extra remote calls"
    );

    // New hazard option wakes cruise immediately (0ms -> remote call 6).
    body.send_perception(make_cruise_frame(12, 10.0, true, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 6
        })
        .await,
        "new option appearing during cruise must immediately wake remote cerebellum: got={}, trace={:?}",
        djev_cfg.step_requests.lock().await.len(),
        harness
            .admin
            .embodied_session_trace(&SessionTraceRequest {
                body_id: "cruise_bot".to_owned(),
                limit: Some(32),
                after_step_sequence: None,
            })
            .await
    );

    // Capture tick baseline BEFORE frames 13..=14 so zero HTTP RPC sits inside frame 15's window.
    let ticks_before_f15 = harness
        .admin
        .embodied_session_inspect("cruise_bot")
        .await?
        .steady_state_continued_ticks;
    // Re-enter cruise on clean frames 13..=14 (calls 7 & 8), coast on 15, then wake on cue (16 -> call 9).
    body.send_perception(make_cruise_frame(13, 12.0, false, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 7
        })
        .await
    );
    body.send_perception(make_cruise_frame(14, 14.0, false, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 8
        })
        .await
    );
    body.send_perception(make_cruise_frame(15, 16.0, false, false))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("cruise_bot")
                .await
                .is_ok_and(|s| s.steady_state_continued_ticks > ticks_before_f15)
        })
        .await
    );
    assert_eq!(djev_cfg.step_requests.lock().await.len(), 8);

    body.send_perception(make_cruise_frame(16, 18.0, false, true))
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            djev_cfg.step_requests.lock().await.len() == 9
        })
        .await,
        "sensory cue arriving during cruise must immediately wake remote cerebellum"
    );

    let trace = harness
        .admin
        .embodied_session_trace(&SessionTraceRequest {
            body_id: "cruise_bot".to_owned(),
            limit: Some(64),
            after_step_sequence: None,
        })
        .await?;
    assert!(
        trace.entries.iter().any(|e| {
            e.disposition == HysteresisDecisionKind::SteadyStateContinued
                && e.note
                    .as_deref()
                    .is_some_and(|n| n.contains("single-option quiet"))
        }),
        "trace must distinguish single-option quiet continuation"
    );
    assert!(
        trace.entries.iter().any(|e| {
            e.disposition == HysteresisDecisionKind::SteadyStateContinued
                && e.note.as_deref().is_some_and(|n| n.contains("cruise"))
        }),
        "trace must distinguish event-driven cruise continuation"
    );

    body.disconnect().await;
    djev_server.shutdown().await;
    harness.shutdown().await;
    Ok(())
}
