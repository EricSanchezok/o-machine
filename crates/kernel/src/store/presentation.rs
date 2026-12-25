// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve explicit presentation IDs against immutable blobs. Never infer a message from a file.

use std::fmt::Display;
use std::sync::Arc;

use proto::event::{BlobData, Part};
use proto::id::is_valid_sha256_digest;
use proto::presentation::MAX_PRESENTATION_BYTES;
use proto::{BlobId, Presentation, PresentationDocument};

use super::{BLOB_PIN_OWNER_EVENTS, BLOB_PIN_OWNER_INBOX_PRESENTATION_PREFIX, BlobStore};
use crate::error::{KernelError, Result};

fn invalid_presentation(reason: impl Display) -> KernelError {
    KernelError::InvalidArgument(format!(
        "{reason}; omit the presentation and continue with plain text, or provide a valid presentation blob ID"
    ))
}

fn missing_presentation(presentation_id: &BlobId) -> KernelError {
    KernelError::NotFound(format!(
        "presentation '{presentation_id}' does not exist or has expired; omit the presentation and continue with plain text, or provide an existing presentation blob ID"
    ))
}

fn missing_presentation_asset(presentation_id: &BlobId, asset_id: &BlobId) -> KernelError {
    KernelError::NotFound(format!(
        "asset '{asset_id}' declared by presentation '{presentation_id}' does not exist or has expired; omit the presentation and continue with plain text, or provide a presentation whose assets are available"
    ))
}

fn map_document_lookup_error(presentation_id: &BlobId, err: KernelError) -> KernelError {
    match err {
        KernelError::BlobNotFound(_) => missing_presentation(presentation_id),
        other => other,
    }
}

async fn load_document(blobs: &dyn BlobStore, id: &BlobId) -> Result<PresentationDocument> {
    if !is_valid_sha256_digest(id) {
        return Err(invalid_presentation(format_args!(
            "presentation blob ID '{id}' must be a sha256 digest"
        )));
    }
    // Avoid reading a large ordinary attachment supplied in place of a document.
    let meta = blobs
        .head(id)
        .await
        .map_err(|err| map_document_lookup_error(id, err))?;
    PresentationDocument::validate_metadata(&meta.mime, meta.size_bytes)
        .map_err(invalid_presentation)?;
    // Bound the actual read too. A truncated or replaced file must never dictate which
    // unrelated assets this machine pins under the permanent event owner.
    let bytes = blobs
        .get_range(id, 0, MAX_PRESENTATION_BYTES + 1)
        .await
        .map_err(|err| map_document_lookup_error(id, err))?;
    if bytes.len() as u64 != meta.size_bytes || BlobId::from_content(&bytes) != *id {
        return Err(invalid_presentation(format_args!(
            "presentation '{id}' content does not match its blob ID"
        )));
    }
    PresentationDocument::from_blob(&BlobData::new(meta.mime, None, bytes))
        .map_err(invalid_presentation)
}

/// Resolve the model's short argument. Asset existence is verified atomically when pinning
/// for inbox reservation or tape persistence.
pub(crate) async fn resolve_presentation(
    blobs: &dyn BlobStore,
    id: BlobId,
) -> Result<Presentation> {
    let document = load_document(blobs, &id).await?;
    Ok(Presentation {
        blob_id: id,
        format: document.format,
        version: document.version,
    })
}

/// Resolved presentation document blob and its declared asset dependencies ready for atomic pinning.
pub(super) struct PresentationPinPlan {
    blob_id: BlobId,
    assets: Vec<BlobId>,
}

impl PresentationPinPlan {
    pub(super) fn all_ids(&self) -> Vec<BlobId> {
        let mut ids = self.assets.clone();
        ids.push(self.blob_id.clone());
        ids
    }

    /// Maps a missing-blob error from pinning into an actionable presentation diagnostic while
    /// leaving ordinary attachment `BlobNotFound` errors untouched.
    pub(super) fn map_pin_error(&self, err: KernelError) -> KernelError {
        match err {
            KernelError::BlobNotFound(missing) if missing == self.blob_id => {
                missing_presentation(&self.blob_id)
            }
            KernelError::BlobNotFound(missing) if self.assets.contains(&missing) => {
                missing_presentation_asset(&self.blob_id, &missing)
            }
            other => other,
        }
    }
}

/// Structured inputs carry untrusted metadata. Use only the document's own dependency list.
pub(super) async fn presentation_pin_plan(
    blobs: &dyn BlobStore,
    parts: &[Part],
) -> Result<Option<PresentationPinPlan>> {
    let Some(reference) = Presentation::from_message(parts).map_err(invalid_presentation)? else {
        return Ok(None);
    };
    let document = load_document(blobs, &reference.blob_id).await?;
    if document.format != reference.format || document.version != reference.version {
        return Err(invalid_presentation(format_args!(
            "presentation reference '{}' does not match its stored document",
            reference.blob_id
        )));
    }
    Ok(Some(PresentationPinPlan {
        blob_id: reference.blob_id,
        assets: document.assets,
    }))
}

/// A short-lived, cancel-safe pin protecting an internal message while its inbox decides admission.
/// The permanent event owner takes over on acceptance; rejection or async cancellation releases
/// only this attempt.
#[must_use]
pub(crate) struct InboxPresentation {
    blobs: Arc<dyn BlobStore>,
    owner: String,
    ids: Vec<BlobId>,
    armed: bool,
}

impl InboxPresentation {
    pub(crate) async fn reserve(blobs: Arc<dyn BlobStore>, parts: &[Part]) -> Result<Option<Self>> {
        let Some(plan) = presentation_pin_plan(blobs.as_ref(), parts).await? else {
            return Ok(None);
        };
        let ids = plan.all_ids();
        let owner = format!(
            "{BLOB_PIN_OWNER_INBOX_PRESENTATION_PREFIX}{:032x}",
            rand::random::<u128>()
        );
        blobs
            .pin(&owner, &ids)
            .await
            .map_err(|err| plan.map_pin_error(err))?;
        Ok(Some(Self {
            blobs,
            owner,
            ids,
            armed: true,
        }))
    }

    pub(crate) async fn finish(mut self, accepted: bool) {
        if accepted {
            // Once the inbox accepts a message, cancellation or storage errors during promotion
            // must keep the short-lived hold intact until recovery rather than exposing blobs
            // to the sweeper. Every tape still independently pins before append.
            self.armed = false;
            if let Err(error) = self.blobs.pin(BLOB_PIN_OWNER_EVENTS, &self.ids).await {
                tracing::warn!(%error, "retaining inbox presentation pin until recovery");
                return;
            }
            // Permanent event pin is now durable; re-arm so cancellation during cleanup still
            // spawns a best-effort release of the short-lived owner.
            self.armed = true;
        }
        if let Err(error) = self.blobs.unpin(&self.owner, &self.ids).await {
            tracing::warn!(%error, "could not clear inbox presentation pin");
        }
        self.armed = false;
    }
}

impl Drop for InboxPresentation {
    fn drop(&mut self) {
        if !self.armed || self.ids.is_empty() {
            return;
        }
        self.armed = false;
        let blobs = Arc::clone(&self.blobs);
        let owner = std::mem::take(&mut self.owner);
        let ids = std::mem::take(&mut self.ids);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(error) = blobs.unpin(&owner, &ids).await {
                    tracing::warn!(%error, "could not clear dropped inbox presentation pin");
                }
            });
        }
    }
}
