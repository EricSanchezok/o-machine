// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::harness::{
    TestResult,
    coordination::{Coordination, simple_perception},
    wait_until,
};
use om_ext_embodied::{
    BodyExecutePayload, DiscreteOption, EmbodiedControlClient as _, SessionTraceRequest,
};
use std::{collections::BTreeMap, time::Duration};

#[tokio::test]
async fn sole_action_is_resolved_locally() -> TestResult {
    let fixture = Coordination::start(false).await?;
    let harness = &fixture.harness;
    let body = &fixture.body;
    let mut sole_frame = simple_perception(1, "sole option state", None);
    sole_frame.projection = Some(om_ext_embodied::BodyProjection {
        directive_revision: fixture.revision,
        decision_axes: Vec::new(),
        topics: BTreeMap::new(),
        suppress_confidence_escalation: true,
        request_directive_resume: false,
    });
    sole_frame.options = vec![DiscreteOption {
        id: "only_hold".to_owned(),
        label: "Hold position".to_owned(),
        tags: Vec::new(),
        target_ref: None,
        interruptible: true,
        preempt_hysteresis: false,
        estimated_duration_ms: Some(500),
    }];
    body.send_perception(sole_frame).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.iter().any(|e| {
                matches!(
                    &e.payload,
                    BodyExecutePayload::Discrete { option_id, .. } if option_id == "only_hold"
                )
            })
        })
        .await,
        "sole-option frame must dispatch directly to body.execute"
    );
    assert_eq!(
        fixture.controller.step_requests.lock().await.len(),
        0,
        "all-single-option frame must bypass remote OpenRouter HTTP call"
    );
    let trace_request = SessionTraceRequest {
        body_id: "coord_bot".to_owned(),
        after_step_sequence: None,
        limit: Some(10),
    };
    assert!(
        wait_until(Duration::from_secs(3), || async {
            harness
                .admin
                .embodied_session_trace(&trace_request)
                .await
                .is_ok_and(|trace| {
                    trace.entries.iter().any(|entry| {
                        entry.selected_option_id.as_deref() == Some("only_hold")
                            && entry.latency_ms == 0
                    })
                })
        })
        .await,
        "all-single-option short-circuit trace must record latency_ms=0"
    );

    fixture.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn only_multi_choice_axes_reach_remote_controller() -> TestResult {
    let fixture = Coordination::start(false).await?;

    let body = &fixture.body;
    let execs_before_mixed = body.executes.lock().await.len();
    let mut mixed_frame = simple_perception(2, "mixed single+multi choice", None);
    mixed_frame.projection = Some(om_ext_embodied::BodyProjection {
        directive_revision: fixture.revision,
        decision_axes: vec![
            om_ext_embodied::DecisionAxisSpec {
                name: "speed_mode".to_owned(),
                instructions: "Select speed".to_owned(),
                choices: BTreeMap::from([
                    ("careful".to_owned(), "Careful".to_owned()),
                    ("fast".to_owned(), "Fast".to_owned()),
                ]),
                min_hold_ms: None,
                switch_margin: None,
            },
            om_ext_embodied::DecisionAxisSpec {
                name: "locked_axis".to_owned(),
                instructions: "Single-choice axis".to_owned(),
                choices: BTreeMap::from([("sole_val".to_owned(), "Only valid mode".to_owned())]),
                min_hold_ms: None,
                switch_margin: None,
            },
        ],
        topics: BTreeMap::new(),
        suppress_confidence_escalation: true,
        request_directive_resume: false,
    });
    mixed_frame.options = vec![DiscreteOption {
        id: "only_hold".to_owned(),
        label: "Hold position".to_owned(),
        tags: Vec::new(),
        target_ref: None,
        interruptible: true,
        preempt_hysteresis: false,
        estimated_duration_ms: Some(500),
    }];
    body.send_perception(mixed_frame).await?;
    assert!(
        wait_until(Duration::from_secs(3), || async {
            body.executes.lock().await.len() > execs_before_mixed
        })
        .await,
        "mixed single-option action + multi-option axis must succeed without OpenRouter 422"
    );
    {
        let reqs = fixture.controller.step_requests.lock().await;
        assert_eq!(
            reqs.len(),
            1,
            "mixed frame must issue exactly 1 remote call"
        );
        let q_obj = reqs[0]
            .get("questions")
            .and_then(serde_json::Value::as_object)
            .ok_or("missing questions object in OpenRouter request")?;
        assert!(
            !q_obj.contains_key("action"),
            "1-option action must be omitted from remote questions"
        );
        assert!(
            !q_obj.contains_key("axis:locked_axis"),
            "1-option axis must be omitted from remote questions"
        );
        assert!(
            q_obj.contains_key("axis:speed_mode"),
            "2-option axis must still be evaluated remotely"
        );
        let last_exec = body.executes.lock().await;
        let last = last_exec.last().ok_or("missing execute")?;
        match &last.payload {
            BodyExecutePayload::Discrete {
                option_id,
                axis_choices,
                ..
            } => {
                assert_eq!(option_id, "only_hold");
                assert_eq!(
                    axis_choices.get("locked_axis").map(String::as_str),
                    Some("sole_val")
                );
                assert!(axis_choices.contains_key("speed_mode"));
            }
            other @ BodyExecutePayload::ActionChunk { .. } => {
                return Err(format!("unexpected execute payload: {other:?}").into());
            }
        }
    }

    fixture.shutdown().await;
    Ok(())
}
