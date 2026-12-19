// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::fixtures::{TestResult, session};
use o_machine_roamie_core::{
    RoamieError,
    contract::{avatar::AvatarIntent, identifiers::ChannelEventId, machine::SessionId},
};
use proto::{SourceId, StreamFrame, TrajectoryTrigger, event::Source, wire::DataServerFrame};

pub(super) fn stream(turn_id: u64, frame: StreamFrame) -> DataServerFrame {
    DataServerFrame::Stream { turn_id, frame }
}

pub(super) fn bound(id: &SessionId, turn_id: u64, event_id: u64) -> DataServerFrame {
    let source = Source::new(id.channel.source_id.clone(), "mobile");
    stream(
        turn_id,
        StreamFrame::TrajectoryBound {
            triggers: vec![TrajectoryTrigger::new(Some(source), Some(event_id))],
            base_version: 1,
        },
    )
}

#[test]
fn coalesced_turn_end_cannot_remove_the_surviving_trajectory() -> TestResult {
    let (mut chat, id) = session()?;
    chat.apply_data_frame(bound(&id, 7, 100), &id)?;
    chat.apply_data_frame(bound(&id, 11, 103), &id)?;
    assert_eq!(chat.snapshot().chat.active_trajectories.len(), 2);
    chat.apply_data_frame(
        stream(7, StreamFrame::TrajectoryCoalesced { into_turn_id: 11 }),
        &id,
    )?;
    chat.apply_data_frame(stream(7, StreamFrame::End { event_id: None }), &id)?;
    chat.apply_data_frame(bound(&id, 11, 100), &id)?;
    for retry in [2, 1, 2] {
        chat.apply_data_frame(
            stream(
                11,
                StreamFrame::TrajectoryRebased {
                    base_version: 3,
                    retry,
                },
            ),
            &id,
        )?;
    }
    let snapshot = chat.snapshot();
    assert!(snapshot.chat.messages.is_empty());
    assert_eq!(snapshot.chat.active_trajectories.len(), 1);
    let active = &snapshot.chat.active_trajectories[0];
    assert_eq!(active.turn_id.get(), 11);
    assert_eq!(
        active.trigger_event_ids,
        [ChannelEventId::new(100)?, ChannelEventId::new(103)?]
    );
    assert_eq!(active.rebase_count, 2);
    assert_eq!(snapshot.avatar, AvatarIntent::Waiting);
    chat.apply_data_frame(
        stream(
            11,
            StreamFrame::Error {
                code: "failure".into(),
                message: "private".into(),
                retryable: false,
            },
        ),
        &id,
    )?;
    assert!(chat.snapshot().chat.active_trajectories[0].failed);
    chat.apply_data_frame(
        stream(
            11,
            StreamFrame::End {
                event_id: Some(105),
            },
        ),
        &id,
    )?;
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Idle);
    Ok(())
}

#[test]
fn other_surfaces_and_internal_streams_do_not_invalidate_visible_state() -> TestResult {
    let (mut chat, id) = session()?;
    let mut desktop = id.clone();
    desktop.channel.source_id = SourceId::new("desktop:home")?;
    let before = chat.snapshot();
    for frame in [
        bound(&desktop, 7, 81),
        stream(
            7,
            StreamFrame::Reasoning {
                text: "private".into(),
            },
        ),
        stream(
            7,
            StreamFrame::Text {
                text: "private".into(),
            },
        ),
        stream(
            7,
            StreamFrame::CapabilityCall {
                call_id: "1".into(),
                name: "send".into(),
                args: serde_json::json!({"text":"private"}),
            },
        ),
        stream(
            7,
            StreamFrame::End {
                event_id: Some(900),
            },
        ),
    ] {
        assert_eq!(chat.apply_data_frame(frame, &id)?, None);
    }
    assert_eq!(chat.snapshot(), before);
    assert_eq!(
        chat.apply_data_frame(bound(&id, 1, 0), &id),
        Err(RoamieError::InvalidIdentifier)
    );
    assert_eq!(chat.snapshot(), before);
    Ok(())
}

#[test]
fn delayed_coalescence_cannot_restart_a_finished_target() -> TestResult {
    let (mut chat, id) = session()?;
    chat.apply_data_frame(bound(&id, 21, 70), &id)?;
    chat.apply_data_frame(bound(&id, 22, 71), &id)?;
    chat.apply_data_frame(stream(22, StreamFrame::End { event_id: None }), &id)?;
    chat.apply_data_frame(
        stream(21, StreamFrame::TrajectoryCoalesced { into_turn_id: 22 }),
        &id,
    )?;
    assert!(chat.snapshot().chat.active_trajectories.is_empty());
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Idle);
    Ok(())
}

#[test]
fn missing_end_markers_cannot_grow_the_active_set_past_the_protocol_limit() -> TestResult {
    let (mut chat, id) = session()?;
    let limit = u64::try_from(proto::runtime::MAX_FOREGROUND_CONCURRENT_TRAJECTORIES)?;
    for turn in 1..=limit {
        chat.apply_data_frame(bound(&id, turn, turn), &id)?;
    }
    let version = chat.version().clone();
    let overflow = bound(&id, limit + 1, limit + 1);
    assert_eq!(
        chat.apply_data_frame(overflow.clone(), &id),
        Err(RoamieError::TrajectoryLimitExceeded)
    );
    assert_eq!(chat.version(), &version);
    let next = id.successor(id.channel.clone())?;
    chat.reconnect(next.clone(), chat.environment())?;
    chat.apply_data_frame(overflow, &next)?;
    assert_eq!(chat.active_trajectories().count(), 1);
    Ok(())
}
