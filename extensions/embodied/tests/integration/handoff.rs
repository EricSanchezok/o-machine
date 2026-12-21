// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::harness::coordination::simple_perception;
use crate::harness::{
    TestResult,
    coordination::{Coordination, intervention_frame},
    wait_until,
};
use kernel::{bot::BotSender, capability::Caller};
use om_ext_embodied::{ActiveExecution, BodyEvent, BodyPerceptionFrame, SessionTraceRequest};
use om_ext_embodied::{BodyControlMode, EmbodiedControlClient as _, SessionState};
use proto::{capability::CapabilityCall, event::Part};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

#[tokio::test]
async fn social_tools_leave_the_controller_active() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let body = &fixture.body;
    let (speak_entered, speak_release) = body.arm_tool_gate().await;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s21_speak",
        fixture.speak.clone(),
        json!({ "text": "walking and talking" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &fixture.bot_id,
            vec![Part::text("Say hello while walking.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), speak_entered).await??;
    let during_speak = harness.admin.embodied_body_get("coord_bot").await?;
    assert_eq!(
        during_speak.session.state,
        SessionState::CerebellumActive,
        "non_actuating_tools must keep session in CerebellumActive"
    );
    let _ = speak_release.send(());
    let _ = harness
        .wait_bot_call_idle(&fixture.bot_id, "s21_speak")
        .await?;

    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn ordinary_frame_waits_for_turn_end() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let body = &fixture.body;
    let release_turn = fixture.block_after_tool("act").await?;
    let execs_before_yield_probe = body.executes.lock().await.len();
    let reqs_before_yield_probe = fixture.controller.step_requests.lock().await.len();
    let mut yield_frame = simple_perception(3, "mid-turn yield check", None);
    yield_frame.projection = Some(om_ext_embodied::BodyProjection {
        directive_revision: fixture.revision,
        decision_axes: Vec::new(),
        topics: BTreeMap::new(),
        suppress_confidence_escalation: true,
        request_directive_resume: false,
    });
    body.send_perception(yield_frame).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_session_inspect("coord_bot")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 3)
        })
        .await,
        "yield probe frame (seq=3) must reach perception slot while Brain turn is paused"
    );
    let mid_turn_summary = harness.admin.embodied_body_get("coord_bot").await?;
    assert_eq!(
        mid_turn_summary.session.state,
        SessionState::BrainToolActive,
        "S1 must remain yielded in BrainToolActive after act_phys returns while Brain turn is still running"
    );
    assert_eq!(
        body.executes.lock().await.len(),
        execs_before_yield_probe,
        "S1 must not dispatch body.execute during Turn-Scoped Yield"
    );
    assert_eq!(
        fixture.controller.step_requests.lock().await.len(),
        reqs_before_yield_probe,
        "S1 must not query remote Cerebellum during Turn-Scoped Yield"
    );

    // Release the Brain turn -> `BotStatusChanged(Idle)` must auto-resume S1 immediately!
    let _ = release_turn.send(());
    let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            harness
                .admin
                .embodied_body_get("coord_bot")
                .await
                .is_ok_and(|b| b.session.state == SessionState::CerebellumActive)
        })
        .await,
        "BotStatusChanged(Idle) must release Turn-Scoped Yield back to CerebellumActive"
    );
    // The cached frame (sequence 3) woken on yield release must now be dispatched by S1!
    assert!(
        wait_until(Duration::from_secs(5), || async {
            body.executes.lock().await.len() > execs_before_yield_probe
        })
        .await,
        "S1 must resume dispatching body.execute automatically after turn end"
    );

    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn only_a_fresh_actionable_frame_can_end_a_reservation() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let body = &fixture.body;
    let revision = fixture.revision;
    let release = fixture.block_physical_tool("act").await?;
    let count = body.executes.lock().await.len();
    let assert_held = |frame: BodyPerceptionFrame| async move {
        let seq = frame.sequence;
        body.send_perception(frame).await?;
        assert!(
            wait_until(Duration::from_secs(3), || async {
                harness
                    .admin
                    .embodied_session_inspect("coord_bot")
                    .await
                    .is_ok_and(|s| s.last_perception_sequence >= seq)
            })
            .await
        );
        let current = harness.admin.embodied_session_inspect("coord_bot").await?;
        assert_eq!(
            current.state,
            SessionState::BrainToolActive,
            "sequence {seq}"
        );
        assert_eq!(body.executes.lock().await.len(), count);
        TestResult::Ok(())
    };
    assert_held(intervention_frame(4, revision)?).await?;
    let (reading, finish) = harness.oracle.arm_infer_gate().await;
    let _ = release.send(());
    tokio::time::timeout(Duration::from_secs(5), reading).await??;
    assert_held(intervention_frame(5, revision.saturating_sub(1))?).await?;
    let mut old = intervention_frame(6, revision)?;
    old.timestamp_ms -= 60_000;
    assert_held(old).await?;
    let mut empty = intervention_frame(7, revision)?;
    empty.options.clear();
    assert_held(empty).await?;
    let mut in_use = intervention_frame(8, revision)?;
    in_use.active_execution = Some(ActiveExecution {
        action_id: "grip".to_owned(),
        elapsed_ms: 1,
        progress: None,
        interruptible: false,
        stalled: false,
    });
    assert_held(in_use).await?;
    let mut future = intervention_frame(9, revision)?;
    future.timestamp_ms += 60_000;
    assert_held(future).await?;
    body.send_perception(intervention_frame(10, revision)?)
        .await?;
    let dispatched = wait_until(Duration::from_secs(3), || async {
        body.executes.lock().await.len() > count
    })
    .await;
    let _ = finish.send(());
    let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
    assert!(
        dispatched,
        "fresh intervention remained blocked after the physical tool returned"
    );
    let current = harness.admin.embodied_session_inspect("coord_bot").await?;
    assert_eq!(current.state, SessionState::CerebellumActive);
    assert_eq!(current.directive_revision, revision);
    assert_eq!(body.executes.lock().await.len(), count + 1);
    let trace = SessionTraceRequest {
        body_id: "coord_bot".to_owned(),
        limit: Some(1),
        after_step_sequence: None,
    };
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_trace(&trace)
                .await
                .is_ok_and(|trace| {
                    trace
                        .entries
                        .last()
                        .is_some_and(|e| e.perception_sequence == 10)
                })
        })
        .await
    );

    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn halt_revokes_a_suspended_directive() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let body = &fixture.body;
    for during_tool in [false, true] {
        let phase = if during_tool {
            "in_tool"
        } else {
            "during_yield"
        };
        let release = if during_tool {
            fixture.block_physical_tool(phase).await?
        } else {
            fixture.block_after_tool(phase).await?
        };
        let before = harness.admin.embodied_session_inspect("coord_bot").await?;
        assert_eq!(before.state, SessionState::BrainToolActive);
        assert!(before.directive.is_some());
        let controls = body.controls.lock().await.len();
        body.send_event(BodyEvent::Alert {
            code: "work_cancelled".to_owned(),
            urgency: om_ext_embodied::EscalationUrgency::High,
            halt_cerebellum: true,
            cooldown_secs: None,
            summary: "The work area was withdrawn.".to_owned(),
            frame_id: None,
            frame: None,
        })
        .await?;
        assert!(
            wait_until(Duration::from_secs(3), || async {
                body.controls.lock().await[controls..]
                    .iter()
                    .any(|cmd| cmd.mode == BodyControlMode::SoftPause)
            })
            .await,
            "missing pause {phase}"
        );
        let _ = release.send(());
        let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
        let after = harness.admin.embodied_session_inspect("coord_bot").await?;
        assert_eq!(
            after.state,
            SessionState::ReadyIdle,
            "stale task resumed {phase}"
        );
        assert!(after.directive.is_none());
        assert!(after.directive_revision > before.directive_revision);
        if !during_tool {
            harness.oracle.push_turn(vec![CapabilityCall::new(
                "s21_restart",
                &fixture.assign,
                json!({"intent":"Resume work in a new area."}),
            )]);
            harness
                .kernel
                .bots()
                .talk(
                    &BotSender::Agent(Caller::Foreground),
                    &fixture.bot_id,
                    vec![Part::text("Start a new assignment.")],
                    proto::event::Priority::Normal,
                    None,
                )
                .await?;
            let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
        }
    }

    fixture.shutdown().await;
    Ok(())
}
