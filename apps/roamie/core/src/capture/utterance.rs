// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One local endpoint can cover multiple bounded Speech requests.

use super::{FRAME_BYTES, HEADER_BYTES, MAX_CAPTURE_BYTES, wave};
use crate::{Result, RoamieError};
use zeroize::Zeroizing;

const PART_FRAMES: usize = (MAX_CAPTURE_BYTES - HEADER_BYTES) / FRAME_BYTES;
const SEARCH_FRAMES: usize = 250; // Five seconds on either side of a balanced cut.

pub(super) struct Utterance(pub(super) Zeroizing<Vec<u8>>);

impl Utterance {
    pub(super) fn len(&self) -> usize {
        self.0.len() - HEADER_BYTES
    }

    /// Partition after the endpoint, off the audio thread. Balance the pieces so
    /// a turn lasting just over 30 s cannot end in a silence-only tail request.
    pub(super) fn into_waves(mut self) -> Result<Vec<Zeroizing<Vec<u8>>>> {
        if self.0.len() <= MAX_CAPTURE_BYTES {
            wave::finalize_capture(&mut self.0).map_err(|_| RoamieError::InvalidAttachment)?;
            return Ok(vec![self.0]);
        }
        let mut remaining = &self.0[HEADER_BYTES..];
        let mut waves = Vec::new();
        while !remaining.is_empty() {
            let frames = remaining.len() / FRAME_BYTES;
            let parts = frames.div_ceil(PART_FRAMES);
            let take = if parts == 1 {
                frames
            } else {
                quiet_boundary(remaining, frames, parts)
            };
            let (part, rest) = remaining.split_at(take * FRAME_BYTES);
            let mut wave = Zeroizing::new(vec![0; HEADER_BYTES + part.len()]);
            wave[HEADER_BYTES..].copy_from_slice(part);
            wave::finalize_capture(&mut wave).map_err(|_| RoamieError::InvalidAttachment)?;
            waves.push(wave);
            remaining = rest;
        }
        Ok(waves)
    }
}

fn quiet_boundary(pcm: &[u8], frames: usize, parts: usize) -> usize {
    let middle = frames.div_ceil(parts);
    let first = (middle - SEARCH_FRAMES).max(frames - (parts - 1) * PART_FRAMES);
    let last = (middle + SEARCH_FRAMES).min(PART_FRAMES);
    // Measure both sides of the join. Within an equally quiet interval prefer
    // the more even split. Never overlap, pad or drop any input samples.
    (first..=last)
        .min_by_key(|&frame| {
            let at = frame * FRAME_BYTES;
            let energy: u64 = pcm[at - FRAME_BYTES..at + FRAME_BYTES]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| {
                    let sample = u64::from(i16::from_le_bytes(*bytes).unsigned_abs());
                    sample * sample
                })
                .sum();
            (energy, frame.abs_diff(middle))
        })
        .unwrap_or(middle)
}
