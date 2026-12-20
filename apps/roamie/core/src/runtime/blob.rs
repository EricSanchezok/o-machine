// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Load staged bytes only for available slots. Completion order cannot reorder the draft.

use super::{
    MediaUpload, RuntimeError, RuntimeResult, SessionHandle, UploadFailure, UploadId,
    session::Session,
    transport::Observation,
    upload_budget::{UploadBudget, UploadPermit},
    worker::Resources,
};
use crate::{
    RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        connection::SynchronizationState,
        delivery::MessageDeliveryState,
    },
    storage::StorageError,
};
use proto::{BlobId, Bytes};
use sdk::OMachineClient;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::time::Instant;

/// The SDK places the ID directly into the request path.
pub(super) fn validate_blob_path(id: &BlobId) -> RuntimeResult<()> {
    if matches!(id.as_str(), "." | "..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
    {
        return Err(RoamieError::InvalidAttachment.into());
    }
    Ok(())
}

pub(super) fn content_id(digest: &sha2::digest::Output<Sha256>) -> String {
    use std::fmt::Write;
    let mut value = String::with_capacity(71);
    value.push_str("sha256:");
    for byte in digest {
        let _ = write!(value, "{byte:02x}");
    }
    value
}

pub(super) struct UploadResult {
    id: UploadId,
    attempt: u64,
    result: RuntimeResult<VerifiedUpload>,
}

/// Keep the existing bounded upload allocation until the verified receipt
/// reaches its owner. Cache failure cannot change a delivery result.
pub(super) struct VerifiedUpload {
    blob: UploadedBlob,
    photo: Option<Bytes>,
}

impl VerifiedUpload {
    pub(super) fn cache_photo(
        self,
        resources: &mut Resources,
        pairing: &crate::storage::Pairing,
    ) -> UploadedBlob {
        if let Some(bytes) = self.photo {
            let _ = resources.store.cache_media(
                pairing,
                &self.blob.blob_id,
                &bytes,
                resources.config.media_budget_bytes,
            );
        }
        self.blob
    }
}

pub(super) async fn upload_verified(
    client: Arc<OMachineClient>,
    media: MediaUpload,
    permit: Arc<UploadPermit>,
    progress: impl Fn(u64, u64) + Send + Sync + 'static,
) -> RuntimeResult<VerifiedUpload> {
    let (body, expected_id) = tokio::task::spawn_blocking(move || {
        let body = media.into_blob(permit)?;
        let expected_id = content_id(&Sha256::digest(&body.bytes));
        Ok::<_, RuntimeError>((body, expected_id))
    })
    .await
    .map_err(|_| RuntimeError::RuntimeUnavailable)??;
    let expected = body.bytes.len();
    let photo = (expected <= super::image_compress::MAX_THUMBNAIL_SOURCE
        && body.mime.starts_with("image/"))
    .then(|| body.bytes.clone());
    let receipt = client.blobs().upload_with_progress(body, progress).await?;
    if receipt.id.as_str() != expected_id
        || usize::try_from(receipt.size_bytes).ok() != Some(expected)
        || receipt.mime.trim().is_empty()
    {
        return Err(RuntimeError::Protocol);
    }
    Ok(VerifiedUpload {
        blob: UploadedBlob {
            blob_id: receipt.id,
            mime: receipt.mime,
            name: receipt.name,
        },
        photo,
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

    pub(super) fn upload_deadline(&self, budget: &UploadBudget) -> Option<Instant> {
        // A completion or a Sync page wakes the scheduler when it has no free slot
        // or cannot send yet. Polling an expired timer here would spin the worker.
        let deadline = self.uploads.retry_deadline(self.staged_uploads().ok()?)?;
        let capacity = budget.available();
        if capacity.slots == 0
            || capacity.body_bytes == 0
            || self.stored.chat().ok()?.history_progress().synchronization
                != SynchronizationState::Current
        {
            return None;
        }
        Some(deadline)
    }

    pub(super) fn schedule_uploads(&mut self, resources: &Resources) -> RuntimeResult<()> {
        let capacity = resources.upload_budget.available();
        if capacity.slots == 0 || capacity.body_bytes == 0 {
            return Ok(());
        }
        let now = Instant::now();
        let pending = self
            .staged_uploads()?
            .take_while(|id| self.uploads.before_deferred(id))
            .filter(|id| self.uploads.eligible(id, now))
            .take(capacity.slots)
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
            // The worker is the sole allocator. Capacity can only increase during the SQLite read.
            let budget = resources.upload_budget.available().body_bytes;
            let staged = match resources.store.load_staged_with_budget(
                &self.pairing,
                id.message,
                id.attachment,
                budget,
            ) {
                Err(StorageError::MediaTooLarge)
                    if budget < proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES =>
                {
                    self.uploads.defer_until_release(id);
                    break;
                }
                result => result?.ok_or(StorageError::ReloadRequired)?,
            };
            let bytes = staged.content.len();
            let permit = resources.upload_budget.reserve(bytes)?;
            let media = MediaUpload::new(staged.mime, staged.name, staged.content);
            let operation = self.uploads.start(id, bytes, permit)?;
            let attempt = operation.attempt;
            let cancel = operation.cancel.clone();
            let wake = Arc::clone(&resources.upload_progress_changed);
            let client = Arc::clone(&link.client);
            link.spawn(async move {
                let result = tokio::select! {
                    () = cancel.cancelled() => Err(RoamieError::OperationCancelled.into()),
                    response = upload_verified(
                        client,
                        media,
                        Arc::clone(&operation.permit),
                        move |bytes, _| operation.report(bytes, &wake),
                    ) => response,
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
            Ok(receipt) => {
                let blob = receipt.cache_photo(resources, &self.pairing);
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
}
