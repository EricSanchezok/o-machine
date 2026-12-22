// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One synchronous capture buffer per native recorder. Samples never enter a UI event.

use crate::BridgeError;
use o_machine_roamie_core::{RoamieError, capture::CaptureBuffer};
use std::sync::{Mutex, MutexGuard};
use zeroize::Zeroizing;

pub type CaptureMode = o_machine_roamie_core::capture::CaptureMode;
pub type SpeechSignal = o_machine_roamie_core::capture::SpeechSignal;

#[uniffi::remote(Enum)]
pub enum CaptureMode {
    Hold,
    HandsFree,
    BargeIn,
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
    buffer: Mutex<Option<CaptureBuffer>>,
}

impl SpeechCapture {
    fn lock(&self) -> MutexGuard<'_, Option<CaptureBuffer>> {
        self.buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[uniffi::export]
impl SpeechCapture {
    #[uniffi::constructor]
    pub fn new(mode: CaptureMode) -> Self {
        Self {
            buffer: Mutex::new(Some(CaptureBuffer::new(mode))),
        }
    }

    /// One 20 ms frame of mono 16 kHz PCM16LE from the native audio worker.
    pub fn accept_frame(
        &self,
        pcm: Vec<u8>,
        echo_controlled: bool,
    ) -> Result<CaptureObservation, BridgeError> {
        let frame = Zeroizing::new(pcm);
        Ok(self
            .lock()
            .as_mut()
            .ok_or(RoamieError::StaleOperation)?
            .accept_frame(&frame, echo_controlled)?)
    }

    /// Keep the recorder across an automatic return to listening.
    pub fn playback_finished(&self) {
        if let Some(buffer) = self.lock().as_mut() {
            buffer.playback_finished();
        }
    }

    pub fn finish_wave(&self) -> Result<Vec<u8>, BridgeError> {
        let buffer = self.lock().take().ok_or(RoamieError::StaleOperation)?;
        Ok(buffer.finish_wave()?)
    }

    pub fn discard(&self) {
        self.lock().take();
    }
}
