// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One-shot audio commands and persistent UI state travel separately.

use super::SessionId;
use o_machine_roamie_core::{RoamieError, contract::voice, runtime};

mirror_enum!(
    SpeechAvailability,
    voice::SpeechAvailability,
    Unavailable,
    OnlineOnly,
    OnDevice
);
mirror_enum!(
    VoiceInteractionMode,
    voice::VoiceInteractionMode,
    PushToTalk,
    HandsFree
);
mirror_enum!(
    VoiceInputFormat,
    voice::VoiceInputFormat,
    AudioMessage,
    Dictation
);
mirror_enum!(
    UtteranceOutcome,
    runtime::UtteranceOutcome,
    Enqueued,
    AwaitingContinuation,
    Skipped,
    AlreadyDiscarded
);

#[derive(Clone, uniffi::Record)]
pub struct ResolvedSpeech {
    pub namespace: String,
    pub revision: String,
    pub recognition: SpeechAvailability,
    pub playback: SpeechAvailability,
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct VoiceCapabilities {
    pub microphone_permitted: bool,
    pub allow_background_playback: bool,
    pub recognition: SpeechAvailability,
    pub playback: SpeechAvailability,
}

impl From<VoiceCapabilities> for voice::VoiceCapabilities {
    fn from(device: VoiceCapabilities) -> Self {
        Self {
            microphone_permitted: device.microphone_permitted,
            allow_background_playback: device.allow_background_playback,
            recognition: device.recognition.into(),
            playback: device.playback.into(),
        }
    }
}

impl From<voice::VoiceCapabilities> for VoiceCapabilities {
    fn from(device: voice::VoiceCapabilities) -> Self {
        Self {
            microphone_permitted: device.microphone_permitted,
            allow_background_playback: device.allow_background_playback,
            recognition: device.recognition.into(),
            playback: device.playback.into(),
        }
    }
}

#[derive(uniffi::Enum)]
pub enum VoiceAction {
    Start {
        mode: VoiceInteractionMode,
        format: VoiceInputFormat,
    },
    SpeechDetected {
        operation_id: String,
    },
    SpeechEnded {
        operation_id: String,
    },
    Finish {
        operation_id: String,
    },
    Play {
        event_id: String,
    },
    PlaybackFinished {
        operation_id: String,
    },
    ClearFailedOperation {
        operation_id: String,
    },
    Failed {
        operation_id: String,
    },
    Interrupt,
}

impl TryFrom<VoiceAction> for runtime::VoiceAction {
    type Error = RoamieError;
    fn try_from(input: VoiceAction) -> Result<Self, Self::Error> {
        Ok(match input {
            VoiceAction::Start { mode, format } => Self::Start {
                mode: mode.into(),
                format: format.into(),
            },
            VoiceAction::SpeechDetected { operation_id } => {
                Self::SpeechDetected(operation_id.try_into()?)
            }
            VoiceAction::SpeechEnded { operation_id } => {
                Self::SpeechEnded(operation_id.try_into()?)
            }
            VoiceAction::Finish { operation_id } => Self::Finish(operation_id.try_into()?),
            VoiceAction::Play { event_id } => Self::Play(event_id.try_into()?),
            VoiceAction::PlaybackFinished { operation_id } => {
                Self::PlaybackFinished(operation_id.try_into()?)
            }
            VoiceAction::ClearFailedOperation { operation_id } => {
                Self::ClearFailedOperation(operation_id.try_into()?)
            }
            VoiceAction::Failed { operation_id } => Self::Failed(operation_id.try_into()?),
            VoiceAction::Interrupt => Self::Interrupt,
        })
    }
}

#[derive(Clone, uniffi::Record)]
pub struct AudioRequest {
    pub session_id: SessionId,
    pub effect: VoiceEffect,
}

impl From<runtime::AudioRequest> for AudioRequest {
    fn from(request: runtime::AudioRequest) -> Self {
        Self {
            session_id: (&request.session_id).into(),
            effect: request.effect.into(),
        }
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum VoiceEffect {
    StartCapture {
        operation_id: String,
        input_format: VoiceInputFormat,
    },
    TranscribeUtterance {
        operation_id: String,
        capture_id: String,
    },
    FinishCapture {
        operation_id: String,
        input_format: VoiceInputFormat,
    },
    StopCapture {
        operation_id: String,
    },
    StopAudio,
    PlayReply {
        operation_id: String,
        event_id: String,
    },
}

impl From<voice::VoiceEffect> for VoiceEffect {
    fn from(value: voice::VoiceEffect) -> Self {
        match value {
            voice::VoiceEffect::StartCapture {
                operation_id,
                input_format,
            } => Self::StartCapture {
                operation_id: operation_id.into(),
                input_format: input_format.into(),
            },
            voice::VoiceEffect::TranscribeUtterance {
                operation_id,
                capture_id,
            } => Self::TranscribeUtterance {
                operation_id: operation_id.into(),
                capture_id: capture_id.into(),
            },
            voice::VoiceEffect::FinishCapture {
                operation_id,
                input_format,
            } => Self::FinishCapture {
                operation_id: operation_id.into(),
                input_format: input_format.into(),
            },
            voice::VoiceEffect::StopCapture { operation_id } => Self::StopCapture {
                operation_id: operation_id.into(),
            },
            voice::VoiceEffect::StopAudio => Self::StopAudio,
            voice::VoiceEffect::PlayReply {
                operation_id,
                event_id,
            } => Self::PlayReply {
                operation_id: operation_id.into(),
                event_id: event_id.into(),
            },
        }
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum VoiceCaptureState {
    Idle,
    Listening {
        operation_id: String,
        speech_detected: bool,
    },
    StagingAudio {
        operation_id: String,
    },
}

impl From<voice::VoiceCaptureState> for VoiceCaptureState {
    fn from(value: voice::VoiceCaptureState) -> Self {
        match value {
            voice::VoiceCaptureState::Idle => Self::Idle,
            voice::VoiceCaptureState::Listening {
                operation_id,
                speech_detected,
            } => Self::Listening {
                operation_id: operation_id.into(),
                speech_detected,
            },
            voice::VoiceCaptureState::StagingAudio { operation_id } => Self::StagingAudio {
                operation_id: operation_id.into(),
            },
        }
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum SpeechRecognitionState {
    Idle,
    Finalizing { operation_id: String },
}

impl From<voice::SpeechRecognitionState> for SpeechRecognitionState {
    fn from(value: voice::SpeechRecognitionState) -> Self {
        match value {
            voice::SpeechRecognitionState::Idle => Self::Idle,
            voice::SpeechRecognitionState::Finalizing { operation_id } => Self::Finalizing {
                operation_id: operation_id.into(),
            },
        }
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum VoiceConversationState {
    Idle,
    AwaitingReply { local_message_id: String },
}

impl From<voice::VoiceConversationState> for VoiceConversationState {
    fn from(value: voice::VoiceConversationState) -> Self {
        match value {
            voice::VoiceConversationState::Idle => Self::Idle,
            voice::VoiceConversationState::AwaitingReply { local_message_id } => {
                Self::AwaitingReply {
                    local_message_id: local_message_id.into(),
                }
            }
        }
    }
}

#[derive(Clone, uniffi::Enum)]
pub enum SpeechPlaybackState {
    Idle,
    Playing {
        operation_id: String,
        event_id: String,
    },
}

impl From<voice::SpeechPlaybackState> for SpeechPlaybackState {
    fn from(value: voice::SpeechPlaybackState) -> Self {
        match value {
            voice::SpeechPlaybackState::Idle => Self::Idle,
            voice::SpeechPlaybackState::Playing {
                operation_id,
                event_id,
            } => Self::Playing {
                operation_id: operation_id.into(),
                event_id: event_id.into(),
            },
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct VoiceSnapshot {
    pub mode: Option<VoiceInteractionMode>,
    pub input_format: Option<VoiceInputFormat>,
    pub capture: VoiceCaptureState,
    pub recognition: SpeechRecognitionState,
    pub conversation: VoiceConversationState,
    pub playback: SpeechPlaybackState,
}

impl From<voice::VoiceSnapshot> for VoiceSnapshot {
    fn from(state: voice::VoiceSnapshot) -> Self {
        Self {
            mode: state.mode.map(Into::into),
            input_format: state.input_format.map(Into::into),
            capture: state.capture.into(),
            recognition: state.recognition.into(),
            conversation: state.conversation.into(),
            playback: state.playback.into(),
        }
    }
}
