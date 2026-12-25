// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compiled inputs are immutable and shared by content address within one
//! authorized session. A host persists choices by message occurrence only.

use proto::{BlobId, id::is_valid_sha256_digest};
use sdk::OMachineClient;
use serde::Deserialize;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{AnswerView, Choices, Interaction, PreparedAnswer};
use crate::contract::{AnswerError, AnswerResult};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerRequest {
    pub document_id: BlobId,
    pub thread: String,
    pub event_id: String,
    pub revision: Option<String>,
    pub interaction: Option<Interaction>,
}

impl AnswerRequest {
    pub fn occurrence(&self) -> AnswerResult<String> {
        if !is_valid_sha256_digest(&self.document_id)
            || self.thread.is_empty()
            || self.thread.len() > 256
            || self.event_id.is_empty()
            || self.event_id.len() > 128
            || self.interaction.is_some() != self.revision.is_some()
        {
            return Err(AnswerError::Stale);
        }
        let key = serde_json::to_vec(&(&self.thread, &self.event_id, &self.document_id))
            .map_err(|_| AnswerError::Stale)?;
        Ok(BlobId::from_content(&key).to_string())
    }
}

type Cache = VecDeque<(BlobId, Arc<PreparedAnswer>)>;

#[derive(Default)]
pub struct AnswerSession {
    cache: Mutex<Cache>,
    writers: Mutex<HashMap<String, Weak<Semaphore>>>,
}

/// The write permit remains held until the host checks its session and commits
/// the new choices. Opaque local state never crosses the presentation bridge.
pub struct Transition {
    pub view: AnswerView,
    pub saved: Option<Vec<u8>>,
    _permit: OwnedSemaphorePermit,
}

// Bound untrusted work even when the caller cancels and starts a new session.
static WORKERS: Semaphore = Semaphore::const_new(3);

impl AnswerSession {
    pub fn cached(&self, id: &BlobId) -> Option<Arc<PreparedAnswer>> {
        let mut cache = self.cache.lock().ok()?;
        let index = cache.iter().position(|(key, _)| key == id)?;
        let entry = cache.remove(index)?;
        let answer = Arc::clone(&entry.1);
        cache.push_front(entry);
        Some(answer)
    }

    pub async fn load(
        &self,
        client: &OMachineClient,
        id: BlobId,
    ) -> AnswerResult<Arc<PreparedAnswer>> {
        if let Some(answer) = self.cached(&id) {
            return Ok(answer);
        }
        let answer = Arc::new(PreparedAnswer::download(client, id.clone()).await?);
        let mut cache = self.cache.lock().map_err(|_| AnswerError::Stale)?;
        cache.retain(|(key, _)| key != &id);
        cache.push_front((id, Arc::clone(&answer)));
        cache.truncate(6);
        Ok(answer)
    }

    pub async fn transition<E: From<AnswerError>>(
        &self,
        answer: Arc<PreparedAnswer>,
        request: AnswerRequest,
        read_choices: impl Future<Output = Result<Option<Vec<u8>>, E>> + Send,
    ) -> Result<Transition, E> {
        let occurrence = request.occurrence()?;
        let writer = {
            let mut writers = self.writers.lock().map_err(|_| AnswerError::Stale)?;
            writers.retain(|_, writer| writer.strong_count() > 0);
            if let Some(writer) = writers.get(&occurrence).and_then(Weak::upgrade) {
                writer
            } else {
                let writer = Arc::new(Semaphore::new(1));
                writers.insert(occurrence, Arc::downgrade(&writer));
                writer
            }
        };
        let permit = writer
            .acquire_owned()
            .await
            .map_err(|_| AnswerError::Stale)?;
        let stored_bytes = read_choices.await?;
        let work = WORKERS.acquire().await.map_err(|_| AnswerError::Stale)?;
        let (view, saved) = tokio::task::spawn_blocking(move || {
            let _work = work;
            let previous = stored_bytes
                .as_deref()
                .filter(|b| b.len() <= super::MAX_CHOICES_BYTES)
                .and_then(|b| serde_json::from_slice::<Choices>(b).ok());
            if let Some(revision) = request.revision
                && revision != previous.as_ref().map_or(0, |c| c.revision).to_string()
            {
                return Err(AnswerError::Stale);
            }
            let (view, next) = answer.interact(previous.as_ref(), request.interaction.as_ref())?;
            let encoded_choices = request
                .interaction
                .map(|_| serde_json::to_vec(&next))
                .transpose()
                .map_err(|_| AnswerError::Stale)?;
            Ok((view, encoded_choices))
        })
        .await
        .map_err(|_| AnswerError::Computation)??;
        Ok(Transition {
            view,
            saved,
            _permit: permit,
        })
    }
}
