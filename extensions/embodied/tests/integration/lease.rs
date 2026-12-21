// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::harness::{
    TestResult,
    coordination::{Coordination, intervention_frame},
    wait_until,
};
use om_ext_embodied::{EmbodiedControlClient as _, SessionState};
use proto::event::EventKind;
use proto::{capability::CapabilityCall, event::Part};
use serde_json::json;
use std::time::Duration;

#[tokio::test]
async fn checking_an_existing_lease_preserves_its_assignment() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let body = &fixture.body;

    body.send_perception(intervention_frame(1, fixture.revision)?)
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            !body.executes.lock().await.is_empty()
        })
        .await
    );
    // Checking an existing lease must not cancel a running actuator. A Body
    // can revoke work through the revision of any received control command.
    let controls = body.controls.lock().await.len();
    let projections = body.projection_contexts.lock().await.len();
    assert!(projections > 0);
    for (call_id, tool, args) in [
        (
            "s21_same_body",
            &fixture.attach,
            json!({ "body_id": "coord_bot" }),
        ),
        ("s21_same_owner", &fixture.attach, json!({})),
        ("s21_read_after_attach", &fixture.inspect, json!({})),
    ] {
        harness
            .oracle
            .push_turn(vec![CapabilityCall::new(call_id, tool.clone(), args)]);
        harness
            .admin
            .bots()
            .talk(&proto::control::BotTalkRequest {
                bot_id: fixture.bot_id.clone(),
                parts: vec![Part::text("Check the connection during the patrol.")],
                priority: proto::event::Priority::Normal,
                idempotency_key: None,
            })
            .await?;
        let events = harness.wait_bot_call_idle(&fixture.bot_id, call_id).await?;
        assert!(events.iter().any(|event| matches!(
            &event.kind,
            EventKind::CapabilityResult { call_id: id, is_error: false, .. } if id == call_id
        )));
    }
    // A completed read is a wire barrier. Check again after the Body has
    // consumed all messages ordered before it, independent of socket latency.
    assert_eq!(
        body.controls.lock().await.len(),
        controls,
        "retrying attach as the owner must not send another control command"
    );
    assert_eq!(body.projection_contexts.lock().await.len(), projections);
    let current = harness.admin.embodied_body_get("coord_bot").await?.session;
    assert_eq!(current.directive_revision, fixture.revision);
    assert_eq!(current.state, SessionState::CerebellumActive);
    assert_eq!(current.bound_bot_id.as_ref(), Some(&fixture.bot_id));

    body.send_perception(intervention_frame(2, fixture.revision)?)
        .await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.iter().any(|cmd| {
                cmd.source_perception_sequence == 2 && cmd.directive_revision == fixture.revision
            })
        })
        .await
    );

    fixture.shutdown().await;
    Ok(())
}
