// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::fixtures::{TestResult, ack, awaiting_ack, awaiting_reply, live, replay, reply};
use o_machine_roamie_core::contract::{
    identifiers::LocalMessageId,
    machine::SessionId,
    voice::{VoiceConversationState, VoiceEffect},
};
use proto::{
    StreamFrame, TrajectoryTrigger,
    event::{Part, Source},
    wire::DataServerFrame,
};

fn stream(frame: StreamFrame) -> DataServerFrame {
    DataServerFrame::Stream { turn_id: 4, frame }
}

fn bound(id: &SessionId, event_id: u64) -> DataServerFrame {
    stream(StreamFrame::TrajectoryBound {
        triggers: vec![TrajectoryTrigger::new(
            Some(Source::new(id.channel.source_id.clone(), "mobile")),
            Some(event_id),
        )],
        base_version: 1,
    })
}

fn receipt(id: &SessionId, event_id: u64) -> DataServerFrame {
    let receipt = serde_json::json!({
        "target": id.channel.source_id, "event_id": event_id,
        "status": "sent", "online_sessions": 1
    });
    stream(StreamFrame::CapabilityResult {
        call_id: "c1".to_owned(),
        name: "send".to_owned(),
        parts: vec![Part::text(receipt.to_string())],
        is_error: false,
        staged: false,
    })
}

fn end() -> DataServerFrame {
    stream(StreamFrame::End { event_id: Some(81) })
}

#[test]
fn release_live_event_and_input_ack_can_arrive_in_different_orders() -> TestResult {
    for order in [
        [0, 1, 2, 3],
        [1, 0, 3, 2],
        [1, 2, 3, 0],
        [3, 1, 2, 0],
        [1, 3, 0, 2],
        [3, 0, 1, 2],
    ] {
        let (mut chat, id) = awaiting_ack()?;
        chat.apply_data_frame(bound(&id, 8), &id)?;
        let frames = [
            live(reply(&id, 12, None)),
            receipt(&id, 12),
            end(),
            ack(LocalMessageId::new(700)?, 8),
        ];
        for (index, position) in order.into_iter().enumerate() {
            let effect = chat.apply_data_frame(frames[position].clone(), &id)?;
            if index == 3 {
                assert!(
                    matches!(effect, Some(VoiceEffect::PlayReply { event_id, .. }) if event_id.get() == 12)
                );
            } else {
                assert_eq!(effect, None);
            }
        }
        for frame in frames {
            assert_eq!(chat.apply_data_frame(frame, &id)?, None);
        }
    }
    Ok(())
}

#[test]
fn a_released_send_cannot_override_explicit_or_historical_evidence() -> TestResult {
    let (_, id) = awaiting_reply()?;
    let mut interrupted = reply(&id, 12, None);
    interrupted.interrupted = true;
    for observation in [
        live(reply(&id, 12, Some(6))),
        live(reply(&id, 11, None)),
        replay(vec![reply(&id, 12, None)]),
        live(interrupted),
    ] {
        let (mut chat, id) = awaiting_reply()?;
        for frame in [bound(&id, 8), observation, receipt(&id, 12), end()] {
            assert_eq!(chat.apply_data_frame(frame, &id)?, None);
        }
        assert!(matches!(
            chat.voice_snapshot().conversation,
            VoiceConversationState::AwaitingReply { .. }
        ));
    }
    Ok(())
}

#[test]
fn speculative_failed_foreign_and_malformed_receipts_cannot_authorize_speech() -> TestResult {
    let (_, id) = awaiting_reply()?;
    for case in [
        "staged",
        "failed",
        "foreign",
        "malformed",
        "unrelated",
        "empty",
        "wrong status",
    ] {
        let mut frame = receipt(&id, 12);
        let DataServerFrame::Stream {
            frame:
                StreamFrame::CapabilityResult {
                    staged,
                    is_error,
                    name,
                    parts,
                    ..
                },
            ..
        } = &mut frame
        else {
            return Err("unexpected receipt".into());
        };
        match case {
            "staged" => *staged = true,
            "failed" => *is_error = true,
            "foreign" => {
                parts[0] =
                    Part::text(r#"{"status":"sent","target":"mobile:foreign","event_id":12}"#);
            }
            "empty" => parts.clear(),
            "malformed" => parts[0] = Part::text("private tool data"),
            "unrelated" => *name = "talk".into(),
            _ => parts[0] = Part::text(
                serde_json::json!({"status":"staged","target":id.channel.source_id,"event_id":12})
                    .to_string(),
            ),
        }
        let (mut chat, id) = awaiting_reply()?;
        for frame in [bound(&id, 8), live(reply(&id, 12, None)), frame, end()] {
            assert_eq!(chat.apply_data_frame(frame, &id)?, None, "{case}");
        }
        assert!(!serde_json::to_string(&chat.snapshot())?.contains("private tool data"));
    }
    Ok(())
}

#[test]
fn shared_rebased_aborted_and_multi_answer_turns_remain_manual() -> TestResult {
    let (_, id) = awaiting_reply()?;
    let mut other = id.clone();
    other.channel.source_id = proto::SourceId::new("desktop:other")?;
    for conflict in [
        bound(&id, 9),
        bound(&other, 11),
        receipt(&id, 14),
        stream(StreamFrame::TrajectoryRebased {
            base_version: 3,
            retry: 1,
        }),
        stream(StreamFrame::TrajectoryCoalesced { into_turn_id: 9 }),
        stream(StreamFrame::End { event_id: None }),
        stream(StreamFrame::Error {
            code: "failure".into(),
            message: "private".into(),
            retryable: false,
        }),
    ] {
        let (mut chat, id) = awaiting_reply()?;
        for frame in [
            bound(&id, 8),
            live(reply(&id, 12, None)),
            receipt(&id, 12),
            conflict,
            end(),
        ] {
            assert_eq!(chat.apply_data_frame(frame, &id)?, None);
        }
    }
    Ok(())
}

#[test]
fn duplicate_receipts_and_end_markers_play_once_and_never_use_the_tape_id() -> TestResult {
    let (mut chat, id) = awaiting_reply()?;
    for frame in [
        bound(&id, 8),
        receipt(&id, 12),
        receipt(&id, 12),
        end(),
        end(),
        live(reply(&id, 81, None)),
    ] {
        assert_eq!(chat.apply_data_frame(frame, &id)?, None);
    }
    assert!(matches!(
        chat.apply_data_frame(live(reply(&id, 12, None)), &id)?,
        Some(VoiceEffect::PlayReply { event_id, .. }) if event_id.get() == 12
    ));
    Ok(())
}

#[test]
fn eviction_and_cache_hydration_cannot_revive_a_playback_candidate() -> TestResult {
    use o_machine_roamie_core::contract::history::CachedHistoryPage;
    let (mut chat, id) = awaiting_reply()?;
    let event = reply(&id, 12, None);
    chat.apply_data_frame(bound(&id, 8), &id)?;
    chat.apply_data_frame(live(event.clone()), &id)?;
    let page = chat.prepare_history_page(None, vec![event], false, &id)?;
    let cached = CachedHistoryPage {
        channel: id.channel.clone(),
        before: None,
        has_earlier: false,
        messages: page.messages().to_vec(),
    };
    chat.apply_committed_page(page)?;
    assert_eq!(chat.trim_synchronized_history(0, &id)?, 1);
    chat.hydrate_cached_history(cached, &id)?;
    chat.apply_data_frame(receipt(&id, 12), &id)?;
    assert_eq!(chat.apply_data_frame(end(), &id)?, None);
    Ok(())
}

#[test]
fn explicit_reply_waits_for_its_late_input_ack_and_takes_precedence() -> TestResult {
    let (mut chat, id) = awaiting_ack()?;
    for frame in [
        bound(&id, 8),
        live(reply(&id, 12, None)),
        receipt(&id, 12),
        end(),
        live(reply(&id, 15, Some(8))),
    ] {
        assert_eq!(chat.apply_data_frame(frame, &id)?, None);
    }
    let result = chat.apply_data_frame(ack(LocalMessageId::new(700)?, 8), &id)?;
    assert!(
        matches!(result, Some(VoiceEffect::PlayReply { event_id, .. }) if event_id.get() == 15)
    );
    assert_eq!(chat.version().projections.voice, chat.version().revision);
    Ok(())
}
