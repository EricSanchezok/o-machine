// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A serial reader for a single confirmed message. Taking the cursor before
//! I/O prevents retry after cancellation or an ambiguous provider response.

use sdk::{GatewayError, OMachineClient};

use super::{SpeechClient, playback};
use crate::{
    AudioBlock, MAX_BLOCKS_PER_PART, MAX_VOICE_BYTES, NextBlockRequest, ReadingPart, SYNTHESIZE,
    SYNTHESIZE_NEXT, SynthesisRequest, SynthesizedAudio, valid_id, valid_utterance, wave,
};

#[derive(Clone, Copy)]
pub enum ReadingMode {
    /// The four required 1.1 actions. Pin the revision returned by status.
    WholeParts { revision: u64 },
    /// Only when the optional action is advertised by this instance.
    Progressive,
}

struct Position {
    reading: ReadingPart,
    block: usize,
    received_pcm: usize,
    revision: Option<u64>,
    voice: Option<String>,
}

enum ReaderState {
    Active(Position),
    Completed,
    Retired,
}

pub struct SpeechReader {
    namespace: String,
    mode: ReadingMode,
    parts: Vec<String>,
    state: ReaderState,
}

impl SpeechReader {
    pub fn new(
        namespace: String,
        id: String,
        parts: Vec<String>,
        mode: ReadingMode,
    ) -> sdk::Result<Self> {
        if !proto::permissions::is_valid_control_namespace(&namespace) {
            return Err(GatewayError::Codec("invalid speech namespace".into()));
        }
        let reading = ReadingPart {
            id,
            index: 0,
            count: parts.len(),
        };
        if !reading.is_valid() || !parts.iter().all(|text| valid_utterance(text)) {
            return Err(GatewayError::Codec("invalid speech reading".into()));
        }
        let revision = match mode {
            ReadingMode::WholeParts { revision } => Some(revision),
            ReadingMode::Progressive => None,
        };
        let first = Position {
            reading,
            block: 0,
            received_pcm: 0,
            revision,
            voice: None,
        };
        Ok(Self {
            namespace,
            mode,
            parts,
            state: ReaderState::Active(first),
        })
    }

    /// True only after every part and block completed normally.
    /// Returns `false` while active and after a failure or mid-flight cancellation.
    pub fn is_finished(&self) -> bool {
        matches!(self.state, ReaderState::Completed)
    }

    /// Pull one playable WAVE. Use the same authenticated connection for the
    /// entire reading. After failure or cancellation the reader stays retired
    /// and further pulls fail instead of reporting completion.
    pub async fn next_wave(&mut self, client: &OMachineClient) -> sdk::Result<Option<Vec<u8>>> {
        let mut position = match std::mem::replace(&mut self.state, ReaderState::Retired) {
            ReaderState::Active(position) => position,
            ReaderState::Completed => {
                self.state = ReaderState::Completed;
                return Ok(None);
            }
            ReaderState::Retired => {
                return Err(GatewayError::Codec("speech reading retired".into()));
            }
        };
        let service = SpeechClient::new(client, &self.namespace)?;
        let text = &self.parts[position.reading.index];
        let (audio, more) = match self.mode {
            ReadingMode::WholeParts { revision } => {
                let audio: SynthesizedAudio = service
                    .call(
                        SYNTHESIZE,
                        SynthesisRequest {
                            text: text.clone(),
                            revision,
                            reading: Some(position.reading.clone()),
                        },
                    )
                    .await?;
                (audio, false)
            }
            ReadingMode::Progressive => {
                let response: AudioBlock = service
                    .call(
                        SYNTHESIZE_NEXT,
                        NextBlockRequest {
                            reading: position.reading.clone(),
                            block: position.block,
                            revision: position.revision,
                            text: (position.block == 0).then(|| text.clone()),
                        },
                    )
                    .await?;
                (response.audio, response.more)
            }
        };
        if position
            .revision
            .is_some_and(|revision| revision != audio.revision)
            || !valid_id(&audio.voice, MAX_VOICE_BYTES)
            || position
                .voice
                .as_ref()
                .is_some_and(|voice| voice != &audio.voice)
        {
            return Err(GatewayError::Codec("speech reading changed".into()));
        }
        position.revision = Some(audio.revision);
        position.voice = Some(audio.voice);
        let wave = playback(&audio.wave_base64)?;
        position.received_pcm += wave.len() - wave::HEADER_BYTES;
        if position.received_pcm > wave::MAX_PLAYBACK_BYTES - wave::HEADER_BYTES
            || (more && position.block + 1 >= MAX_BLOCKS_PER_PART)
        {
            return Err(GatewayError::Codec("speech part exceeds limit".into()));
        }
        if more {
            position.block += 1;
        } else {
            position.reading.index += 1;
            position.block = 0;
            position.received_pcm = 0;
        }
        self.state = if position.reading.index < self.parts.len() {
            ReaderState::Active(position)
        } else {
            ReaderState::Completed
        };
        Ok(Some(wave))
    }
}
