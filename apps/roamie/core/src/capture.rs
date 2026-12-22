// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local detection and buffering for one recording. Neither the microphone nor
//! the device clock enters the model. One frame always represents 20 ms.

use crate::{Result, RoamieError};
use zeroize::Zeroizing;

use om_ext_speech::wave::{self, CAPTURE_RATE, HEADER_BYTES, MAX_CAPTURE_BYTES};
const FRAMES_PER_SECOND: usize = 50;
pub const FRAME_BYTES: usize = CAPTURE_RATE as usize * 2 / FRAMES_PER_SECOND;
const WAIT_FRAMES: usize = 15 * FRAMES_PER_SECOND;
const PRE_ROLL_FRAMES: usize = 12;
const ATTACK_FRAMES: usize = 3;
const SILENCE_FRAMES: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureMode {
    Hold,
    HandsFree,
    BargeIn,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpeechSignal {
    None,
    Start,
    End,
    Timeout,
    TooLong,
}

pub struct CaptureBuffer {
    mode: CaptureMode,
    frames_heard: usize,
    noise_floor: f64,
    attack: usize,
    silence: usize,
    started: bool,
    terminal: Option<SpeechSignal>,
    lead: Zeroizing<Vec<u8>>,
    recording: Zeroizing<Vec<u8>>,
}

impl CaptureBuffer {
    pub fn new(mode: CaptureMode) -> Self {
        Self {
            mode,
            frames_heard: 0,
            noise_floor: 140.0,
            attack: 0,
            silence: 0,
            started: false,
            terminal: None,
            lead: Zeroizing::new(vec![0; PRE_ROLL_FRAMES * FRAME_BYTES]),
            recording: Zeroizing::default(),
        }
    }

    /// Signed little-endian 16-bit mono samples. Emit a terminal signal once.
    /// Subsequent frames are invalid so a late callback cannot restart capture.
    pub fn accept_frame(
        &mut self,
        pcm: &[u8],
        echo_controlled: bool,
    ) -> Result<(SpeechSignal, f64)> {
        if pcm.len() != FRAME_BYTES || self.terminal.is_some() {
            return Err(RoamieError::InvalidAttachment);
        }
        let energy: f64 = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let sample = f64::from(i16::from_le_bytes(*pair));
                sample * sample
            })
            .sum();
        let rms = (energy / (f64::from(CAPTURE_RATE) / 50.0)).sqrt();
        let level = (rms / 7200.0).clamp(0.0, 1.0);
        let signal = self.observe(pcm, rms, echo_controlled);
        if matches!(
            signal,
            SpeechSignal::Timeout | SpeechSignal::TooLong | SpeechSignal::End
        ) {
            self.terminal = Some(signal);
        }
        Ok((signal, level))
    }

    fn observe(&mut self, pcm: &[u8], rms: f64, echo_controlled: bool) -> SpeechSignal {
        if self.started || self.mode == CaptureMode::Hold {
            if self.recording.len() == MAX_CAPTURE_BYTES {
                return SpeechSignal::TooLong;
            }
            self.save(pcm);
        } else {
            let offset = self.frames_heard % PRE_ROLL_FRAMES * FRAME_BYTES;
            self.lead[offset..offset + FRAME_BYTES].copy_from_slice(pcm);
        }
        self.frames_heard += 1;
        if !self.started {
            return self.detect_start(rms, echo_controlled);
        }
        if self.mode != CaptureMode::Hold {
            if rms < (self.noise_floor * 1.8).max(260.0) {
                self.silence += 1;
            } else {
                self.silence = 0;
            }
            if self.silence >= SILENCE_FRAMES {
                return SpeechSignal::End;
            }
        }
        SpeechSignal::None
    }

    fn detect_start(&mut self, rms: f64, echo_controlled: bool) -> SpeechSignal {
        let minimum = match self.mode {
            CaptureMode::BargeIn if !echo_controlled => 1500.0,
            CaptureMode::BargeIn => 780.0,
            _ => 420.0,
        };
        if rms >= (self.noise_floor * 3.0).max(minimum) {
            self.attack += 1;
        } else {
            self.attack = 0;
            self.noise_floor = (self.noise_floor * 0.95 + rms * 0.05).clamp(60.0, 650.0);
        }
        if self.attack >= ATTACK_FRAMES {
            self.started = true;
            if self.mode != CaptureMode::Hold {
                let first = self.frames_heard.saturating_sub(PRE_ROLL_FRAMES);
                let lead = std::mem::take(&mut self.lead);
                for index in first..self.frames_heard {
                    let offset = index % PRE_ROLL_FRAMES * FRAME_BYTES;
                    self.save(&lead[offset..offset + FRAME_BYTES]);
                }
            }
            return SpeechSignal::Start;
        }
        if self.mode == CaptureMode::HandsFree && self.frames_heard >= WAIT_FRAMES {
            return SpeechSignal::Timeout;
        }
        SpeechSignal::None
    }

    fn save(&mut self, pcm: &[u8]) {
        if self.recording.is_empty() {
            // Avoid reallocating and retaining old copies of recorded speech.
            self.recording.reserve_exact(MAX_CAPTURE_BYTES);
            self.recording.resize(HEADER_BYTES, 0);
        }
        self.recording.extend_from_slice(pcm);
    }

    /// Consume once, including on an error. Never turn a timeout or overlong
    /// utterance into a successful but truncated recording.
    pub fn finish_wave(mut self) -> Result<Vec<u8>> {
        if matches!(
            self.terminal,
            Some(SpeechSignal::Timeout | SpeechSignal::TooLong)
        ) {
            return Err(RoamieError::InvalidAttachment);
        }
        wave::finalize_capture(&mut self.recording).map_err(|_| RoamieError::InvalidAttachment)?;
        Ok(std::mem::take(&mut *self.recording))
    }
}
