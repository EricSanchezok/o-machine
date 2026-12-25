// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hands-free calls, push-to-talk capture, recognition and manual playback are separate concerns.
//! Native callbacks carry the operation that requested them.

use serde::{Deserialize, Serialize};

use super::identifiers::{ChannelEventId, LocalMessageId, VoiceOperationId};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechAvailability {
    #[default]
    Unavailable,
    OnlineOnly,
    OnDevice,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceCapabilities {
    pub microphone_permitted: bool,
    /// Host policy for continuing playback already in progress. Never starts a microphone.
    #[serde(default)]
    pub allow_background_playback: bool,
    pub recognition: SpeechAvailability,
    pub playback: SpeechAvailability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceInteractionMode {
    PushToTalk,
    HandsFree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceInputFormat {
    AudioMessage,
    Dictation,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum VoiceCaptureState {
    #[default]
    Idle,
    Listening {
        operation_id: VoiceOperationId,
        speech_detected: bool,
    },
    StagingAudio {
        operation_id: VoiceOperationId,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SpeechRecognitionState {
    #[default]
    Idle,
    Finalizing {
        operation_id: VoiceOperationId,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum VoiceConversationState {
    #[default]
    Idle,
    AwaitingReply {
        local_message_id: LocalMessageId,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SpeechPlaybackState {
    #[default]
    Idle,
    Playing {
        operation_id: VoiceOperationId,
        event_id: ChannelEventId,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceSnapshot {
    pub mode: Option<VoiceInteractionMode>,
    pub input_format: Option<VoiceInputFormat>,
    pub capture: VoiceCaptureState,
    pub recognition: SpeechRecognitionState,
    pub conversation: VoiceConversationState,
    pub playback: SpeechPlaybackState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtteranceAcceptance {
    /// Another completed utterance is already acknowledged and owned by this worker.
    MoreQueued,
    /// Prefix retained; wait for an in-progress continuation utterance to close.
    AwaitingContinuation,
    /// Full utterance group was enqueued into the channel outbox.
    Enqueued,
}

/// One-shot native work. Snapshot restoration must never repeat an audio command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VoiceEffect {
    StartCapture {
        operation_id: VoiceOperationId,
        input_format: VoiceInputFormat,
    },
    TranscribeUtterance {
        operation_id: VoiceOperationId,
        capture_id: VoiceOperationId,
    },
    FinishCapture {
        operation_id: VoiceOperationId,
        input_format: VoiceInputFormat,
    },
    StopCapture {
        operation_id: VoiceOperationId,
    },
    StopAudio,
    PlayReply {
        operation_id: VoiceOperationId,
        event_id: ChannelEventId,
    },
}
