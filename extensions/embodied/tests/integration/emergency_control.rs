// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::harness::{TestResult, coordination::Coordination, wait_until};
use kernel::{bot::BotSender, capability::Caller};
use om_ext_embodied::SessionEmergencyStopRequest;
use om_ext_embodied::{BodyControlMode, EmbodiedControlClient as _, SessionState};
use proto::{capability::CapabilityCall, event::Part};
use serde_json::json;
use std::time::Duration;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn brain_hold_permits_only_read_only_tools_until_release() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let body = &fixture.body;
    let controls_before_estop = body.controls.lock().await.len();
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s21_estop",
        fixture.stop.clone(),
        json!({ "emergency": true, "reason": "self-triggered hazard hold" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &fixture.bot_id,
            vec![Part::text("Emergency stop now.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
    assert_eq!(
        harness
            .admin
            .embodied_body_get("coord_bot")
            .await?
            .session
            .state,
        SessionState::EmergencyHold
    );
    assert!(
        body.controls.lock().await[controls_before_estop..]
            .iter()
            .any(|c| c.mode == BodyControlMode::EmergencyHold)
    );

    // In EmergencyHold: `inspect_state` (read_only) succeeds; `act_phys` (mutating) is rejected!
    let inspect_before = body
        .tool_calls
        .lock()
        .await
        .iter()
        .filter(|c| c.tool_name == "inspect_state")
        .count();
    let act_before = body
        .tool_calls
        .lock()
        .await
        .iter()
        .filter(|c| c.tool_name == "act_phys")
        .count();
    harness.oracle.push_turn(vec![
        CapabilityCall::new("s21_inspect", fixture.inspect.clone(), json!({})),
        CapabilityCall::new("s21_act2", fixture.act.clone(), json!({})),
    ]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &fixture.bot_id,
            vec![Part::text("Inspect and try physical act during hold.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
    assert_eq!(
        body.tool_calls
            .lock()
            .await
            .iter()
            .filter(|c| c.tool_name == "inspect_state")
            .count(),
        inspect_before + 1,
        "read_only domain tool must still execute during EmergencyHold"
    );
    assert_eq!(
        body.tool_calls
            .lock()
            .await
            .iter()
            .filter(|c| c.tool_name == "act_phys")
            .count(),
        act_before,
        "mutating physical tool must be blocked during EmergencyHold"
    );

    // Brain `stop(emergency=false)` clears Brain-initiated EmergencyHold and sends `Release`!
    let controls_before_release = body.controls.lock().await.len();
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s21_release",
        fixture.stop.clone(),
        json!({ "emergency": false, "reason": "hazard cleared" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &fixture.bot_id,
            vec![Part::text("Release emergency hold.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
    assert_eq!(
        harness
            .admin
            .embodied_body_get("coord_bot")
            .await?
            .session
            .state,
        SessionState::ReadyIdle,
        "stop(emergency=false) must clear Brain-initiated EmergencyHold to ReadyIdle"
    );
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.controls.lock().await[controls_before_release..]
                .iter()
                .any(|c| c.mode == BodyControlMode::Release)
        })
        .await,
        "stop(emergency=false) must send BodyControlMode::Release to clear Body remoteHold"
    );

    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn brain_cannot_clear_operator_stop() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;

    // 6. Operator emergency stop MUST NOT be cleared by Brain `stop(emergency=false)`.
    harness
        .admin
        .embodied_session_emergency_stop(&SessionEmergencyStopRequest {
            body_id: Some("coord_bot".to_owned()),
            reason: Some("operator kill-switch".to_owned()),
        })
        .await?;
    let _ = harness.wait_bot_idle(&fixture.bot_id).await?;
    harness.oracle.push_turn(vec![CapabilityCall::new(
        "s21_bypass",
        fixture.stop.clone(),
        json!({ "emergency": false, "reason": "attempt bypass" }),
    )]);
    harness
        .kernel
        .bots()
        .talk(
            &BotSender::Agent(Caller::Foreground),
            &fixture.bot_id,
            vec![Part::text("Try clearing operator emergency stop.")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    let _ = harness
        .wait_bot_call_idle(&fixture.bot_id, "s21_bypass")
        .await?;
    assert_eq!(
        harness
            .admin
            .embodied_body_get("coord_bot")
            .await?
            .session
            .state,
        SessionState::PausedByHuman,
        "Brain stop(emergency=false) must NEVER clear an operator emergency stop"
    );

    fixture.shutdown().await;
    Ok(())
}
