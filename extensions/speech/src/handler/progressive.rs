// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A continuation keeps the original provider request and semaphore permit.
//! Only the initiating actor can advance it. No credential or text is cached.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use proto::{ExtensionConfigSnapshot, Value};
use sdk::ExtensionHandlerError;
use tokio::{
    sync::OwnedSemaphorePermit,
    task::JoinHandle,
    time::{Instant, sleep_until, timeout_at},
};

use super::{Result, SpeechService, encode, invalid_request};
use crate::{
    AudioBlock, MAX_BLOCKS_PER_PART, NextBlockRequest, ReadingPart, SynthesizedAudio,
    config::Synthesis, providers::Playback, readings::ReadingPartGuard, valid_utterance,
};

const MAX_IDLE: Duration = Duration::from_secs(4);

struct ActivePlayback {
    actor: String,
    reading: ReadingPart,
    revision: u64,
    next_block: usize,
    deadline: Instant,
    part: ReadingPartGuard,
    response: Playback,
    _permit: OwnedSemaphorePermit,
}

struct Paused {
    active: ActivePlayback,
    expires: Instant,
    expiry_task: JoinHandle<()>,
}

#[derive(Default)]
pub(super) struct PendingPlaybacks(Arc<Mutex<Vec<Paused>>>);

impl PendingPlaybacks {
    fn resume(&self, actor: &str, request: &NextBlockRequest) -> Result<ActivePlayback> {
        let mut entries = self.0.lock().map_err(|_| expired())?;
        let position = entries
            .iter()
            .position(|entry| {
                entry.active.actor == actor && entry.active.reading.id == request.reading.id
            })
            .ok_or_else(expired)?;
        let paused = entries.swap_remove(position);
        paused.expiry_task.abort();
        let active = paused.active;
        if paused.expires <= Instant::now()
            || active.reading != request.reading
            || Some(active.revision) != request.revision
            || active.next_block != request.block
            || request.text.is_some()
        {
            return Err(expired());
        }
        Ok(active)
    }

    fn pause(&self, active: ActivePlayback) -> Result<()> {
        let expires = active.deadline.min(Instant::now() + MAX_IDLE);
        let mut entries = self.0.lock().map_err(|_| expired())?;
        let pending = Arc::downgrade(&self.0);
        // A disconnected phone may never call us again. Release its socket,
        // reading ticket and quota even in a completely idle service.
        let expiry_task = tokio::spawn(async move {
            sleep_until(expires).await;
            if let Some(queue) = pending.upgrade()
                && let Ok(mut paused) = queue.lock()
            {
                paused.retain(|item| item.expires > Instant::now());
            }
        });
        entries.push(Paused {
            active,
            expires,
            expiry_task,
        });
        Ok(())
    }
}

impl SpeechService {
    pub(super) async fn synthesize_next(
        &self,
        actor: &str,
        request: NextBlockRequest,
        config: &ExtensionConfigSnapshot,
    ) -> Result<Value> {
        let synthesis = Synthesis::resolve(config);
        let mut active = if request.block == 0 {
            let text = request
                .text
                .filter(|text| valid_utterance(text))
                .ok_or_else(invalid_request)?;
            let revision = match request.revision {
                Some(revision) => revision,
                None if request.reading.index == 0 => config.revision,
                None => return Err(invalid_request()),
            };
            let permit = self
                .permits
                .clone()
                .try_acquire_owned()
                .map_err(|_| ExtensionHandlerError::unavailable("Speech is busy"))?;
            let part = self.readings.begin_part(
                actor,
                Some(request.reading.clone()),
                revision,
                config.revision,
                synthesis.plan(),
            )?;
            let deadline = Instant::now() + super::PROVIDER_TIMEOUT;
            let response = timeout_at(
                deadline,
                self.providers
                    .start_playback(&part.plan, synthesis.route.connection()?.key, &text),
            )
            .await
            .map_err(|_| expired())??;
            ActivePlayback {
                actor: actor.to_owned(),
                reading: request.reading,
                revision,
                next_block: 0,
                deadline,
                part,
                response,
                _permit: permit,
            }
        } else {
            let active = self.pending.resume(actor, &request)?;
            active.part.check_active()?;
            if active.part.plan.destination != synthesis.plan()?.destination {
                return Err(expired());
            }
            active
        };
        let wave = timeout_at(active.deadline, active.response.next_wave())
            .await
            .map_err(|_| expired())??;
        let more = active.response.has_more();
        let revision = active.revision;
        let voice = if more {
            active.part.check_active()?;
            active.next_block += 1;
            if active.next_block >= MAX_BLOCKS_PER_PART {
                return Err(expired());
            }
            let voice = active.part.plan.voice.clone();
            self.pending.pause(active)?;
            voice
        } else {
            active.part.complete()?
        };
        encode(AudioBlock {
            audio: SynthesizedAudio {
                wave_base64: STANDARD.encode(wave),
                revision,
                voice,
            },
            more,
        })
    }
}

fn expired() -> ExtensionHandlerError {
    ExtensionHandlerError::new(
        "reading_expired",
        "This reading ended. Start a new reading to hear it again",
    )
}
