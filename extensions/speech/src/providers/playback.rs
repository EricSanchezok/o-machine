// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A single bounded synthesis response. Pull at device speed. No worker reads
//! audio in the background while the client is paused or disconnected.

use std::time::Duration;

use reqwest::Response;

use super::{
    Providers, Result, compatible, dashscope,
    dashscope::events::{AudioEvents, MAX_STREAM_BYTES},
    invalid_response, open, unavailable,
};
use crate::{
    route::{Destination, SynthesisPlan},
    wave::{self, HEADER_BYTES, MAX_PLAYBACK_BYTES, PLAYBACK_RATE, StreamWaveLength},
};

const BYTES_PER_MS: usize = PLAYBACK_RATE as usize * 2 / 1000;
const FIRST_BLOCK_BYTES: usize = 480 * BYTES_PER_MS;
const NEXT_BLOCK_BYTES: usize = 1200 * BYTES_PER_MS;
// Keep a real tail until EOF, even when a block ends on an exact boundary.
const MIN_TAIL_BYTES: usize = 80 * BYTES_PER_MS;
const _: () = assert!(
    FIRST_BLOCK_BYTES + (crate::MAX_BLOCKS_PER_PART - 1) * NEXT_BLOCK_BYTES >= MAX_PLAYBACK_BYTES
);
// Give the HTTP request a slightly larger cap than PROVIDER_TIMEOUT so the
// handler's deadline timer always wins deterministically.
const STREAM_TRANSPORT_TIMEOUT: Duration = Duration::from_secs(33);
const _: () = assert!(STREAM_TRANSPORT_TIMEOUT.as_secs() > super::PROVIDER_TIMEOUT.as_secs());

#[derive(Clone, Copy)]
enum HeaderState {
    Pending,
    Canonical(StreamWaveLength),
    NonCanonical,
}

pub(crate) struct StreamingSynthesis {
    response: Option<Response>,
    events: Option<AudioEvents>,
    remaining_transport: usize,
    pending: Vec<u8>,
    header: HeaderState,
    emitted_pcm_bytes: usize,
}

pub(crate) enum SynthesisStream {
    Complete(Option<Vec<u8>>),
    Streaming(Box<StreamingSynthesis>),
}

impl Providers {
    pub(crate) async fn start_synthesis_stream(
        &self,
        plan: &SynthesisPlan,
        key: Option<&str>,
        text: &str,
    ) -> Result<SynthesisStream> {
        let client = self.client(&plan.destination);
        let (request, events, limit) = match &plan.destination {
            Destination::DashScope if plan.model == dashscope::SYNTHESIS_MODEL => (
                dashscope::synthesis(client, plan, text).header("X-DashScope-SSE", "enable"),
                Some(AudioEvents::default()),
                MAX_STREAM_BYTES,
            ),
            Destination::OpenAiCompatible(base) => (
                compatible::synthesis(client, base, plan, text)?,
                None,
                MAX_PLAYBACK_BYTES,
            ),
            // Custom DashScope models may implement only the download protocol.
            Destination::DashScope => {
                return Ok(SynthesisStream::Complete(Some(
                    self.synthesize(plan, key, text).await?,
                )));
            }
        };
        Ok(SynthesisStream::Streaming(Box::new(StreamingSynthesis {
            // A valid 25-second part can outlive the usual 20-second HTTP
            // budget when playback controls the rate of further pulls.
            response: Some(open(request.timeout(STREAM_TRANSPORT_TIMEOUT), key, limit).await?),
            events,
            remaining_transport: limit,
            pending: Vec::new(),
            header: HeaderState::Pending,
            emitted_pcm_bytes: 0,
        })))
    }
}

impl SynthesisStream {
    pub(crate) async fn next_wave(&mut self) -> Result<Vec<u8>> {
        match self {
            Self::Complete(wave) => wave.take().ok_or_else(invalid_response),
            Self::Streaming(stream) => stream.next_wave().await,
        }
    }

    pub(crate) fn has_more(&self) -> bool {
        match self {
            Self::Complete(_) => false,
            Self::Streaming(stream) => stream.response.is_some(),
        }
    }
}

impl StreamingSynthesis {
    fn inspect_header(&mut self) -> HeaderState {
        if matches!(self.header, HeaderState::Pending) && self.pending.len() >= HEADER_BYTES {
            self.header = match wave::stream_length(&self.pending) {
                Ok(length) => HeaderState::Canonical(length),
                Err(_) => HeaderState::NonCanonical,
            };
        }
        self.header
    }

    async fn next_wave(&mut self) -> Result<Vec<u8>> {
        let size = if self.emitted_pcm_bytes == 0 {
            FIRST_BLOCK_BYTES
        } else {
            NEXT_BLOCK_BYTES
        };
        while self.response.is_some() {
            // Keep the original 44-byte header to validate the total at EOF.
            // Providers with extra metadata still work through normalize_download.
            if self.pending.len() >= HEADER_BYTES + size + MIN_TAIL_BYTES
                && matches!(self.inspect_header(), HeaderState::Canonical(_))
            {
                let block = wave::playback_wave(&self.pending[HEADER_BYTES..HEADER_BYTES + size])
                    .map_err(|_| invalid_response())?;
                self.pending.drain(HEADER_BYTES..HEADER_BYTES + size);
                self.emitted_pcm_bytes += size;
                return Ok(block);
            }
            let chunk = match &mut self.response {
                Some(response) => response.chunk().await.map_err(|_| unavailable())?,
                None => None,
            };
            if let Some(chunk) = chunk {
                self.remaining_transport = self
                    .remaining_transport
                    .checked_sub(chunk.len())
                    .ok_or_else(invalid_response)?;
                if let Some(events) = &mut self.events {
                    events
                        .push(&chunk, &mut self.pending)
                        .map_err(|_| invalid_response())?;
                } else {
                    self.pending.extend_from_slice(&chunk);
                }
            } else {
                self.response = None;
                if let Some(events) = &mut self.events {
                    events
                        .finish(&mut self.pending)
                        .map_err(|_| invalid_response())?;
                }
            }
            let received = self.emitted_pcm_bytes + self.pending.len();
            if received > MAX_PLAYBACK_BYTES
                || matches!(
                    self.inspect_header(),
                    HeaderState::Canonical(StreamWaveLength::Exact(length))
                        if received > length || (self.response.is_none() && received != length)
                )
            {
                return Err(invalid_response());
            }
        }
        let audio = if self.emitted_pcm_bytes == 0 {
            wave::normalize_download(&self.pending)
        } else {
            wave::playback_wave(&self.pending[HEADER_BYTES..])
        };
        audio.map_err(|_| invalid_response())
    }
}
