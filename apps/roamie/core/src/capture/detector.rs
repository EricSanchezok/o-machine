// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reblock the recorder's 20 ms reads into Earshot's 16 ms windows. Keep a
//! short confidence history, never an unbounded stream of microphone samples.
//! See `docs/decisions/0101-hands-free-call-lifetime.md`.

use earshot::{Detector, FRAME_SIZE};
use zeroize::Zeroizing;

const _: () = assert!(earshot::SAMPLE_RATE == super::CAPTURE_RATE as usize);
const _: () = assert!(FRAME_SIZE == 256);
const PAUSE_WINDOWS: u16 = 6;
const SPEECH_WINDOWS: u16 = 12;
const POSSIBLE_VOICE: f32 = 0.45;
const CONTINUING_VOICE: f32 = 0.60;
const FRESH_VOICE: f32 = 0.70;
const STRONG_ADJACENT_CORRELATION: f32 = 0.70;

// Playback can pause only after a complete 20 ms read, even when that read
// contains two detector windows. Count the triggering read, then 200 ms of
// queued output and room decay. Inspect five fresh windows in the next 80 ms.
const SUSTAINED_PAUSE_FRAMES: u16 = 16;
const ECHO_DECAY_FRAMES: u16 = 1 + 10;
const ECHO_CHECK_FRAMES: u16 = 4;
const ECHO_GRACE_FRAMES: u16 = 2; // 40 ms between syllables
const _: () = assert!(super::FRAME_SAMPLES as usize * ECHO_CHECK_FRAMES as usize == 5 * FRAME_SIZE);

// A real continuation extends the next pause. An isolated, uncertain window
// (e.g. a click after a word) gets a shorter grace period, not a fresh turn.
const MIN_END_WINDOWS: u16 = 75; // 1,200 ms
const MAX_END_WINDOWS: u16 = 94; // about 1.5 s after a long hesitation
const CONTINUATION_MARGIN: u16 = 20;
const UNCERTAIN_END_WINDOWS: u16 = 44;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetectorPhase {
    Idle,
    Tentative {
        frames: u16,
    },
    EchoDecay {
        frames: u16,
    },
    EchoCheck {
        frames: u16,
        fresh_voice_windows: u16,
    },
    InTurn,
}

pub(super) struct SpeechDetector {
    model: Box<Detector>,
    samples: Zeroizing<[i16; FRAME_SIZE]>,
    filled: usize,
    confidence: [f32; SPEECH_WINDOWS as usize],
    since_correlated: u16,
    phase: DetectorPhase,
    quiet_windows: u16,
    since_possible_voice: u16,
    end_windows: u16,
}

impl SpeechDetector {
    pub(super) fn new() -> Self {
        Self {
            model: Detector::default_boxed(),
            samples: Zeroizing::new([0; FRAME_SIZE]),
            filled: 0,
            confidence: [0.0; SPEECH_WINDOWS as usize],
            since_correlated: u16::MAX,
            phase: DetectorPhase::Idle,
            quiet_windows: 0,
            since_possible_voice: 0,
            end_windows: MIN_END_WINDOWS,
        }
    }

    /// Reset all detection state in place for the next hands-free utterance
    /// without reallocating or dropping the Earshot model on the audio thread.
    pub(super) fn reset_for_next_utterance(&mut self) {
        self.model.reset();
        self.samples.fill(0);
        self.filled = 0;
        self.confidence.fill(0.0);
        self.since_correlated = u16::MAX;
        self.phase = DetectorPhase::Idle;
        self.quiet_windows = 0;
        self.since_possible_voice = 0;
        self.end_windows = MIN_END_WINDOWS;
    }

    /// Inspect one 20 ms frame before a turn has started. Return true once
    /// speech onset is confirmed and the detector has entered `InTurn`.
    pub(super) fn detect_onset(&mut self, pcm: &[u8], echo_risk: bool) -> bool {
        if !echo_risk
            && matches!(
                self.phase,
                DetectorPhase::EchoDecay { .. } | DetectorPhase::EchoCheck { .. }
            )
        {
            // Speaker echo risk ended mid-decay/check. Discard echo-guarded
            // tentative state so normal onset requires full initial evidence.
            self.phase = DetectorPhase::Idle;
        }
        if echo_risk
            && matches!(self.phase, DetectorPhase::EchoDecay { frames } if frames >= ECHO_DECAY_FRAMES)
        {
            // Forget the speaker, including any partial analysis window. The
            // actual recording retains every sample across this boundary.
            self.model.reset();
            self.filled = 0;
            self.confidence.fill(0.0);
            self.phase = DetectorPhase::EchoCheck {
                frames: 0,
                fresh_voice_windows: 0,
            };
        }

        let checking = matches!(self.phase, DetectorPhase::EchoCheck { .. });
        let mut gained_fresh_voice = 0_u16;
        for bytes in pcm.as_chunks::<2>().0 {
            self.samples[self.filled] = i16::from_le_bytes(*bytes);
            self.filled += 1;
            if self.filled == FRAME_SIZE {
                self.filled = 0;
                if self.observe_window(checking, false) && checking {
                    gained_fresh_voice = gained_fresh_voice.saturating_add(1);
                }
            }
        }

        match self.phase {
            DetectorPhase::EchoCheck {
                frames,
                fresh_voice_windows,
            } => self.advance_echo_check(frames, fresh_voice_windows, gained_fresh_voice),
            DetectorPhase::EchoDecay { frames } => {
                // Repeatedly resuming on a dip would feed more echo into the test.
                self.phase = DetectorPhase::EchoDecay {
                    frames: frames.saturating_add(1),
                };
                false
            }
            DetectorPhase::Tentative { .. } if echo_risk => {
                // Pre-playback evidence cannot count towards decay of the speaker signal.
                self.phase = DetectorPhase::EchoDecay { frames: 1 };
                false
            }
            DetectorPhase::Idle | DetectorPhase::Tentative { .. } => {
                self.advance_initial_onset(echo_risk)
            }
            DetectorPhase::InTurn => false,
        }
    }

    fn advance_echo_check(
        &mut self,
        frames: u16,
        fresh_voice_windows: u16,
        gained_fresh_voice: u16,
    ) -> bool {
        let next_frames = frames.saturating_add(1);
        let fresh = fresh_voice_windows.saturating_add(gained_fresh_voice);
        if next_frames < ECHO_CHECK_FRAMES {
            self.phase = DetectorPhase::EchoCheck {
                frames: next_frames,
                fresh_voice_windows: fresh,
            };
            return false;
        }
        if fresh >= 4 {
            self.enter_turn();
            return true;
        }
        // A consonant or a short gap can straddle the check. Give partial
        // evidence a bounded extension, then let the speaker resume.
        if fresh < 2 || next_frames >= ECHO_CHECK_FRAMES + ECHO_GRACE_FRAMES {
            self.phase = DetectorPhase::Idle;
        } else {
            self.phase = DetectorPhase::EchoCheck {
                frames: next_frames,
                fresh_voice_windows: fresh,
            };
        }
        false
    }

    fn advance_initial_onset(&mut self, echo_risk: bool) -> bool {
        let (tentative, frames) = match self.phase {
            DetectorPhase::Tentative { frames } => (true, frames),
            _ => (false, 0),
        };
        let threshold = if tentative { CONTINUING_VOICE } else { 0.92 };
        let pause = (tentative || self.since_correlated < SPEECH_WINDOWS)
            && (self.confidence[0] >= threshold || self.mean_confidence(PAUSE_WINDOWS) >= 0.85);
        if !pause {
            self.phase = DetectorPhase::Idle;
            return false;
        }
        let next_frames = frames.saturating_add(1);
        if echo_risk {
            self.phase = DetectorPhase::EchoDecay {
                frames: next_frames,
            };
            return false;
        }
        if next_frames >= SUSTAINED_PAUSE_FRAMES || self.mean_confidence(SPEECH_WINDOWS) >= 0.88 {
            self.enter_turn();
            true
        } else {
            self.phase = DetectorPhase::Tentative {
                frames: next_frames,
            };
            false
        }
    }

    /// Observe one 20 ms frame during an active turn and return true when
    /// sustained silence closes the utterance.
    pub(super) fn observe_turn(&mut self, pcm: &[u8]) -> bool {
        for bytes in pcm.as_chunks::<2>().0 {
            self.samples[self.filled] = i16::from_le_bytes(*bytes);
            self.filled += 1;
            if self.filled == FRAME_SIZE {
                self.filled = 0;
                self.observe_window(false, true);
            }
        }
        self.quiet_windows >= self.end_windows && self.since_possible_voice >= UNCERTAIN_END_WINDOWS
    }

    fn enter_turn(&mut self) {
        self.phase = DetectorPhase::InTurn;
        self.quiet_windows = 0;
        self.since_possible_voice = 0;
        self.end_windows = MIN_END_WINDOWS;
    }

    fn observe_window(&mut self, checking: bool, track_pause: bool) -> bool {
        let score = self.model.predict(&self.samples[..]).as_f32();
        self.confidence.rotate_right(1);
        self.confidence[0] = score;
        let correlated = score >= POSSIBLE_VOICE && self.has_correlated_slopes(checking, score);
        if correlated {
            self.since_correlated = 0;
        } else {
            self.since_correlated = self.since_correlated.saturating_add(1);
        }
        if track_pause {
            // Preserve consonants and the natural gaps within a word. Sustained
            // broadband noise alone must not keep an open utterance alive forever.
            self.observe_pause(if self.since_correlated < MIN_END_WINDOWS {
                score
            } else {
                0.0
            });
        }
        correlated
    }

    // Loud broadband noise can score as voice. Its adjacent sample differences
    // tend to oppose each other. After pausing for a word, also check short
    // lags (up to 0.5 ms) for a trailing fricative. Gain and DC offset do not
    // set the threshold. The extra comparisons run only during the echo check.
    fn has_correlated_slopes(&self, checking_echo: bool, voice_score: f32) -> bool {
        let mut slopes = Zeroizing::new([0.0; FRAME_SIZE - 1]);
        for (slope, &[a, b]) in slopes.iter_mut().zip(self.samples.array_windows::<2>()) {
            *slope = f32::from(b) - f32::from(a);
        }
        let correlation = |lag: usize| {
            slopes
                .iter()
                .zip(&slopes[lag..])
                .map(|(&x, &y)| x * y)
                .sum::<f32>()
        };
        let adjacent = correlation(1);
        if !checking_echo {
            return adjacent > 0.0;
        }
        let energy = correlation(0);
        // A short word can be fading by the time the speaker tail clears.
        // Accept weaker voice evidence only for strongly correlated slopes.
        // The full decay interval and the count of fresh windows still apply.
        if voice_score < FRESH_VOICE {
            return adjacent > energy * STRONG_ADJACENT_CORRELATION;
        }
        adjacent > 0.0 || (2..=8).any(|lag| correlation(lag) > energy * 0.35)
    }

    fn observe_pause(&mut self, score: f32) {
        self.since_possible_voice = if score >= POSSIBLE_VOICE {
            0
        } else {
            self.since_possible_voice.saturating_add(1)
        };
        // Inside a word, retain quiet consonants. After a gap, require evidence
        // across several windows to restart the full wait. No loudness cutoff.
        if self.since_possible_voice > 0
            || (self.quiet_windows >= SPEECH_WINDOWS
                && self.mean_confidence(PAUSE_WINDOWS) < CONTINUING_VOICE)
        {
            self.quiet_windows = self.quiet_windows.saturating_add(1);
        } else {
            let patience = self.quiet_windows.saturating_add(CONTINUATION_MARGIN);
            self.end_windows = self.end_windows.max(patience.min(MAX_END_WINDOWS));
            self.quiet_windows = 0;
        }
    }

    fn mean_confidence(&self, windows: u16) -> f32 {
        self.confidence[..usize::from(windows)].iter().sum::<f32>() / f32::from(windows)
    }

    pub(super) fn tentative(&self) -> bool {
        matches!(
            self.phase,
            DetectorPhase::Tentative { .. }
                | DetectorPhase::EchoDecay { .. }
                | DetectorPhase::EchoCheck { .. }
        )
    }
}

impl Drop for SpeechDetector {
    fn drop(&mut self) {
        // Overwrite the model's internal 3-frame audio/feature context before
        // releasing its heap allocation (under workspace `unsafe_code = "forbid"`).
        let silence = [0_i16; FRAME_SIZE];
        for _ in 0..3 {
            let _ = self.model.predict(&silence[..]);
        }
        self.model.reset();
        let _ = std::hint::black_box(&*self.model);
    }
}
