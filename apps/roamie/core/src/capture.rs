// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The microphone owns successive local recordings. Time comes from signed 16 kHz mono
//! PCM frames. Unconfirmed speech stays inside a rolling, bounded pre-roll.
//! See `docs/decisions/0100-hands-free-call-lifetime.md`.

mod detector;
mod recording;
mod stream;

use recording::Utterance;
pub use stream::MicrophoneInput;

use crate::{Result, RoamieError};
use detector::SpeechDetector;
use om_ext_speech::wave::{self, CAPTURE_RATE, HEADER_BYTES, MAX_CAPTURE_BYTES};
use zeroize::Zeroizing;

const FRAME_MS: u32 = 20;
const FRAME_SAMPLES: u32 = CAPTURE_RATE * FRAME_MS / 1000;
pub const FRAME_BYTES: usize = FRAME_SAMPLES as usize * 2;
// A quiet first syllable can precede a confident detection by half a second.
const PRE_ROLL_FRAMES: usize = 36;
const _: () = assert!((MAX_CAPTURE_BYTES - HEADER_BYTES).is_multiple_of(FRAME_BYTES));
pub const CAPTURE_LIMIT_MS: u32 = wave::MAX_CAPTURE_MS;
/// A safety stop, never a request to submit an unfinished sentence.
pub const HANDS_FREE_LIMIT_MS: u32 = 180_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureMode {
    Hold,
    HandsFree,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpeechSignal {
    None,
    Start,
    End,
    LimitReached,
}

#[derive(Clone, Copy, Debug)]
pub struct CaptureObservation {
    pub signal: SpeechSignal,
    pub level: f64,
    pub elapsed_ms: u32,
    pub limit_ms: u32,
    pub pause_playback: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Speaker {
    Idle,
    Preparing,
    Playing,
}

struct CaptureBuffer {
    mode: CaptureMode,
    speaker: Speaker,
    detector: Option<SpeechDetector>,
    lead: Zeroizing<Vec<u8>>,
    next_frame: usize,
    recording: Zeroizing<Vec<u8>>,
    started: bool,
    audible: bool,
    elapsed_ms: u32,
}

impl CaptureBuffer {
    fn new(mode: CaptureMode) -> Self {
        Self {
            mode,
            speaker: Speaker::Idle,
            detector: (mode != CaptureMode::Hold).then(SpeechDetector::new),
            lead: Zeroizing::new(if mode == CaptureMode::Hold {
                Vec::new()
            } else {
                Vec::with_capacity(PRE_ROLL_FRAMES * FRAME_BYTES)
            }),
            next_frame: 0,
            recording: Zeroizing::default(),
            started: false,
            audible: false,
            elapsed_ms: 0,
        }
    }

    /// Emit a single terminal signal on the last accepted frame. A recorder
    /// can stop the microphone immediately and still wait for explicit send.
    fn accept_frame(&mut self, pcm: &[u8], echo_controlled: bool) -> Result<CaptureObservation> {
        let limit_ms = if self.mode == CaptureMode::Hold {
            CAPTURE_LIMIT_MS
        } else {
            HANDS_FREE_LIMIT_MS
        };
        if pcm.len() != FRAME_BYTES || self.elapsed_ms >= limit_ms {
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
        let rms = (energy / f64::from(FRAME_SAMPLES)).sqrt();
        let mut signal = match &mut self.detector {
            None => self.record_explicit(pcm),
            Some(detector) => {
                let echo_risk =
                    !self.started && self.speaker == Speaker::Playing && !echo_controlled;
                let confirmed = detector.listen(pcm, echo_risk);
                if confirmed && !self.started {
                    detector.start_turn();
                }
                let ended = detector.ended();
                self.record_automatic(pcm, confirmed, ended)
            }
        };
        if self.elapsed_ms == limit_ms && signal != SpeechSignal::End {
            signal = SpeechSignal::LimitReached;
        }
        Ok(CaptureObservation {
            signal,
            level: (rms / 7200.0).clamp(0.0, 1.0),
            elapsed_ms: self.elapsed_ms,
            limit_ms,
            pause_playback: self.speaker != Speaker::Idle
                && !self.started
                && self
                    .detector
                    .as_ref()
                    .is_some_and(SpeechDetector::tentative),
        })
    }

    // A deliberate audio message may include music or environmental sound.
    // Never trim it, submit it on silence, or require it to sound like speech.
    fn record_explicit(&mut self, pcm: &[u8]) -> SpeechSignal {
        self.save(pcm);
        self.audible |= wave::has_audible_samples(pcm);
        if !self.started && self.audible && self.elapsed_ms >= wave::MIN_CAPTURE_MS {
            self.started = true;
            return SpeechSignal::Start;
        }
        SpeechSignal::None
    }

    fn record_automatic(&mut self, pcm: &[u8], confirmed: bool, ended: bool) -> SpeechSignal {
        if self.started {
            self.save(pcm);
            return if ended {
                SpeechSignal::End
            } else {
                SpeechSignal::None
            };
        }

        // No elapsed-time counter or new allocation while waiting in silence.
        let capacity = PRE_ROLL_FRAMES * FRAME_BYTES;
        if self.lead.len() < capacity {
            self.lead.extend_from_slice(pcm);
        } else {
            self.lead[self.next_frame..self.next_frame + FRAME_BYTES].copy_from_slice(pcm);
        }
        self.next_frame = (self.next_frame + FRAME_BYTES) % capacity;
        if !confirmed {
            return SpeechSignal::None;
        }
        self.started = true;
        let lead = std::mem::take(&mut self.lead);
        let (tail, head) = lead.split_at(self.next_frame);
        for frame in head
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .chain(tail.as_chunks::<FRAME_BYTES>().0.iter())
        {
            self.save(frame);
        }
        SpeechSignal::Start
    }

    fn save(&mut self, pcm: &[u8]) {
        if self.recording.is_empty() {
            let capacity = if self.mode == CaptureMode::Hold {
                MAX_CAPTURE_BYTES
            } else {
                HEADER_BYTES + HANDS_FREE_LIMIT_MS as usize / FRAME_MS as usize * FRAME_BYTES
            };
            self.recording.reserve_exact(capacity);
            self.recording.resize(HEADER_BYTES, 0);
        }
        self.recording.extend_from_slice(pcm);
        self.elapsed_ms += FRAME_MS;
    }
}
