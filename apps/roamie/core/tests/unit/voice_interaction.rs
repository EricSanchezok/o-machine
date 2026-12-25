// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    RoamieError,
    contract::{
        avatar::AvatarIntent,
        connection::AuthenticationState,
        identifiers::{ChannelEventId, LocalAttachmentId, LocalMessageId},
        lifecycle::{ApplicationState, NetworkState},
        voice::{
            SpeechAvailability, VoiceCaptureState, VoiceEffect, VoiceInputFormat,
            VoiceInteractionMode, VoiceSnapshot,
        },
    },
};
use proto::{
    StreamFrame,
    event::{AssistantTurn, EventKind, Part},
    wire::DataServerFrame,
};

use super::fixtures::{
    TestResult, ack, awaiting_reply, echo, live, online, replay, reply, session, start,
};

#[test]
fn hands_free_speaks_only_a_new_attributable_reply_on_the_existing_recorder() -> TestResult {
    let (mut chat, id) = awaiting_reply()?;
    let mut interrupted = reply(&id, 13, Some(8));
    interrupted.interrupted = true;
    let mut no_text = reply(&id, 14, Some(8));
    no_text.kind = EventKind::Assistant(AssistantTurn {
        parts: vec![Part::text(" ")],
        ..AssistantTurn::default()
    });
    for unrelated in [
        DataServerFrame::Stream {
            turn_id: 2,
            frame: StreamFrame::Text {
                text: "private thought".to_owned(),
            },
        },
        live(reply(&id, 9, None)),
        live(reply(&id, 10, Some(4))),
        replay(vec![reply(&id, 12, Some(8))]),
        live(reply(&id, 12, Some(8))),
        live(interrupted),
        live(no_text),
    ] {
        assert_eq!(chat.apply_data_frame(unrelated, &id)?, None);
        assert_eq!(chat.snapshot().avatar, AvatarIntent::Waiting);
    }
    let valid = live(reply(&id, 16, Some(8)));
    let Some(VoiceEffect::PlayReply {
        operation_id,
        event_id,
    }) = chat.apply_data_frame(valid.clone(), &id)?
    else {
        return Err("missing correlated playback".into());
    };
    assert_eq!(event_id.get(), 16);
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Speaking);
    assert_eq!(chat.apply_data_frame(valid.clone(), &id)?, None);
    assert_eq!(
        chat.start_voice_capture(
            VoiceInteractionMode::HandsFree,
            VoiceInputFormat::Dictation,
            &id
        ),
        Err(RoamieError::InvalidTransition)
    );
    let recorder = chat.voice_snapshot().capture;
    assert!(matches!(recorder, VoiceCaptureState::Listening { .. }));
    chat.on_playback_finished(operation_id, &id)?;
    assert_eq!(chat.voice_snapshot().capture, recorder);
    assert_eq!(
        chat.on_playback_finished(operation_id, &id),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(chat.apply_data_frame(valid, &id)?, None);
    assert_eq!(chat.snapshot().avatar, AvatarIntent::Listening);
    Ok(())
}

#[test]
fn skipping_a_failed_reading_cannot_replay_it_or_reopen_a_muted_call() -> TestResult {
    let (mut chat, id) = awaiting_reply()?;
    let message = live(reply(&id, 12, Some(8)));
    let Some(VoiceEffect::PlayReply { operation_id, .. }) =
        chat.apply_data_frame(message.clone(), &id)?
    else {
        return Err("missing playback".into());
    };
    let recorder = chat.voice_snapshot().capture;
    chat.clear_failed_operation(operation_id, &id)?;
    assert_eq!(chat.voice_snapshot().capture, recorder);
    assert_eq!(chat.apply_data_frame(message, &id)?, None);
    chat.interrupt_voice(&id)?;
    assert_eq!(
        chat.clear_failed_operation(operation_id, &id),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(chat.snapshot().voice, VoiceSnapshot::default());
    Ok(())
}

#[test]
fn interrupting_playback_consumes_the_old_operation_and_keeps_the_first_onset() -> TestResult {
    let (mut chat, id) = awaiting_reply()?;
    let Some(VoiceEffect::PlayReply { operation_id, .. }) =
        chat.apply_data_frame(live(reply(&id, 12, Some(8))), &id)?
    else {
        return Err("missing playback".into());
    };
    let VoiceCaptureState::Listening {
        operation_id: input,
        ..
    } = chat.voice_snapshot().capture
    else {
        return Err("playback lost the microphone".into());
    };
    chat.on_speech_detected(input, &id)?;
    assert_eq!(
        chat.on_playback_finished(operation_id, &id),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(
        chat.on_speech_detected(operation_id, &id),
        Err(RoamieError::StaleOperation)
    );
    assert!(matches!(chat.on_speech_ended(input, &id)?,
        Some(VoiceEffect::TranscribeUtterance { operation_id: finished, .. }) if finished != input && finished != operation_id));
    Ok(())
}

#[test]
fn a_follow_up_while_waiting_retires_the_previous_reply_and_timer() -> TestResult {
    let (mut chat, id) = awaiting_reply()?;
    let VoiceCaptureState::Listening { operation_id, .. } = chat.voice_snapshot().capture else {
        return Err("no recorder while waiting".into());
    };
    chat.on_speech_detected(operation_id, &id)?;
    assert_eq!(
        chat.apply_data_frame(live(reply(&id, 9, Some(8))), &id)?,
        None
    );
    let Some(VoiceEffect::TranscribeUtterance {
        operation_id: recognition,
        ..
    }) = chat.on_speech_ended(operation_id, &id)?
    else {
        return Err("missing follow-up".into());
    };
    let next = LocalMessageId::new(701)?;
    assert_eq!(
        chat.submit_transcript(recognition, next, "只看今天的".into(), &id),
        Err(RoamieError::InvalidTransition)
    );
    chat.accept_utterance(recognition, next, "只看今天的", false, &id)?;
    chat.prepare_delivery(next, &id)?;
    chat.apply_data_frame(ack(next, 10), &id)?;
    assert_eq!(
        chat.expire_reply_wait(LocalMessageId::new(700)?, &id),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(
        chat.apply_data_frame(live(reply(&id, 11, Some(8))), &id)?,
        None
    );
    assert!(
        matches!(chat.apply_data_frame(live(reply(&id, 12, Some(10))), &id)?,
        Some(VoiceEffect::PlayReply { event_id, .. }) if event_id.get() == 12)
    );
    Ok(())
}

#[test]
fn pressing_and_releasing_can_queue_audio_without_recognition_or_network() -> TestResult {
    let (mut chat, id) = session()?;
    let mut environment = online();
    environment.network = NetworkState::Offline;
    environment.device.voice.recognition = SpeechAvailability::Unavailable;
    chat.update_environment(environment, &id)?;
    let operation_id = start(
        &mut chat,
        &id,
        VoiceInteractionMode::PushToTalk,
        VoiceInputFormat::AudioMessage,
    )?;
    chat.on_speech_detected(operation_id, &id)?;
    assert_eq!(chat.on_speech_ended(operation_id, &id)?, None);
    chat.finish_voice_capture(operation_id, &id)?;
    let local_id = LocalMessageId::new(44)?;
    let attachment = LocalAttachmentId::new(12)?;
    assert_eq!(
        chat.submit_transcript(operation_id, local_id, "wrong format".into(), &id),
        Err(RoamieError::StaleOperation)
    );
    chat.submit_recording(operation_id, local_id, attachment, &id)?;
    assert_eq!(chat.snapshot().voice, VoiceSnapshot::default());
    assert_eq!(
        chat.snapshot().chat.outbox[0]
            .message
            .content
            .attachments
            .len(),
        1
    );
    assert_eq!(
        chat.submit_recording(operation_id, local_id, attachment, &id),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(
        chat.prepare_delivery(local_id, &id),
        Err(RoamieError::NetworkUnavailable)
    );
    Ok(())
}

#[test]
fn cancelled_recognition_cannot_submit_into_a_later_capture() -> TestResult {
    let (mut chat, id) = session()?;
    let first = start(
        &mut chat,
        &id,
        VoiceInteractionMode::PushToTalk,
        VoiceInputFormat::Dictation,
    )?;
    chat.finish_voice_capture(first, &id)?;
    assert_eq!(chat.interrupt_voice(&id)?, Some(VoiceEffect::StopAudio));
    assert_eq!(chat.interrupt_voice(&id)?, None);
    let second = start(
        &mut chat,
        &id,
        VoiceInteractionMode::PushToTalk,
        VoiceInputFormat::Dictation,
    )?;
    chat.finish_voice_capture(second, &id)?;
    let local_id = LocalMessageId::new(9)?;
    let before = chat.snapshot();
    assert_eq!(
        chat.submit_transcript(first, local_id, "cancelled".into(), &id),
        Err(RoamieError::StaleOperation)
    );
    assert_eq!(
        chat.submit_transcript(second, local_id, "  ".into(), &id),
        Err(RoamieError::EmptyMessage)
    );
    assert_eq!(chat.snapshot(), before);
    chat.submit_transcript(second, local_id, "accepted".into(), &id)?;
    assert_eq!(chat.snapshot().chat.outbox.len(), 1);
    Ok(())
}

#[test]
fn background_revocation_and_offline_interrupt_without_automatic_resume() -> TestResult {
    let mut background = online();
    background.application = ApplicationState::Background;
    let mut revoked = online();
    revoked.authentication = AuthenticationState::Revoked;
    let mut offline = online();
    offline.network = NetworkState::Offline;
    let mut denied = online();
    denied.device.voice.microphone_permitted = false;
    for environment in [background, revoked, offline, denied] {
        let (mut chat, id) = awaiting_reply()?;
        let Some(VoiceEffect::PlayReply { operation_id, .. }) =
            chat.apply_data_frame(live(reply(&id, 10, Some(8))), &id)?
        else {
            return Err("missing playback".into());
        };
        assert_eq!(
            chat.update_environment(environment, &id)?,
            Some(VoiceEffect::StopAudio)
        );
        assert!(chat.on_playback_finished(operation_id, &id).is_err());
        assert_eq!(chat.snapshot().voice, VoiceSnapshot::default());
    }
    Ok(())
}

#[test]
fn manual_history_playback_does_not_need_microphone_permission() -> TestResult {
    let (mut chat, id) = session()?;
    let mut environment = online();
    environment.device.voice.microphone_permitted = false;
    chat.update_environment(environment, &id)?;
    assert_eq!(
        chat.start_voice_capture(
            VoiceInteractionMode::HandsFree,
            VoiceInputFormat::Dictation,
            &id
        ),
        Err(RoamieError::MicrophonePermissionDenied)
    );
    chat.apply_data_frame(replay(vec![reply(&id, 7, None)]), &id)?;
    let VoiceEffect::PlayReply { operation_id, .. } =
        chat.read_reply_aloud(ChannelEventId::new(7)?, &id)?
    else {
        return Err("missing manual playback".into());
    };
    chat.on_playback_finished(operation_id, &id)?;
    assert_eq!(chat.snapshot().voice, VoiceSnapshot::default());
    Ok(())
}

#[test]
fn device_speech_does_not_assume_an_offline_recognizer() -> TestResult {
    let (mut chat, id) = session()?;
    let mut environment = online();
    environment.network = NetworkState::Offline;
    environment.device.voice.recognition = SpeechAvailability::OnlineOnly;
    chat.update_environment(environment, &id)?;
    assert_eq!(
        chat.start_voice_capture(
            VoiceInteractionMode::PushToTalk,
            VoiceInputFormat::Dictation,
            &id
        ),
        Err(RoamieError::NetworkUnavailable)
    );
    environment.device.voice.recognition = SpeechAvailability::OnDevice;
    chat.update_environment(environment, &id)?;
    start(
        &mut chat,
        &id,
        VoiceInteractionMode::PushToTalk,
        VoiceInputFormat::Dictation,
    )?;
    Ok(())
}

#[test]
fn trimming_history_keeps_voice_correlation_without_replaying_evicted_replies() -> TestResult {
    let (mut chat, id) = awaiting_reply()?;
    let historical = reply(&id, 9, Some(8));
    super::fixtures::commit_page(
        &mut chat,
        None,
        vec![echo(&id, 8, LocalMessageId::new(700)?), historical.clone()],
        false,
        &id,
    )?;
    assert_eq!(chat.trim_synchronized_history(0, &id)?, 1);
    assert_eq!(chat.apply_data_frame(live(historical), &id)?, None);
    assert!(
        matches!(chat.apply_data_frame(live(reply(&id, 10, Some(8))), &id)?,
        Some(VoiceEffect::PlayReply { event_id, .. }) if event_id.get() == 10)
    );
    Ok(())
}
