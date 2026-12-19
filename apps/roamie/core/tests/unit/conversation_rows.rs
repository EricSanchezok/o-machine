// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    chat_reducer::{bound, stream},
    fixtures::{TestResult, echo, live, reply, send, session},
};
use o_machine_roamie_core::contract::{
    chat::{ExecutionStep, MessageReference, RowContent},
    identifiers::{ChannelEventId, LocalMessageId},
};
use proto::{SourceId, StreamFrame, event::Part};

#[test]
fn one_row_per_echo_even_during_parallel_work_and_outstanding_ack() -> TestResult {
    let (mut chat, id) = session()?;
    let first = LocalMessageId::new(1)?;
    chat.enqueue_message(send(first, "one"), &id)?;
    chat.prepare_delivery(first, &id)?;
    chat.apply_data_frame(live(echo(&id, 7, first)), &id)?;
    chat.apply_data_frame(live(reply(&id, 8, Some(7))), &id)?;
    chat.apply_data_frame(bound(&id, 41, 7), &id)?;
    chat.apply_data_frame(bound(&id, 42, 7), &id)?;
    let mut next = send(LocalMessageId::new(2)?, "two");
    next.reply_to = Some(MessageReference {
        channel: id.channel.clone(),
        event_id: ChannelEventId::new(3)?,
    });
    chat.enqueue_message(next, &id)?;
    let snapshot = chat.snapshot();
    assert_eq!(snapshot.chat.outbox.len(), 2);
    assert!(snapshot.can_cancel_turn(snapshot.chat.active_trajectories[0].turn_id));
    let rows: Vec<_> = snapshot.conversation_rows().collect();
    assert_eq!(rows.len(), 3);
    assert!(matches!(rows[0].content, RowContent::Channel(m) if m.event_id.get() == 7));
    assert_eq!(
        rows[0]
            .trajectories
            .iter()
            .map(|t| t.turn_id.get())
            .collect::<Vec<_>>(),
        [41, 42]
    );
    assert_eq!(
        rows[1].quote.as_ref().and_then(|q| q.loaded),
        snapshot.chat.messages.first()
    );
    assert!(matches!(rows[2].content, RowContent::Pending(_)));
    let missing = rows[2].quote.as_ref().ok_or("lost quote")?;
    assert!(missing.loaded.is_none());
    assert_eq!(missing.target.event_id.get(), 3);
    assert_eq!(missing.target.channel, id.channel);
    Ok(())
}

fn call(turn: u64, number: usize) -> proto::wire::DataServerFrame {
    stream(
        turn,
        StreamFrame::CapabilityCall {
            call_id: format!("private-id-{number}"),
            name: "private-name".into(),
            args: serde_json::json!({"data":"private-input"}),
        },
    )
}

#[test]
fn step_order_survives_reordered_results_without_exposing_tool_content() -> TestResult {
    let (mut chat, id) = session()?;
    chat.apply_data_frame(bound(&id, 41, 1), &id)?;
    chat.apply_data_frame(bound(&id, 42, 2), &id)?;
    chat.apply_data_frame(call(41, 1), &id)?;
    chat.apply_data_frame(call(41, 2), &id)?;
    let result = |staged| {
        stream(
            41,
            StreamFrame::CapabilityResult {
                call_id: "private-id-2".into(),
                name: "private-name".into(),
                parts: vec![Part::text("private-result")],
                is_error: false,
                staged,
            },
        )
    };
    chat.apply_data_frame(result(true), &id)?;
    assert_eq!(
        chat.snapshot().chat.active_trajectories[0].steps,
        [ExecutionStep::Running, ExecutionStep::Staged]
    );
    chat.apply_data_frame(result(false), &id)?;
    let previous = chat.snapshot();
    chat.apply_data_frame(result(true), &id)?;
    chat.apply_data_frame(call(41, 2), &id)?;
    assert_eq!(chat.snapshot(), previous);
    assert_eq!(
        previous.chat.active_trajectories[0].steps,
        [ExecutionStep::Running, ExecutionStep::Succeeded]
    );
    assert!(previous.chat.active_trajectories[1].steps.is_empty());
    assert!(!serde_json::to_string(&previous)?.contains("private-id"));
    for value in ["private-name", "private-input", "private-result"] {
        assert!(!serde_json::to_string(&previous)?.contains(value));
    }
    assert!(previous.chat.messages.is_empty());
    for i in 3..=100 {
        chat.apply_data_frame(call(41, i), &id)?;
    }
    let state = chat.snapshot();
    assert!(state.chat.active_trajectories[0].steps_truncated);
    assert!(state.chat.active_trajectories[0].steps.len() < 100);
    chat.apply_data_frame(
        stream(
            41,
            StreamFrame::TrajectoryRebased {
                base_version: 3,
                retry: 1,
            },
        ),
        &id,
    )?;
    let state = chat.snapshot();
    assert!(state.chat.active_trajectories[0].steps.is_empty());
    assert!(!state.chat.active_trajectories[0].steps_truncated);
    chat.apply_data_frame(call(41, 1), &id)?;
    let mut foreign = id.clone();
    foreign.channel.source_id = SourceId::new("desktop")?;
    chat.apply_data_frame(bound(&foreign, 41, 3), &id)?;
    chat.apply_data_frame(call(41, 2), &id)?;
    let shared = chat.snapshot();
    assert!(shared.chat.active_trajectories[0].steps.is_empty());
    assert!(!shared.can_cancel_turn(shared.chat.active_trajectories[0].turn_id));
    Ok(())
}
