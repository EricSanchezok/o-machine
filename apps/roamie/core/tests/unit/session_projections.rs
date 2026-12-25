// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    chat_reducer::{bound, stream},
    fixtures::{TestResult, awaiting_reply, live, online, reply, send, session, start},
};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        avatar::AvatarIntent,
        cancellation::CancellationScope,
        connection::ConnectionState,
        identifiers::{ChannelEventId, LocalMessageId, TurnId},
        lifecycle::ApplicationState,
        voice::{VoiceEffect, VoiceInputFormat, VoiceInteractionMode, VoiceSnapshot},
    },
};
use proto::{SourceId, StreamFrame};

#[test]
fn lightweight_reads_and_scoped_revisions_isolate_voice_and_device_changes() -> TestResult {
    let (mut chat, id) = session()?;
    chat.enqueue_message(send(LocalMessageId::new(1)?, "pending"), &id)?;
    chat.apply_data_frame(live(reply(&id, 12, None)), &id)?;
    let messages_revision = chat.version().projections.conversation;
    let operation = start(
        &mut chat,
        &id,
        VoiceInteractionMode::PushToTalk,
        VoiceInputFormat::Dictation,
    )?;
    let capture = chat.version().projections;
    assert!(capture.voice > messages_revision);
    assert_eq!(capture.conversation, messages_revision);
    assert_eq!(chat.avatar_intent(), AvatarIntent::Listening);
    chat.apply_data_frame(bound(&id, 9, 11), &id)?;
    let thinking = chat.version().projections;
    assert!(thinking.trajectories > capture.voice);
    assert_eq!(thinking.voice, capture.voice);
    let mut environment = online();
    environment.signal = ConnectionState::Disconnected;
    chat.update_environment(environment, &id)?;
    assert_eq!(chat.environment(), environment);
    assert_eq!(chat.version().projections.conversation, messages_revision);
    assert!(chat.version().projections.environment > thinking.trajectories);
    chat.finish_voice_capture(operation, &id)?;
    let receipt =
        chat.submit_transcript(operation, LocalMessageId::new(2)?, "second".into(), &id)?;
    assert_eq!(receipt.local_message_id, LocalMessageId::new(2)?);
    let submitted = chat.version();
    assert_eq!(submitted.projections.voice, submitted.revision);
    assert_eq!(submitted.projections.conversation, submitted.revision);
    assert_eq!(chat.outbox_entries().len(), 2);
    assert_eq!(
        chat.messages().next().map(|m| m.event_id),
        Some(ChannelEventId::new(12)?)
    );
    Ok(())
}

#[test]
fn cancellation_targets_only_exclusively_owned_active_turns_and_never_retires_them_locally()
-> TestResult {
    let (mut chat, id) = session()?;
    let mut foreign = id.clone();
    foreign.channel.source_id = SourceId::new("desktop:home")?;
    for frame in [
        bound(&foreign, 9, 77),
        bound(&id, 9, 8),
        bound(&id, 3, 7),
        bound(&id, 5, 9),
    ] {
        chat.apply_data_frame(frame, &id)?;
    }
    let before = chat.snapshot();
    let all = CancellationScope::ActiveChannelTrajectories;
    let plan = chat.prepare_cancellation(all, &id)?;
    assert_eq!(plan.turn_ids, [TurnId::new(3)?, TurnId::new(5)?]);
    let shared = CancellationScope::Trajectory {
        turn_id: TurnId::new(9)?,
    };
    assert_eq!(
        chat.prepare_cancellation(shared, &id),
        Err(RoamieError::CancellationUnavailable)
    );
    let selected = CancellationScope::Trajectory {
        turn_id: TurnId::new(3)?,
    };
    assert_eq!(
        chat.prepare_cancellation(selected, &id)?.turn_ids,
        [TurnId::new(3)?]
    );
    assert_eq!(chat.snapshot(), before);
    chat.apply_data_frame(stream(3, StreamFrame::End { event_id: None }), &id)?;
    assert_eq!(
        chat.prepare_cancellation(selected, &id),
        Err(RoamieError::CancellationUnavailable)
    );
    let mut data_only = online();
    data_only.planes.control = false;
    chat.update_environment(data_only, &id)?;
    assert_eq!(
        chat.prepare_cancellation(all, &id),
        Err(RoamieError::CancellationUnavailable)
    );
    Ok(())
}

#[test]
fn transient_inactivity_allows_released_push_to_talk_but_never_new_capture() -> TestResult {
    let (mut chat, id) = session()?;
    let operation = start(
        &mut chat,
        &id,
        VoiceInteractionMode::PushToTalk,
        VoiceInputFormat::Dictation,
    )?;
    chat.finish_voice_capture(operation, &id)?;
    let mut environment = online();
    environment.application = ApplicationState::Inactive;
    assert_eq!(chat.update_environment(environment, &id)?, None);
    let receipt =
        chat.submit_transcript(operation, LocalMessageId::new(1)?, "released".into(), &id)?;
    assert_eq!(receipt.session_id, id);
    assert_eq!(
        chat.start_voice_capture(
            VoiceInteractionMode::PushToTalk,
            VoiceInputFormat::Dictation,
            &id
        ),
        Err(RoamieError::SpeechUnavailable)
    );
    Ok(())
}

#[test]
fn authorized_background_playback_never_reopens_the_microphone() -> TestResult {
    for resume in [false, true] {
        let (mut chat, id) = awaiting_reply()?;
        let o_machine_roamie_core::contract::voice::VoiceCaptureState::Listening {
            operation_id: capture_id,
            ..
        } = chat.voice_snapshot().capture
        else {
            return Err("no listening capture".into());
        };
        let Some(VoiceEffect::PlayReply { operation_id, .. }) =
            chat.apply_data_frame(live(reply(&id, 9, Some(8))), &id)?
        else {
            return Err("no playback".into());
        };
        let mut background = online();
        background.device.voice.allow_background_playback = true;
        background.application = ApplicationState::Background;
        assert_eq!(
            chat.update_environment(background, &id)?,
            Some(VoiceEffect::StopCapture {
                operation_id: capture_id
            })
        );
        assert_eq!(chat.avatar_intent(), AvatarIntent::Speaking);
        assert_eq!(
            chat.voice_snapshot().capture,
            o_machine_roamie_core::contract::voice::VoiceCaptureState::Idle
        );
        assert_eq!(
            chat.on_speech_detected(capture_id, &id),
            Err(RoamieError::StaleOperation)
        );
        // Repeated background updates must not re-emit StopCapture once detached.
        assert_eq!(chat.update_environment(background, &id)?, None);
        if resume {
            chat.update_environment(online(), &id)?;
        }
        chat.on_playback_finished(operation_id, &id)?;
        assert_eq!(chat.voice_snapshot(), VoiceSnapshot::default());
    }
    Ok(())
}
