// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared session-bound microphone stream feeding completed utterances off the audio thread.
//! Samples never enter a UI event.

use crate::BridgeError;
use o_machine_roamie_core::capture::MicrophoneInput;
use std::sync::Arc;
use zeroize::Zeroizing;

pub type CaptureMode = o_machine_roamie_core::capture::CaptureMode;
pub type SpeechSignal = o_machine_roamie_core::capture::SpeechSignal;

#[uniffi::remote(Enum)]
pub enum CaptureMode {
    Hold,
    HandsFree,
}

#[uniffi::remote(Enum)]
pub enum SpeechSignal {
    None,
    Start,
    End,
    LimitReached,
}

pub type CaptureObservation = o_machine_roamie_core::capture::CaptureObservation;

#[uniffi::remote(Record)]
pub struct CaptureObservation {
    pub signal: SpeechSignal,
    pub level: f64,
    pub elapsed_ms: u32,
    pub limit_ms: u32,
    pub pause_playback: bool,
}

#[derive(uniffi::Object)]
pub struct SpeechCapture {
    pub(crate) input: Arc<MicrophoneInput>,
}

impl SpeechCapture {
    pub(crate) fn from_input(input: Arc<MicrophoneInput>) -> Self {
        Self { input }
    }
}

#[uniffi::export]
impl SpeechCapture {
    #[uniffi::constructor]
    pub fn new(mode: CaptureMode) -> Self {
        Self {
            input: Arc::new(MicrophoneInput::new(mode)),
        }
    }

    /// One 20 ms frame of mono 16 kHz PCM16LE from the native audio worker.
    pub fn accept_frame(
        &self,
        pcm: Vec<u8>,
        echo_controlled: bool,
    ) -> Result<CaptureObservation, BridgeError> {
        Ok(self
            .input
            .accept_frame(&Zeroizing::new(pcm), echo_controlled)?)
    }

    pub fn prepare_playback(&self) -> bool {
        self.input.prepare_playback()
    }

    pub fn playback_started(&self) {
        self.input.playback_started();
    }

    pub fn playback_finished(&self) {
        self.input.playback_finished();
    }

    pub fn finish_wave(&self) -> Result<Vec<u8>, BridgeError> {
        Ok(self.input.finish_wave()?)
    }

    pub fn discard(&self) {
        self.input.discard();
    }
}
