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
    pub(super) fn avatar_intent(&self) -> AvatarIntent {
        if self.voice.playback != SpeechPlaybackState::Idle {
            AvatarIntent::Speaking
        } else if matches!(self.voice.capture, VoiceCaptureState::Listening { .. }) {
            AvatarIntent::Listening
        } else if self.voice.recognition != SpeechRecognitionState::Idle {
            AvatarIntent::Transcribing
        } else if matches!(self.voice.capture, VoiceCaptureState::StagingAudio { .. })
            || self.voice.conversation != VoiceConversationState::Idle
            || !self.active_trajectories.is_empty()
        {
            AvatarIntent::Waiting
        } else {
            AvatarIntent::Idle
        }
    }
}
