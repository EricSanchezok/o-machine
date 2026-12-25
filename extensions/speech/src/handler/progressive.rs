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
    config::Synthesis, providers::SynthesisStream, readings::ReadingPartGuard, valid_utterance,
};

const MAX_IDLE: Duration = Duration::from_secs(4);

struct ActiveStream {
    actor: String,
    reading: ReadingPart,
    revision: u64,
    next_block: usize,
    deadline: Instant,
    part: ReadingPartGuard,
    stream: SynthesisStream,
    _permit: OwnedSemaphorePermit,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct WaitingStream {
    active: ActiveStream,
    expires: Instant,
    expiry_task: AbortOnDrop,
}

#[derive(Default)]
pub(super) struct WaitingStreams(Arc<Mutex<Vec<WaitingStream>>>);

impl WaitingStreams {
    /// Evict any waiting stream for `(actor, reading_id)` and drop it outside the lock.
    /// Returns `true` if a waiting stream was removed.
    pub(super) fn discard(&self, actor: &str, reading_id: &str) -> bool {
        let removed = {
            let Ok(mut entries) = self.0.lock() else {
                return false;
            };
            drain_matching(&mut entries, |entry| {
                entry.active.actor == actor && entry.active.reading.id == reading_id
            })
        };
        let existed = !removed.is_empty();
        drop(removed);
        existed
    }

    fn take(&self, actor: &str, request: &NextBlockRequest) -> Result<ActiveStream> {
        let waiting = {
            let mut entries = self.0.lock().map_err(|_| expired())?;
            let position = entries
                .iter()
                .position(|entry| {
                    entry.active.actor == actor && entry.active.reading.id == request.reading.id
                })
                .ok_or_else(expired)?;
            entries.swap_remove(position)
        };
        // Mutex is released before aborting the expiry timer or dropping a rejected stream.
        let WaitingStream {
            active,
            expires,
            expiry_task,
        } = waiting;
        drop(expiry_task);
        if expires <= Instant::now()
            || active.reading != request.reading
            || Some(active.revision) != request.revision
            || active.next_block != request.block
            || request.text.is_some()
        {
            return Err(expired());
        }
        Ok(active)
    }

    fn park(&self, active: ActiveStream) -> Result<()> {
        let expires = active.deadline.min(Instant::now() + MAX_IDLE);
        if expires <= Instant::now() {
            return Err(expired());
        }
        let evicted = {
            let mut entries = self.0.lock().map_err(|_| expired())?;
            let evicted = drain_matching(&mut entries, |entry| {
                entry.active.actor == active.actor && entry.active.reading.id == active.reading.id
            });
            let queue = Arc::downgrade(&self.0);
            // A disconnected phone may never call us again. Release its socket,
            // reading ticket and quota even in a completely idle service.
            let expiry_task = tokio::spawn(async move {
                sleep_until(expires).await;
                let expired_entries = {
                    let Some(queue) = queue.upgrade() else {
                        return;
                    };
                    let Ok(mut waiting) = queue.lock() else {
                        return;
                    };
                    let now = Instant::now();
                    drain_matching(&mut waiting, |item| item.expires <= now)
                };
                drop(expired_entries);
            });
            entries.push(WaitingStream {
                active,
                expires,
                expiry_task: AbortOnDrop(expiry_task),
            });
            evicted
        };
        drop(evicted);
        Ok(())
    }
}

fn drain_matching<T>(entries: &mut Vec<T>, mut predicate: impl FnMut(&T) -> bool) -> Vec<T> {
    let mut removed = Vec::new();
    let mut index = 0;
    while index < entries.len() {
        if predicate(&entries[index]) {
            removed.push(entries.swap_remove(index));
        } else {
            index += 1;
        }
    }
    removed
}

impl SpeechService {
    pub(super) async fn synthesize_next(
        &self,
        actor: &str,
        request: NextBlockRequest,
        config: &ExtensionConfigSnapshot,
    ) -> Result<Value> {
        let synthesis = Synthesis::resolve(config);
        let starting = request.block == 0;
        let mut active = if starting {
            let text = request
                .text
                .filter(|text| valid_utterance(text))
                .ok_or_else(invalid_request)?;
            let revision = match request.revision {
                Some(revision) => revision,
                None if request.reading.index == 0 => config.revision,
                None => return Err(invalid_request()),
            };
            // Evict any waiting stream for this reading before acquiring a permit.
            // If one existed, this block-0 request is an invalid replay or overlap
            // of an active part; dropping it immediately retires the reading,
            // socket, and permit.
            if self.waiting.discard(actor, &request.reading.id) {
                return Err(expired());
            }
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
            let stream = timeout_at(
                deadline,
                self.providers.start_synthesis_stream(
                    &part.plan,
                    synthesis.route.connection()?.key,
                    &text,
                ),
            )
            .await
            .map_err(|_| ExtensionHandlerError::unavailable("Speech request timed out"))??;
            ActiveStream {
                actor: actor.to_owned(),
                reading: request.reading,
                revision,
                next_block: 0,
                deadline,
                part,
                stream,
                _permit: permit,
            }
        } else {
            let active = self.waiting.take(actor, &request)?;
            active.part.check_active()?;
            if active.part.plan.destination != synthesis.plan()?.destination {
                return Err(expired());
            }
            active
        };
        let wave = timeout_at(active.deadline, active.stream.next_wave())
            .await
            .map_err(|_| {
                if starting {
                    ExtensionHandlerError::unavailable("Speech request timed out")
                } else {
                    expired()
                }
            })??;
        let more = active.stream.has_more();
        let revision = active.revision;
        let voice = if more {
            active.part.check_active()?;
            active.next_block += 1;
            if active.next_block >= MAX_BLOCKS_PER_PART {
                return Err(expired());
            }
            let voice = active.part.plan.voice.clone();
            self.waiting.park(active)?;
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
