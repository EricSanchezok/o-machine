// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Presentation precedence is deterministic, even during concurrent Foreground work.

use super::ChatSession;
use crate::contract::{
    avatar::AvatarIntent,
    voice::{
        SpeechPlaybackState, SpeechRecognitionState, VoiceCaptureState, VoiceConversationState,
    },
};

impl ChatSession {
    pub fn avatar_intent(&self) -> AvatarIntent {
        let voice = self.voice_snapshot();
        if voice.playback != SpeechPlaybackState::Idle {
            AvatarIntent::Speaking
        } else if matches!(
            voice.capture,
            VoiceCaptureState::Listening {
                speech_detected: true,
                ..
            }
        ) {
            AvatarIntent::Listening
        } else if voice.recognition != SpeechRecognitionState::Idle {
            AvatarIntent::Transcribing
        } else if matches!(voice.capture, VoiceCaptureState::StagingAudio { .. })
            || voice.conversation != VoiceConversationState::Idle
            || self.active_trajectories().next().is_some()
        {
            AvatarIntent::Waiting
        } else if matches!(voice.capture, VoiceCaptureState::Listening { .. }) {
            AvatarIntent::Listening
        } else {
            AvatarIntent::Idle
        }
    }
}
