// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    ChatSession,
    contract::{
        chat::{MessageDraft, SendMessageInput},
        connection::{AuthenticationState, ConnectionState, SessionEnvironment},
        identifiers::{LocalMessageId, SessionGeneration, VoiceOperationId},
        lifecycle::{ApplicationState, DeviceCapabilities, NetworkState},
        machine::{ChannelIdentity, SessionId},
        voice::{
            SpeechAvailability, VoiceCapabilities, VoiceEffect, VoiceInputFormat,
            VoiceInteractionMode,
        },
    },
};
use proto::{
    MachineId, PlaneAccess, SourceId,
    event::{AssistantTurn, Event, EventKind, EventStream, Part},
    wire::DataServerFrame,
};

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

pub(super) fn session() -> TestResult<(ChatSession, SessionId)> {
    let id = SessionId {
        channel: ChannelIdentity {
            machine_id: MachineId::from_sha256_bytes(&[1; 32]),
            source_id: SourceId::new("mobile:private-label")?,
        },
        generation: SessionGeneration::new(1)?,
    };
    Ok((ChatSession::new(id.clone(), online()), id))
}

pub(super) fn online() -> SessionEnvironment {
    SessionEnvironment {
        application: ApplicationState::Foreground,
        network: NetworkState::Online,
        authentication: AuthenticationState::Authenticated,
        planes: PlaneAccess {
            data: true,
            control: true,
            extension: false,
        },
        data: ConnectionState::Connected,
        signal: ConnectionState::Connected,
        device: DeviceCapabilities {
            voice: VoiceCapabilities {
                microphone_permitted: true,
                allow_background_playback: false,
                recognition: SpeechAvailability::OnDevice,
                playback: SpeechAvailability::OnDevice,
            },
            notifications_permitted: false,
        },
    }
}

pub(super) fn send(local_message_id: LocalMessageId, text: &str) -> SendMessageInput {
    SendMessageInput {
        priority: proto::Priority::High,
        local_message_id,
        draft: MessageDraft {
            text: text.to_owned(),
            attachments: vec![],
        },
        reply_to: None,
    }
}

pub(super) fn reply(session_id: &SessionId, id: u64, reply_to: Option<u64>) -> Event {
    Event {
        id,
        stream: EventStream::Channel(session_id.channel.source_id.clone()),
        source: None,
        kind: EventKind::Assistant(AssistantTurn {
            parts: vec![Part::text("private reply")],
            ..AssistantTurn::default()
        }),
        interrupted: false,
        idempotency_key: None,
        reply_to,
        created_at: 1_760_000_000_000,
    }
}

pub(super) fn echo(session_id: &SessionId, id: u64, local_id: LocalMessageId) -> Event {
    Event {
        kind: EventKind::User {
            parts: vec![Part::text("private input")],
        },
        idempotency_key: Some(local_id.idempotency_key()),
        ..reply(session_id, id, None)
    }
}

pub(super) fn ack(message_id: LocalMessageId, event_id: u64) -> DataServerFrame {
    DataServerFrame::Ack {
        idempotency_key: message_id.idempotency_key(),
        event_id,
    }
}

pub(super) fn live(event: Event) -> DataServerFrame {
    DataServerFrame::Event { event }
}

pub(super) fn replay(events: Vec<Event>) -> DataServerFrame {
    DataServerFrame::Sync {
        events,
        has_more: false,
    }
}

/// Emulates a successful atomic storage commit. Failure and race tests keep the prepared page.
pub(super) fn commit_page(
    chat: &mut ChatSession,
    since: Option<o_machine_roamie_core::contract::identifiers::ChannelEventId>,
    events: Vec<Event>,
    has_more: bool,
    id: &SessionId,
) -> o_machine_roamie_core::Result<()> {
    let page = chat.prepare_history_page(since, events, has_more, id)?;
    chat.apply_committed_page(page)
}

pub(super) fn start(
    chat: &mut ChatSession,
    id: &SessionId,
    mode: VoiceInteractionMode,
    format: VoiceInputFormat,
) -> TestResult<VoiceOperationId> {
    match chat.start_voice_capture(mode, format, id)? {
        VoiceEffect::StartCapture { operation_id, .. } => Ok(operation_id),
        _ => Err("expected microphone activation".into()),
    }
}

pub(super) fn awaiting_reply() -> TestResult<(ChatSession, SessionId)> {
    let (mut chat, id) = awaiting_ack()?;
    chat.apply_data_frame(ack(LocalMessageId::new(700)?, 8), &id)?;
    Ok((chat, id))
}

pub(super) fn awaiting_ack() -> TestResult<(ChatSession, SessionId)> {
    let (mut chat, id) = session()?;
    let operation_id = start(
        &mut chat,
        &id,
        VoiceInteractionMode::HandsFree,
        VoiceInputFormat::Dictation,
    )?;
    assert_eq!(chat.on_speech_ended(operation_id, &id)?, None);
    chat.on_speech_detected(operation_id, &id)?;
    let Some(VoiceEffect::TranscribeUtterance {
        operation_id: recognition,
        ..
    }) = chat.on_speech_ended(operation_id, &id)?
    else {
        return Err("missing transcript request".into());
    };
    assert_ne!(operation_id, recognition);
    let local_id = LocalMessageId::new(700)?;
    chat.submit_transcript(recognition, local_id, "dictated input".into(), &id)?;
    chat.prepare_delivery(local_id, &id)?;
    Ok((chat, id))
}
