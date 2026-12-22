// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A single bounded synthesis response. Pull at device speed. No worker reads
//! audio in the background while the client is paused or disconnected.

use reqwest::Response;

use super::{
    Providers, Result, compatible, dashscope,
    dashscope::events::{AudioEvents, MAX_STREAM_BYTES},
    invalid_response, open, unavailable,
};
use crate::{
    route::{Destination, SynthesisPlan},
    wave::{self, HEADER_BYTES, MAX_PLAYBACK_BYTES, PLAYBACK_RATE},
};

const BYTES_PER_MS: usize = PLAYBACK_RATE as usize * 2 / 1000;
const FIRST_BLOCK: usize = 480 * BYTES_PER_MS;
const NEXT_BLOCK: usize = 1200 * BYTES_PER_MS;
// Keep a real tail until EOF, even when a block ends on an exact boundary.
const MIN_TAIL: usize = 80 * BYTES_PER_MS;
const _: () =
    assert!(FIRST_BLOCK + (crate::MAX_BLOCKS_PER_PART - 1) * NEXT_BLOCK >= MAX_PLAYBACK_BYTES);

pub(crate) struct Playback {
    response: Option<Response>,
    events: Option<AudioEvents>,
    remaining_transport: usize,
    pending: Vec<u8>,
    emitted: usize,
}

impl Providers {
    pub(crate) async fn start_playback(
        &self,
        plan: &SynthesisPlan,
        key: Option<&str>,
        text: &str,
    ) -> Result<Playback> {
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
                return Ok(Playback {
                    response: None,
                    events: None,
                    remaining_transport: 0,
                    pending: self.synthesize(plan, key, text).await?,
                    emitted: 0,
                });
            }
        };
        Ok(Playback {
            // A valid 25-second part can outlive the usual 20-second HTTP
            // budget when playback controls the rate of further pulls.
            response: Some(open(request.timeout(super::PROVIDER_TIMEOUT), key, limit).await?),
            events,
            remaining_transport: limit,
            pending: Vec::new(),
            emitted: 0,
        })
    }
}

impl Playback {
    pub(crate) async fn next_wave(&mut self) -> Result<Vec<u8>> {
        let size = if self.emitted == 0 {
            FIRST_BLOCK
        } else {
            NEXT_BLOCK
        };
        while let Some(response) = &mut self.response {
            // Keep the original 44-byte header to validate the total at EOF.
            // Providers with extra metadata still work through normalize_download.
            if self.pending.len() >= HEADER_BYTES + size + MIN_TAIL
                && wave::stream_length(&self.pending).is_ok()
            {
                let block = wave::playback_wave(&self.pending[HEADER_BYTES..HEADER_BYTES + size])
                    .map_err(|_| invalid_response())?;
                self.pending.drain(HEADER_BYTES..HEADER_BYTES + size);
                self.emitted += size;
                return Ok(block);
            }
            if let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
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
            let received = self.emitted + self.pending.len();
            if received > MAX_PLAYBACK_BYTES
                || matches!(wave::stream_length(&self.pending),
                Ok(Some(length)) if received > length || (self.response.is_none() && received != length))
            {
                return Err(invalid_response());
            }
        }
        let audio = if self.emitted == 0 {
            wave::normalize_download(&self.pending)
        } else {
            wave::playback_wave(&self.pending[HEADER_BYTES..])
        };
        audio.map_err(|_| invalid_response())
    }

    pub(crate) fn has_more(&self) -> bool {
        self.response.is_some()
    }
}
