// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The microphone owns successive local recordings. Time comes from signed 16 kHz mono
//! PCM frames. Unconfirmed speech stays inside a rolling, bounded pre-roll.
//! See `docs/decisions/0101-hands-free-call-lifetime.md`.

mod detector;
mod stream;
mod utterance;

pub(crate) use stream::NextUtterance;
pub use stream::{ClosedReason, MicrophoneInput};
use utterance::Utterance;

use crate::{Result, RoamieError};
use detector::SpeechDetector;
use om_ext_speech::wave::{self, CAPTURE_RATE, HEADER_BYTES, MAX_CAPTURE_BYTES};
use zeroize::Zeroizing;

const FRAME_MS: u32 = 20;
const FRAME_SAMPLES: u32 = CAPTURE_RATE * FRAME_MS / 1000;
pub const FRAME_BYTES: usize = FRAME_SAMPLES as usize * 2;
// A quiet first syllable can precede a confident detection by half a second.
const PRE_ROLL_FRAMES: usize = 36;
// Reserve 5 seconds initially per hands-free utterance (~160 KiB) instead of
// eagerly reserving the full 3-minute 5.76 MiB cap on the audio thread.
const INITIAL_HANDS_FREE_BYTES: usize = HEADER_BYTES + 250 * FRAME_BYTES;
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

    /// Process one 20 ms frame. In `Hold` mode, `LimitReached` is terminal while
    /// awaiting explicit send. In `HandsFree` mode, `Start` and `End` delimit
    /// successive utterances on one live recorder until a safety stop or discard.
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
                if self.started {
                    let ended = detector.observe_turn(pcm);
                    self.save(pcm);
                    if ended {
                        SpeechSignal::End
                    } else {
                        SpeechSignal::None
                    }
                } else {
                    let echo_risk = self.speaker == Speaker::Playing && !echo_controlled;
                    let confirmed = detector.detect_onset(pcm, echo_risk);
                    self.record_onset(pcm, confirmed)
                }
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

    fn record_onset(&mut self, pcm: &[u8], confirmed: bool) -> SpeechSignal {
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
        let lead_len = self.lead.len();
        if self.recording.is_empty() {
            self.recording
                .reserve(INITIAL_HANDS_FREE_BYTES.max(HEADER_BYTES + lead_len));
            self.recording.resize(HEADER_BYTES, 0);
        }
        let (tail, head) = self.lead.split_at(self.next_frame);
        self.recording.extend_from_slice(head);
        self.recording.extend_from_slice(tail);
        self.elapsed_ms += u32::try_from(lead_len / FRAME_BYTES).unwrap_or(0) * FRAME_MS;
        self.lead.fill(0);
        self.lead.clear();
        self.next_frame = 0;
        SpeechSignal::Start
    }

    fn save(&mut self, pcm: &[u8]) {
        if self.recording.is_empty() {
            let capacity = if self.mode == CaptureMode::Hold {
                MAX_CAPTURE_BYTES
            } else {
                INITIAL_HANDS_FREE_BYTES
            };
            self.recording.reserve(capacity);
            self.recording.resize(HEADER_BYTES, 0);
        }
        self.recording.extend_from_slice(pcm);
        self.elapsed_ms += FRAME_MS;
    }

    /// Take the finished utterance and reset the buffer and detector in place
    /// so the audio thread never reallocates or drops the Earshot model.
    fn take_utterance_and_reset(&mut self) -> Utterance {
        let recording = std::mem::take(&mut self.recording);
        self.speaker = Speaker::Idle;
        self.lead.fill(0);
        self.lead.clear();
        self.next_frame = 0;
        self.started = false;
        self.audible = false;
        self.elapsed_ms = 0;
        if let Some(detector) = &mut self.detector {
            detector.reset_for_next_utterance();
        }
        Utterance(recording)
    }
}
