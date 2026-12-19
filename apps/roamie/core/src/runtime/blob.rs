// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Load staged bytes only for available slots. Completion order cannot reorder the draft.

use super::{
    RuntimeError, RuntimeResult, SessionHandle, session::Session, transport::Observation,
    worker::Resources,
};
use crate::{
    RoamieError,
    contract::{
        blob::{MessageAttachment, UploadedBlob},
        delivery::MessageDeliveryState,
        identifiers::{LocalAttachmentId, LocalMessageId},
    },
    storage::{StagedAttachment, StorageError},
};
use proto::{BlobId, event::BlobData};
use sdk::{CancelToken, OMachineClient};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UploadId {
    pub message: LocalMessageId,
    pub attachment: LocalAttachmentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadFailure {
    pub id: UploadId,
    pub error: RuntimeError,
}

pub(super) struct UploadResult {
    id: UploadId,
    attempt: u64,
    result: RuntimeResult<UploadedBlob>,
}

struct InFlight {
    attempt: u64,
    cancel: CancelToken,
}

#[derive(Default)]
pub(super) struct Uploads {
    running: BTreeMap<UploadId, InFlight>,
    sequence: u64,
    failure: Option<UploadFailure>,
    retry_at: Option<Instant>,
    retries: u32,
}

impl Uploads {
    pub(super) fn idle(&self) -> bool {
        self.running.is_empty() && self.retry_at.is_none()
    }

    pub(super) fn failure(&self) -> Option<UploadFailure> {
        self.failure
    }

    pub(super) fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    pub(super) fn retry_due(&mut self, now: Instant) {
        if self.retry_at.is_some_and(|when| when <= now) {
            self.retry_at = None;
            self.failure = None;
        }
    }

    pub(super) fn discard(&mut self, message: LocalMessageId) {
        self.running.retain(|id, operation| {
            if id.message == message {
                operation.cancel.cancel();
                return false;
            }
            true
        });
        if self
            .failure
            .is_some_and(|failed| failed.id.message == message)
        {
            self.resume();
        }
    }

    fn resume(&mut self) {
        self.failure = None;
        self.retry_at = None;
        self.retries = 0;
    }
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
    pub(super) fn schedule_uploads(&mut self, resources: &Resources) -> RuntimeResult<()> {
        let slots = resources
            .config
            .concurrent_uploads
            .saturating_sub(self.uploads.running.len());
        if slots == 0 || self.uploads.failure.is_some() {
            return Ok(());
        }
        let pending = self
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
            })
            .filter(|id| !self.uploads.running.contains_key(id))
            .take(slots)
            .collect::<Vec<_>>();
        let link = self.transport.as_mut().ok_or(RuntimeError::Interrupted)?;
        for id in pending {
            if !self.pairing.profile().planes.control {
                self.uploads.failure = Some(UploadFailure {
                    id,
                    error: RuntimeError::PermissionDenied,
                });
                break;
            }
            let staged = resources
                .store
                .staged_attachment(&self.pairing, id.message, id.attachment)?
                .ok_or(StorageError::ReloadRequired)?;
            self.uploads.sequence = self
                .uploads
                .sequence
                .checked_add(1)
                .ok_or(RoamieError::CounterExhausted)?;
            let attempt = self.uploads.sequence;
            let cancel = CancelToken::new();
            self.uploads.running.insert(
                id,
                InFlight {
                    attempt,
                    cancel: cancel.clone(),
                },
            );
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
        if self
            .uploads
            .running
            .get(&id)
            .is_none_or(|op| op.attempt != upload.attempt)
        {
            return Ok(());
        }
        self.uploads.running.remove(&id);
        match upload.result {
            Ok(blob) => {
                resources.store.transition(&mut self.stored, |chat| {
                    chat.attach_uploaded_blob(id.message, id.attachment, blob, &self.id)
                })?;
                if self.uploads.failure.is_none() {
                    self.uploads.retries = 0;
                }
            }
            Err(error) if error.ends_authentication() => return Err(error),
            Err(error) if self.uploads.failure.is_none() => {
                self.uploads.failure = Some(UploadFailure { id, error });
                if error.transient()
                    && let Some(delay) = resources.config.reconnect.next_delay(self.uploads.retries)
                {
                    self.uploads.retries = self.uploads.retries.saturating_add(1);
                    self.uploads.retry_at =
                        Some(Instant::now() + delay.max(Duration::from_millis(10)));
                }
            }
            Err(_) => {}
        }
        Ok(())
    }
}

impl SessionHandle {
    pub async fn retry_uploads(&self) -> RuntimeResult<()> {
        self.call(|session, _| {
            session.uploads.resume();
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
