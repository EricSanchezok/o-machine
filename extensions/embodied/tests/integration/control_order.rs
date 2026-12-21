// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::harness::{
    TestResult,
    coordination::{Coordination, intervention_frame},
    wait_until,
};
use om_ext_embodied::{
    BodyBindCerebellumRequest, BodyControlMode, BodyEvent, EmbodiedControlClient as _, SessionState,
};
use std::time::Duration;

#[tokio::test]
async fn emergency_precedes_the_next_handoff() -> TestResult {
    assert_stop_precedes_handoff(
        BodyEvent::Emergency {
            code: "immediate_stop".into(),
            summary: "Must stop".into(),
            frame_id: None,
            frame: None,
        },
        SessionState::EmergencyHold,
        Some(BodyControlMode::EmergencyHold),
    )
    .await
}

#[tokio::test]
async fn manual_takeover_precedes_the_next_handoff() -> TestResult {
    assert_stop_precedes_handoff(
        BodyEvent::HumanTakeover {
            active: true,
            holder: None,
        },
        SessionState::PausedByHuman,
        Some(BodyControlMode::Manual),
    )
    .await
}

#[tokio::test]
async fn local_safety_lock_precedes_the_next_handoff() -> TestResult {
    assert_stop_precedes_handoff(
        BodyEvent::SafetyLockChanged {
            locked: true,
            reason: "Local interlock".to_owned(),
        },
        SessionState::SafetyLocked,
        None,
    )
    .await
}

async fn assert_stop_precedes_handoff(
    event: BodyEvent,
    expected_state: SessionState,
    expected_control: Option<BodyControlMode>,
) -> TestResult {
    let fixture = Coordination::start(false).await?;
    let body = &fixture.body;
    let harness = &fixture.harness;
    let ack = fixture.install_new_assignment_before_pause_ack().await?;
    let finish_turn = fixture.block_after_tool("second").await?;
    let before = harness.admin.embodied_session_inspect("coord_bot").await?;
    assert_eq!(before.state, SessionState::BrainToolActive);
    let count = body.executes.lock().await.len();
    body.send_event(event).await?;
    body.send_perception(intervention_frame(6, before.directive_revision)?)
        .await?;
    assert!(
        wait_until(Duration::from_secs(2), || async {
            harness
                .admin
                .embodied_session_inspect("coord_bot")
                .await
                .is_ok_and(|s| s.last_perception_sequence == 6)
        })
        .await
    );
    let middle = harness.admin.embodied_session_inspect("coord_bot").await?;
    assert_eq!(middle.state, expected_state);
    assert_eq!(body.executes.lock().await.len(), count);
    let _ = ack.send(());
    if let Some(mode) = expected_control {
        assert!(
            wait_until(Duration::from_secs(3), || async {
                body.controls.lock().await.iter().any(|cmd| {
                    cmd.mode == mode && cmd.directive_revision == middle.directive_revision
                })
            })
            .await
        );
    }
    assert_eq!(body.executes.lock().await.len(), count);
    let _ = finish_turn.send(());
    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn ttl_cannot_dispatch_while_physical_tool_is_blocked() -> TestResult {
    let fixture = Coordination::start(true).await?;
    let body = &fixture.body;
    let harness = &fixture.harness;
    let release = fixture.block_physical_tool("first").await?;
    let before = harness.admin.embodied_session_inspect("coord_bot").await?;
    let rev = before.directive_revision;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_inspect("coord_bot")
                .await
                .is_ok_and(|s| s.directive_revision > rev)
        })
        .await
    );
    let next = harness.admin.embodied_session_inspect("coord_bot").await?;
    let mut frame = intervention_frame(4, next.directive_revision)?;
    frame
        .projection
        .as_mut()
        .ok_or("expected a projection")?
        .request_directive_resume = false;
    body.send_perception(frame).await?;
    assert!(
        wait_until(Duration::from_secs(2), || async {
            harness
                .admin
                .embodied_session_inspect("coord_bot")
                .await
                .is_ok_and(|s| s.last_perception_sequence == 4)
        })
        .await
    );
    assert_eq!(next.state, SessionState::BrainToolActive);
    assert!(body.tool_cancels.lock().await.is_empty());
    assert!(body.executes.lock().await.is_empty());
    let _ = release.send(());
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes
                .lock()
                .await
                .iter()
                .any(|cmd| cmd.directive_revision == next.directive_revision)
        })
        .await
    );
    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn old_pause_ack_preserves_new_assignment() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let ack = fixture.install_new_assignment_before_pause_ack().await?;
    let key = fixture.saved_key();
    let _ = ack.send(());
    // The old alert reaches the Bot only after the ACK and cleanup have completed.
    let old_alert_delivered = |event: &proto::event::Event| {
        let proto::event::EventKind::User { parts } = &event.kind else {
            return false;
        };
        parts.iter().any(|part| {
            part.as_text()
                .is_some_and(|text| text.contains("End stage"))
        })
    };
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .bot_events(&fixture.bot_id)
                .await
                .is_ok_and(|events| events.iter().any(old_alert_delivered))
        })
        .await
    );
    let saved = harness
        .bundle
        .state
        .get(&key)
        .await?
        .ok_or("new assignment was deleted")?;
    assert_eq!(saved["directive"]["intent"], "Fresh area.");
    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn handoff_cannot_reactivate_disabled_cerebellum() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let body = &fixture.body;
    let harness = &fixture.harness;
    let finish = fixture.block_after_tool("first").await?;
    let rev = harness
        .admin
        .embodied_session_inspect("coord_bot")
        .await?
        .directive_revision;
    harness
        .admin
        .embodied_body_bind_cerebellum(&BodyBindCerebellumRequest {
            body_id: "coord_bot".to_owned(),
            cerebellum_id: None,
        })
        .await?;
    body.send_perception(intervention_frame(4, rev)?).await?;
    assert!(
        wait_until(Duration::from_secs(2), || async {
            harness
                .admin
                .embodied_session_inspect("coord_bot")
                .await
                .is_ok_and(|s| s.last_perception_sequence >= 4)
        })
        .await
    );
    let next = harness.admin.embodied_session_inspect("coord_bot").await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.controls
                .lock()
                .await
                .iter()
                .any(|cmd| cmd.mode == BodyControlMode::SoftPause && cmd.directive_revision == rev)
        })
        .await
    );
    assert!(body.executes.lock().await.is_empty());
    let _ = finish.send(());
    fixture.shutdown().await;
    assert_eq!(next.state, SessionState::ReadyIdle);
    assert!(next.active_cerebellum_id.is_none());
    Ok(())
}
