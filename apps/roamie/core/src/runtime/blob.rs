// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Load staged bytes only for available slots. Completion order cannot reorder the draft.

use super::{
    RuntimeError, RuntimeResult, SessionHandle, UploadFailure, UploadId, session::Session,
    transport::Observation, worker::Resources,
};
use crate::{
    RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        connection::SynchronizationState,
        delivery::MessageDeliveryState,
    },
    storage::{StagedAttachment, StorageError},
};
use proto::{BlobId, event::BlobData};
use sdk::OMachineClient;
use std::sync::Arc;
use tokio::time::Instant;

pub(super) struct UploadResult {
    id: UploadId,
    attempt: u64,
    result: RuntimeResult<UploadedBlob>,
}

async fn upload(
    client: Arc<OMachineClient>,
    staged: StagedAttachment,
) -> RuntimeResult<UploadedBlob> {
    let expected = staged.content.len();
    let receipt = client
        .blobs()
        .upload(BlobData::new(staged.mime, staged.name, staged.content))
        .await?;
    if usize::try_from(receipt.size_bytes).ok() != Some(expected) || receipt.mime.trim().is_empty()
    {
        return Err(RuntimeError::Protocol);
    }
    Ok(UploadedBlob {
        blob_id: receipt.id,
        mime: receipt.mime,
        name: receipt.name,
    })
}

impl Session {
    fn staged_uploads(&self) -> RuntimeResult<impl Iterator<Item = UploadId> + '_> {
        Ok(self
            .stored
            .chat()?
            .outbox_entries()
            .filter(|entry| entry.delivery == MessageDeliveryState::Queued)
            .flat_map(|entry| {
                entry
                    .message
                    .content
                    .attachments
                    .iter()
                    .filter_map(|part| match part {
                        MessageAttachment::Staged { attachment_id } => Some(UploadId {
                            message: entry.message.local_message_id,
                            attachment: *attachment_id,
                        }),
                        MessageAttachment::Uploaded { .. } => None,
                    })
            }))
    }

    pub(super) fn upload_failures(
        &self,
    ) -> RuntimeResult<impl Iterator<Item = UploadFailure> + '_> {
        Ok(self.uploads.failures_in_order(self.staged_uploads()?))
    }

    pub(super) fn upload_deadline(&self, limit: usize) -> Option<Instant> {
        // A completion or a Sync page wakes the scheduler when it has no free slot
        // or cannot send yet. Polling an expired timer here would spin the worker.
        if self.uploads.available_slots(limit) == 0
            || self.stored.chat().ok()?.history_progress().synchronization
                != SynchronizationState::Current
        {
            return None;
        }
        self.uploads.next_retry()
    }

    pub(super) fn schedule_uploads(&mut self, resources: &Resources) -> RuntimeResult<()> {
        let slots = self
            .uploads
            .available_slots(resources.config.concurrent_uploads);
        if slots == 0 {
            return Ok(());
        }
        let now = Instant::now();
        let pending = self
            .staged_uploads()?
            .filter(|id| self.uploads.eligible(id, now))
            .take(slots)
            .collect::<Vec<_>>();
        let link = self.transport.as_mut().ok_or(RuntimeError::Interrupted)?;
        for id in pending {
            if !self.pairing.profile().planes.control {
                self.uploads.record_failure(
                    id,
                    RuntimeError::PermissionDenied,
                    0,
                    &resources.config.reconnect,
                );
                continue;
            }
            let staged = resources
                .store
                .staged_attachment(&self.pairing, id.message, id.attachment)?
                .ok_or(StorageError::ReloadRequired)?;
            let (attempt, cancel) = self.uploads.start(id)?;
            let client = Arc::clone(&link.client);
            link.spawn(async move {
                let result = tokio::select! {
                    () = cancel.cancelled() => Err(RoamieError::OperationCancelled.into()),
                    response = upload(client, staged) => response,
                };
                Observation::Uploaded(UploadResult {
                    id,
                    attempt,
                    result,
                })
            });
        }
        Ok(())
    }

    pub(super) fn finish_upload(
        &mut self,
        resources: &mut Resources,
        upload: UploadResult,
    ) -> RuntimeResult<()> {
        let id = upload.id;
        let Some(retries) = self.uploads.finish(id, upload.attempt) else {
            return Ok(());
        };
        match upload.result {
            Ok(blob) => {
                resources.store.transition(&mut self.stored, |chat| {
                    chat.attach_uploaded_blob(id.message, id.attachment, blob, &self.id)
                })?;
            }
            Err(error) if error.ends_authentication() => return Err(error),
            Err(error) => {
                self.uploads
                    .record_failure(id, error, retries, &resources.config.reconnect);
            }
        }
        Ok(())
    }
}

impl SessionHandle {
    /// Failed staged parts in message and draft order, including automatic retries waiting for a slot.
    pub async fn upload_failures(&self) -> RuntimeResult<Vec<UploadFailure>> {
        self.call(|session, _| Ok(session.upload_failures()?.collect()))
            .await
    }

    /// Reset only this failed part's retry budget. A running or retired attempt is unaffected.
    pub async fn retry_upload(&self, id: UploadId) -> RuntimeResult<bool> {
        self.call(move |session, _| Ok(session.uploads.retry(id)))
            .await
    }

    /// Reset all waiting and blocked parts without interrupting uploads in progress.
    pub async fn retry_uploads(&self) -> RuntimeResult<()> {
        self.call(|session, _| {
            session.uploads.retry_all();
            Ok(())
        })
        .await
    }

    pub async fn clear_media_cache(&self) -> RuntimeResult<usize> {
        self.call(|session, resources| Ok(resources.store.clear_media_cache(&session.pairing)?))
            .await
    }

    /// Read a downloaded blob offline when present. A cache write failure cannot lose a successful fetch.
    pub async fn media(&self, id: BlobId) -> RuntimeResult<Vec<u8>> {
        let lookup = id.clone();
        let cached = self
            .call(move |session, resources| {
                session
                    .stored
                    .chat()?
                    .environment()
                    .require_authenticated()?;
                match resources.store.cached_media(&session.pairing, &lookup) {
                    Ok(hit) => Ok(hit),
                    Err(StorageError::PairingRemoved) => Err(StorageError::PairingRemoved.into()),
                    Err(_) => Ok(None),
                }
            })
            .await?;
        if let Some(bytes) = cached {
            return Ok(bytes);
        }
        let source = id.clone();
        let content = self
            .control(move |client| async move {
                let size = client.blobs().head(&source).await?.size_bytes;
                if size == 0 || size > proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES as u64 {
                    return Err(StorageError::MediaTooLarge.into());
                }
                let (bytes, total) = client.blobs().download_range(&source, 0, size - 1).await?;
                if size != total || bytes.len() as u64 != size {
                    return Err(RuntimeError::Protocol);
                }
                Ok(bytes.to_vec())
            })
            .await?;
        self.call(move |session, resources| {
            session
                .stored
                .chat()?
                .environment()
                .require_delivery_connection()?;
            if content.len() <= resources.config.media_budget_bytes
                && let Err(StorageError::PairingRemoved) = resources.store.cache_media(
                    &session.pairing,
                    &id,
                    &content,
                    resources.config.media_budget_bytes,
                )
            {
                return Err(StorageError::PairingRemoved.into());
            }
            Ok(content)
        })
        .await
    }
}
