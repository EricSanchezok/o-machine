// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    ChatSession, RoamieError,
    contract::{
        connection::SynchronizationState,
        delivery::{ChannelRecovery, MessageDeliveryState},
        identifiers::{ChannelEventId, LocalMessageId},
        voice::{VoiceEffect, VoiceInputFormat, VoiceInteractionMode, VoiceSnapshot},
    },
};
use proto::SourceId;

use super::fixtures::{TestResult, ack, echo, online, replay, reply, send, session};

#[test]
fn only_the_live_hands_free_transcription_can_return_to_listening() -> TestResult {
    let (mut chat, id) = session()?;
    for mode in [
        VoiceInteractionMode::PushToTalk,
        VoiceInteractionMode::HandsFree,
    ] {
        let VoiceEffect::StartCapture { operation_id, .. } =
            chat.start_voice_capture(mode, VoiceInputFormat::Dictation, &id)?
        else {
            return Err("expected capture".into());
        };
        assert_eq!(
            chat.clear_failed_operation(operation_id, &id),
            Err(RoamieError::StaleOperation)
        );
        if mode == VoiceInteractionMode::HandsFree {
            let listening = chat.voice_snapshot().capture;
            chat.on_speech_detected(operation_id, &id)?;
            let Some(VoiceEffect::TranscribeUtterance {
                operation_id: recognition,
                ..
            }) = chat.on_speech_ended(operation_id, &id)?
            else {
                return Err("expected transcription".into());
            };
            chat.clear_failed_operation(recognition, &id)?;
            assert_eq!(chat.voice_snapshot().capture, listening);
            assert_eq!(
                chat.accept_utterance(recognition, LocalMessageId::new(55)?, "late", false, &id),
                Err(RoamieError::StaleOperation)
            );
            assert!(chat.snapshot().chat.outbox.is_empty());
        } else {
            chat.finish_voice_capture(operation_id, &id)?;
        }
        assert_eq!(
            chat.clear_failed_operation(operation_id, &id),
            Err(RoamieError::StaleOperation)
        );
        chat.interrupt_voice(&id)?;
        assert_eq!(
            chat.clear_failed_operation(operation_id, &id),
            Err(RoamieError::StaleOperation)
        );
    }
    Ok(())
}

#[test]
fn process_restart_restores_only_durable_progress_and_stable_send_intents() -> TestResult {
    let (mut chat, id) = session()?;
    super::fixtures::commit_page(&mut chat, None, vec![reply(&id, 90, None)], false, &id)?;
    let sending = LocalMessageId::new(1)?;
    let confirmed = LocalMessageId::new(2)?;
    let queued = LocalMessageId::new(3)?;
    for message in [sending, confirmed, queued] {
        chat.enqueue_message(send(message, "same payload"), &id)?;
    }
    let first = chat.prepare_delivery(sending, &id)?;
    chat.prepare_delivery(confirmed, &id)?;
    chat.apply_data_frame(ack(confirmed, 110), &id)?;
    chat.start_voice_capture(
        VoiceInteractionMode::HandsFree,
        VoiceInputFormat::Dictation,
        &id,
    )?;
    let bytes = serde_json::to_vec(&chat.recovery_state())?;
    drop(chat);
    let state: ChannelRecovery = serde_json::from_slice(&bytes)?;
    let next = id.successor(id.channel.clone())?;
    let mut fresh = ChatSession::recover(state, next.clone(), online())?;
    let snapshot = fresh.snapshot();
    assert_eq!(snapshot.voice, VoiceSnapshot::default());
    assert!(snapshot.chat.active_trajectories.is_empty());
    assert_eq!(
        snapshot.chat.history.last_synchronized_event_id,
        Some(ChannelEventId::new(90)?)
    );
    assert_eq!(
        snapshot.chat.history.last_seen_event_id,
        Some(ChannelEventId::new(110)?)
    );
    assert_eq!(
        snapshot.chat.history.synchronization,
        SynchronizationState::Pending
    );
    assert_eq!(
        snapshot.chat.outbox[0].delivery,
        MessageDeliveryState::OutcomeUnknown
    );
    assert_eq!(
        snapshot.chat.outbox[2].delivery,
        MessageDeliveryState::Queued
    );
    assert_eq!(
        fresh.prepare_delivery(confirmed, &next),
        Err(RoamieError::InvalidTransition)
    );
    assert_eq!(fresh.prepare_delivery(sending, &next)?.frame, first.frame);
    fresh.apply_data_frame(replay(vec![echo(&next, 110, confirmed)]), &next)?;
    assert_eq!(fresh.snapshot().chat.outbox.len(), 2);
    Ok(())
}

#[test]
fn observing_persistence_before_restart_does_not_suppress_a_missing_cached_row() -> TestResult {
    let (mut chat, id) = session()?;
    let message_id = LocalMessageId::new(55)?;
    chat.enqueue_message(send(message_id, "input"), &id)?;
    chat.prepare_delivery(message_id, &id)?;
    chat.apply_data_frame(replay(vec![echo(&id, 71, message_id)]), &id)?;
    let next = id.successor(id.channel.clone())?;
    let mut fresh = ChatSession::recover(chat.recovery_state(), next.clone(), online())?;
    assert_eq!(fresh.snapshot().chat.visible_pending_messages().count(), 1);
    fresh.apply_data_frame(ack(message_id, 71), &next)?;
    assert_eq!(fresh.snapshot().chat.visible_pending_messages().count(), 1);
    fresh.apply_data_frame(replay(vec![echo(&next, 71, message_id)]), &next)?;
    assert!(fresh.snapshot().chat.outbox.is_empty());
    assert_eq!(fresh.snapshot().chat.messages.len(), 1);
    Ok(())
}

#[test]
fn corrupt_and_cross_channel_queues_are_rejected_before_publication() -> TestResult {
    let (mut chat, id) = session()?;
    let local_id = LocalMessageId::new(12)?;
    chat.enqueue_message(send(local_id, "draft"), &id)?;
    let mut state = chat.recovery_state();
    state.channel.source_id = SourceId::new("mobile:other")?;
    assert!(matches!(
        ChatSession::recover(state, id.clone(), online()),
        Err(RoamieError::ChannelMismatch)
    ));
    let mut duplicate = chat.recovery_state();
    duplicate.outbox.push(duplicate.outbox[0].clone());
    let mut invalid_attempt = chat.recovery_state();
    invalid_attempt.outbox[0].attempts = 1;
    let mut empty = chat.recovery_state();
    empty.outbox[0].message.content.text.clear();
    for corrupted in [duplicate, invalid_attempt, empty] {
        assert!(matches!(
            ChatSession::recover(corrupted, id.clone(), online()),
            Err(RoamieError::InvalidRecoveryState)
        ));
    }
    Ok(())
}

#[test]
fn lost_or_unattributed_voice_reply_can_time_out_without_cancelling_the_send() -> TestResult {
    let (mut chat, id) = session()?;
    let VoiceEffect::StartCapture { operation_id, .. } = chat.start_voice_capture(
        VoiceInteractionMode::HandsFree,
        VoiceInputFormat::Dictation,
        &id,
    )?
    else {
        return Err("expected new capture".into());
    };
    let message_id = LocalMessageId::new(55)?;
    chat.on_speech_detected(operation_id, &id)?;
    let Some(VoiceEffect::TranscribeUtterance {
        operation_id: recognition,
        ..
    }) = chat.on_speech_ended(operation_id, &id)?
    else {
        return Err("expected transcription".into());
    };
    chat.accept_utterance(recognition, message_id, "hello", false, &id)?;
    assert_eq!(
        chat.expire_reply_wait(LocalMessageId::new(56)?, &id),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(
        chat.expire_reply_wait(message_id, &id)?,
        VoiceEffect::StopAudio
    );
    assert_eq!(chat.snapshot().voice, VoiceSnapshot::default());
    assert_eq!(chat.snapshot().chat.outbox.len(), 1);
    let VoiceEffect::StartCapture {
        operation_id: new_capture,
        ..
    } = chat.start_voice_capture(
        VoiceInteractionMode::HandsFree,
        VoiceInputFormat::Dictation,
        &id,
    )?
    else {
        return Err("expected new capture".into());
    };
    assert_eq!(
        chat.on_voice_operation_failed(operation_id, &id),
        Err(RoamieError::StaleOperation)
    );
    chat.on_voice_operation_failed(new_capture, &id)?;
    assert_eq!(chat.snapshot().voice, VoiceSnapshot::default());
    Ok(())
}
