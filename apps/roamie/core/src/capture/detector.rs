// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reblock the recorder's 20 ms reads into Earshot's 16 ms windows. Keep a
//! short confidence history, never an unbounded stream of microphone samples.
//! See `docs/decisions/0083-local-speech-detection.md`.

use earshot::{Detector, FRAME_SIZE};
use zeroize::Zeroizing;

const _: () = assert!(earshot::SAMPLE_RATE == super::CAPTURE_RATE as usize);
const _: () = assert!(FRAME_SIZE == 256);
const PAUSE_WINDOWS: u16 = 6;
const SPEECH_WINDOWS: u16 = 12;
const SUSTAINED_PAUSE_WINDOWS: u16 = 20;
const ECHO_DECAY_WINDOWS: u16 = 12;
const END_WINDOWS: u16 = 28;

pub(super) struct SpeechDetector {
    model: Box<Detector>,
    samples: Zeroizing<[i16; FRAME_SIZE]>,
    filled: usize,
    confidence: [f32; SPEECH_WINDOWS as usize],
    tentative_windows: u16,
    quiet_windows: u16,
}

impl SpeechDetector {
    pub(super) fn new() -> Self {
        Self {
            model: Detector::default_boxed(),
            samples: Zeroizing::new([0; FRAME_SIZE]),
            filled: 0,
            confidence: [0.0; SPEECH_WINDOWS as usize],
            tentative_windows: 0,
            quiet_windows: 0,
        }
    }

    pub(super) fn listen(&mut self, pcm: &[u8]) {
        for bytes in pcm.as_chunks::<2>().0 {
            self.samples[self.filled] = i16::from_le_bytes(*bytes);
            self.filled += 1;
            if self.filled == FRAME_SIZE {
                self.filled = 0;
                let score = self.model.predict(&self.samples[..]).as_f32();
                self.confidence.rotate_right(1);
                self.confidence[0] = score;
                self.tentative_windows = if self.mean_confidence(PAUSE_WINDOWS) >= 0.85 {
                    self.tentative_windows.saturating_add(1)
                } else {
                    0
                };
                self.quiet_windows = if score < 0.45 {
                    self.quiet_windows.saturating_add(1)
                } else {
                    0
                };
            }
        }
    }

    fn mean_confidence(&self, windows: u16) -> f32 {
        self.confidence[..usize::from(windows)].iter().sum::<f32>() / f32::from(windows)
    }

    pub(super) fn tentative(&self) -> bool {
        self.tentative_windows > 0
    }

    pub(super) fn confirmed(&self, echo_risk: bool) -> bool {
        // Without device echo control, let a paused loudspeaker decay before
        // handing the turn to the microphone. No volume threshold for quiet voices.
        if echo_risk && self.tentative_windows <= ECHO_DECAY_WINDOWS {
            return false;
        }
        // A quieter but continuous voice must not leave playback paused
        // indefinitely. A dip below the pause threshold releases it immediately.
        self.tentative_windows >= SUSTAINED_PAUSE_WINDOWS
            || (self.tentative() && self.mean_confidence(SPEECH_WINDOWS) >= 0.92)
    }

    pub(super) fn ended(&self) -> bool {
        self.quiet_windows >= END_WINDOWS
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
