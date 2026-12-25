// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `DashScope` sends one JSON object per SSE data line. An HTTP chunk can cut
//! anywhere, including inside the base64. Never use the final download URL.
//! Source: <https://help.aliyun.com/zh/model-studio/qwen-tts-api>

use crate::wave::{InvalidWave, MAX_PLAYBACK_BYTES};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;

pub(crate) const MAX_EVENT_BYTES: usize = MAX_PLAYBACK_BYTES.div_ceil(3) * 4 + 4096;
pub(crate) const MAX_STREAM_BYTES: usize = MAX_EVENT_BYTES + 128 * 1024;

#[derive(Default)]
pub(crate) struct AudioEvents {
    pending: Vec<u8>,
    decoded_total: usize,
    stopped: bool,
}

#[derive(Deserialize)]
struct Event {
    code: Option<String>,
    output: Output,
}

#[derive(Deserialize)]
struct Output {
    audio: Option<Audio>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Audio {
    data: Option<String>,
}

impl AudioEvents {
    pub(crate) fn push(&mut self, bytes: &[u8], decoded: &mut Vec<u8>) -> Result<(), InvalidWave> {
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            if line.len() > MAX_EVENT_BYTES - self.pending.len() {
                return Err(InvalidWave);
            }
            self.pending.extend_from_slice(line);
            if self.pending.ends_with(b"\n") {
                self.finish_line(decoded)?;
            }
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, decoded: &mut Vec<u8>) -> Result<(), InvalidWave> {
        self.finish_line(decoded)?;
        if !self.stopped {
            return Err(InvalidWave);
        }
        Ok(())
    }

    fn finish_line(&mut self, decoded: &mut Vec<u8>) -> Result<(), InvalidWave> {
        if let Some(data) = self.pending.strip_prefix(b"data:") {
            if self.stopped {
                return Err(InvalidWave);
            }
            let Event { code, output } = serde_json::from_slice(data).map_err(|_| InvalidWave)?;
            if code.is_some_and(|code| !code.is_empty()) {
                return Err(InvalidWave);
            }
            self.stopped = match output.finish_reason.as_deref() {
                Some("stop") => true,
                None | Some("null" | "") => false,
                _ => return Err(InvalidWave),
            };
            if !self.stopped && output.audio.is_none() {
                return Err(InvalidWave);
            }
            if let Some(encoded) = output.audio.and_then(|audio| audio.data) {
                let used = self.decoded_total.max(decoded.len());
                let space = MAX_PLAYBACK_BYTES.checked_sub(used).ok_or(InvalidWave)?;
                if encoded.len() > space.div_ceil(3) * 4 {
                    return Err(InvalidWave);
                }
                let before = decoded.len();
                STANDARD
                    .decode_vec(&encoded, decoded)
                    .map_err(|_| InvalidWave)?;
                let added = decoded.len() - before;
                self.decoded_total = self
                    .decoded_total
                    .checked_add(added)
                    .filter(|&total| total <= MAX_PLAYBACK_BYTES)
                    .ok_or(InvalidWave)?;
                if decoded.len() > MAX_PLAYBACK_BYTES {
                    return Err(InvalidWave);
                }
            }
        }
        self.pending.clear();
        Ok(())
    }
}
