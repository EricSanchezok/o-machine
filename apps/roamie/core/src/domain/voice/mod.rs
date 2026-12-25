// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native callbacks are valid only for their original session, operation and phase.

mod capture;
mod playback;

use super::{ChatSession, Projection};
use crate::{
    Result, RoamieError,
    contract::{
        connection::SessionEnvironment,
        identifiers::{ChannelEventId, LocalMessageId, VoiceOperationId},
        lifecycle::{ApplicationState, NetworkState},
        machine::SessionId,
        voice::{
            SpeechAvailability, SpeechPlaybackState, SpeechRecognitionState, VoiceCaptureState,
            VoiceConversationState, VoiceEffect, VoiceInputFormat, VoiceInteractionMode,
            VoiceSnapshot,
        },
    },
};

/// Only retain identifiers for the current wait. A busy channel can displace old candidates,
/// in which case playback stays manual.
const MAX_REPLY_CANDIDATES: usize = proto::runtime::MAX_FOREGROUND_CONCURRENT_TRAJECTORIES;

#[derive(Default)]
pub(super) struct VoiceInteraction {
    snapshot: VoiceSnapshot,
    last_operation: u64,
    // Confirmed endpoints that arrived while the first request was in flight.
    queued_utterances: usize,
    prefix: zeroize::Zeroizing<String>,
    pinned_revision: Option<u64>,
    live_replies: Vec<ChannelEventId>,
    confirmed_answers: Vec<(ChannelEventId, ChannelEventId)>,
}

impl VoiceInteraction {
    fn reset(&mut self) {
        self.snapshot = VoiceSnapshot::default();
        self.clear_recognition();
        self.clear_wait();
    }

    fn clear_recognition(&mut self) {
        self.snapshot.recognition = SpeechRecognitionState::Idle;
        self.queued_utterances = 0;
        self.prefix = zeroize::Zeroizing::default();
        self.pinned_revision = None;
    }

    fn clear_wait(&mut self) {
        self.snapshot.conversation = VoiceConversationState::Idle;
        self.live_replies.clear();
        self.confirmed_answers.clear();
    }

    pub(super) fn retain_loaded_replies(&mut self, loaded: impl Fn(&ChannelEventId) -> bool) {
        self.live_replies.retain(loaded);
    }

    fn waiting_for(&self) -> Option<LocalMessageId> {
        match self.snapshot.conversation {
            VoiceConversationState::AwaitingReply { local_message_id } => Some(local_message_id),
            VoiceConversationState::Idle => None,
        }
    }
}

impl SpeechAvailability {
    fn require_available(self, network: NetworkState) -> Result<()> {
        match self {
            Self::Unavailable => Err(RoamieError::SpeechUnavailable),
            Self::OnlineOnly if network != NetworkState::Online => {
                Err(RoamieError::NetworkUnavailable)
            }
            _ => Ok(()),
        }
    }
}

impl SessionEnvironment {
    fn require_capture(self, mode: VoiceInteractionMode, format: VoiceInputFormat) -> Result<()> {
        self.require_writable_channel()?;
        if self.application != ApplicationState::Foreground {
            return Err(RoamieError::SpeechUnavailable);
        }
        if !self.device.voice.microphone_permitted {
            return Err(RoamieError::MicrophonePermissionDenied);
        }
        if mode == VoiceInteractionMode::HandsFree {
            self.require_delivery_connection()?;
            self.device.voice.playback.require_available(self.network)?;
        }
        self.require_input_format(format)
    }

    fn require_input_format(self, format: VoiceInputFormat) -> Result<()> {
        match format {
            VoiceInputFormat::Dictation => self
                .device
                .voice
                .recognition
                .require_available(self.network),
            VoiceInputFormat::AudioMessage if !self.planes.control => {
                Err(RoamieError::SpeechUnavailable)
            }
            VoiceInputFormat::AudioMessage => Ok(()),
        }
    }

    fn require_playback(self) -> Result<()> {
        self.require_authenticated()?;
        if self.application != ApplicationState::Foreground {
            return Err(RoamieError::SpeechUnavailable);
        }
        self.device.voice.playback.require_available(self.network)
    }
}

impl ChatSession {
    pub const fn voice_snapshot(&self) -> VoiceSnapshot {
        self.voice.snapshot
    }

    fn next_voice_operation(&mut self) -> Result<VoiceOperationId> {
        self.voice.last_operation = self
            .voice
            .last_operation
            .checked_add(1)
            .ok_or(RoamieError::CounterExhausted)?;
        VoiceOperationId::new(self.voice.last_operation)
    }

    /// A timer for an unanswered request may expire after a subsequent voice turn has started.
    pub fn expire_reply_wait(
        &mut self,
        local_message_id: LocalMessageId,
        session_id: &SessionId,
    ) -> Result<VoiceEffect> {
        self.require_active(session_id)?;
        let effect = self
            .stop_waiting_for(local_message_id)
            .ok_or(RoamieError::StaleOperation)?;
        self.advance_revision(Projection::Voice);
        Ok(effect)
    }

    pub(crate) fn queued_utterances(&self) -> usize {
        self.voice.queued_utterances
    }

    pub(crate) fn pinned_revision(&self) -> Option<u64> {
        self.voice.pinned_revision
    }

    pub(crate) fn set_pinned_revision(
        &mut self,
        operation_id: VoiceOperationId,
        revision: u64,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        if self.voice.snapshot.mode != Some(VoiceInteractionMode::HandsFree)
            || self.voice.snapshot.recognition
                != (SpeechRecognitionState::Finalizing { operation_id })
        {
            return Err(RoamieError::StaleOperation);
        }
        self.voice.pinned_revision = Some(revision);
        Ok(())
    }

    pub(crate) fn can_clear_failed_operation(
        &self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        let voice = self.voice.snapshot;
        if voice.mode != Some(VoiceInteractionMode::HandsFree) {
            return Err(RoamieError::StaleOperation);
        }
        let matches_recognition =
            voice.recognition == (SpeechRecognitionState::Finalizing { operation_id });
        let matches_playback = matches!(
            voice.playback,
            SpeechPlaybackState::Playing {
                operation_id: current,
                ..
            } if current == operation_id
        );
        if matches_recognition || matches_playback {
            Ok(())
        } else {
            Err(RoamieError::StaleOperation)
        }
    }

    /// Clear only a failed recognition or playback operation on an open hands-free call.
    /// A live recorder stays open and never needs reopening.
    pub fn clear_failed_operation(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<()> {
        self.can_clear_failed_operation(operation_id, session_id)?;
        let voice = self.voice.snapshot;
        if voice.recognition == (SpeechRecognitionState::Finalizing { operation_id }) {
            self.voice.clear_recognition();
        } else {
            self.voice.snapshot.playback = SpeechPlaybackState::Idle;
        }
        self.advance_revision(Projection::Voice);
        Ok(())
    }

    /// Consume one already-discarded continuation slot without rejecting newer utterances.
    /// Returns true while another acknowledged utterance remains queued for this worker.
    pub(crate) fn advance_discarded_utterance(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<bool> {
        self.require_active(session_id)?;
        let voice = self.voice.snapshot;
        if voice.mode != Some(VoiceInteractionMode::HandsFree)
            || voice.recognition != (SpeechRecognitionState::Finalizing { operation_id })
        {
            return Err(RoamieError::StaleOperation);
        }
        if self.voice.queued_utterances > 0 {
            self.voice.queued_utterances -= 1;
            return Ok(true);
        }
        self.voice.snapshot.recognition = SpeechRecognitionState::Idle;
        self.advance_revision(Projection::Voice);
        Ok(false)
    }

    /// Ignore delayed platform errors from capture, transcription or playback that already stopped.
    pub fn on_voice_operation_failed(
        &mut self,
        operation_id: VoiceOperationId,
        session_id: &SessionId,
    ) -> Result<()> {
        self.require_active(session_id)?;
        let voice = self.voice.snapshot;
        let owns_input = matches!(voice.capture,
            VoiceCaptureState::Listening { operation_id: current, .. }
            | VoiceCaptureState::StagingAudio { operation_id: current } if current == operation_id);
        let owns_output = matches!(voice.playback, SpeechPlaybackState::Playing {
            operation_id: current, .. } if current == operation_id);
        if !owns_input
            && !owns_output
            && voice.recognition != (SpeechRecognitionState::Finalizing { operation_id })
        {
            return Err(RoamieError::StaleOperation);
        }
        self.voice.reset();
        self.advance_revision(Projection::Voice);
        Ok(())
    }

    /// Explicit user interruption ends the loop without retracting an already queued message.
    pub fn interrupt_voice(&mut self, session_id: &SessionId) -> Result<Option<VoiceEffect>> {
        self.require_current(session_id)?;
        let effect = self.reset_voice_state();
        if effect.is_some() {
            self.advance_revision(Projection::Voice);
        }
        Ok(effect)
    }

    pub(super) fn reset_voice_state(&mut self) -> Option<VoiceEffect> {
        if self.voice.snapshot == VoiceSnapshot::default() {
            return None;
        }
        self.voice.reset();
        Some(VoiceEffect::StopAudio)
    }

    pub(super) fn stop_waiting_for(&mut self, id: LocalMessageId) -> Option<VoiceEffect> {
        if self.voice.waiting_for() != Some(id) {
            return None;
        }
        self.mark_updated(Projection::Voice);
        self.reset_voice_state()
    }

    pub(super) fn reconcile_voice_environment(&mut self) -> Option<VoiceEffect> {
        let voice = self.voice_snapshot();
        let environment = self.environment;
        if voice.playback != SpeechPlaybackState::Idle {
            if environment.application != ApplicationState::Foreground
                && environment.device.voice.allow_background_playback
                && environment.require_authenticated().is_ok()
                && environment
                    .device
                    .voice
                    .playback
                    .require_available(environment.network)
                    .is_ok()
            {
                // Detach from hands-free capture permanently and tell the host to
                // release the open microphone while playback continues.
                let stopped_capture = match voice.capture {
                    VoiceCaptureState::Listening { operation_id, .. }
                    | VoiceCaptureState::StagingAudio { operation_id } => Some(operation_id),
                    VoiceCaptureState::Idle => None,
                };
                self.voice.snapshot.capture = VoiceCaptureState::Idle;
                self.voice.snapshot.mode = None;
                self.voice.snapshot.input_format = None;
                self.voice.clear_recognition();
                return stopped_capture
                    .map(|operation_id| VoiceEffect::StopCapture { operation_id });
            }
            if voice.mode.is_none() {
                return if environment.require_playback().is_ok() {
                    None
                } else {
                    self.reset_voice_state()
                };
            }
        }
        if let (Some(mode), Some(format)) = (voice.mode, voice.input_format) {
            let finalizing = voice.recognition != SpeechRecognitionState::Idle
                || matches!(voice.capture, VoiceCaptureState::StagingAudio { .. });
            if mode == VoiceInteractionMode::PushToTalk
                && finalizing
                && environment.application == ApplicationState::Inactive
                && environment.require_writable_channel().is_ok()
                && environment.device.voice.microphone_permitted
                && environment.require_input_format(format).is_ok()
            {
                return None;
            }
            if environment.require_capture(mode, format).is_err() {
                return self.reset_voice_state();
            }
        }
        None
    }
}
