// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Attachment sessions and staged uploads shared by chat, Bot and Pet composers.
//! Native files, transfer policy and local URLs each have their own module.

use proto::cancel::CancelToken;
use proto::control::BlobDisposition;
use proto::event::Part;
use proto::{BlobId, DEFAULT_MAX_BLOB_UPLOAD_BYTES};
use sdk::OMachineClient;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::contract::{
    AttachmentReference, BlobPresignInput, BlobPresignOutput, BlobStageUploadsInput,
    BlobUploadItem, BlobUploadStage, ChatPart, ConnectionState, HomieEvent,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::runtime::chat::detect_attachment_mime;
use crate::runtime::image_compress::is_compressible_raster_mime;

/// Default TTL (`240s`, within server `1..=300s` bounds) requested for `blob.presign`.
pub const DEFAULT_PRESIGN_TTL_SECS: u64 = 240;

pub(crate) const MAX_CONCURRENT_BLOB_UPLOADS: usize = 4;

const MAX_STAGED_BLOB_UPLOADS: usize = 128;

mod filenames;
mod native_cache;
mod previews;
mod protocol;
mod transfer;
mod upload;

use upload::spawn_staged_upload_worker;

pub use filenames::{
    is_macos_package_bundle, is_safe_native_open_extension, sanitize_download_filename,
};
pub use native_cache::prune_blob_cache_dir;
pub(super) use previews::SessionPreviews;
pub(super) use protocol::is_local_attachment_url;
pub use protocol::{
    ProtocolBlobResponse, ProtocolByteRangeOutcome, SessionBlobUrls, parse_protocol_blob_id,
    parse_protocol_byte_range, resolve_presigned_url,
};

/// Drop `WebView` handles when retaining message history across a manual reconnect.
pub(super) fn clear_local_attachment_urls(parts: &mut [ChatPart]) {
    for part in parts {
        if let ChatPart::Attachment { presigned_url, .. } = part
            && presigned_url
                .as_deref()
                .is_some_and(is_local_attachment_url)
        {
            *presigned_url = None;
        }
    }
}

#[derive(Debug)]
pub(crate) struct StagedBlobUpload {
    pub(crate) item: BlobUploadItem,
    // History selections have no filesystem authority and cannot enter the retry worker.
    pub(crate) canonical_path: Option<PathBuf>,
    pub(crate) session_gen: u64,
    pub(crate) presigned_expires_at_ms: Option<i64>,
    pub(crate) attempt_gen: u64,
    pub(crate) cancel: CancelToken,
}

/// Verified ready attachments resolved from staged `upload_ids` for zero-wait message dispatch.
#[derive(Debug, Default)]
pub(crate) struct ResolvedReadyUploads {
    /// Protocol `Part::Blob` references to transmit to `oms`.
    pub(crate) proto_parts: Vec<Part>,
    /// Optimistic UI `ChatPart::Attachment` items (with presigned URLs when available).
    pub(crate) ui_parts: Vec<ChatPart>,
    /// Newly minted `(blob_id, full_presigned_url, expires_at_ms)` tuples for local cache warming.
    pub(crate) presigned: Vec<(String, String, i64)>,
}

struct UploadWorkerJob {
    seq: u64,
    attempt_gen: u64,
    canonical_path: PathBuf,
    client: OMachineClient,
    session_gen: u64,
    session_cancel: CancelToken,
    cancel: CancelToken,
}

impl HomieRuntime {
    /// Blob reads are available to any paired peer with an active plane.
    /// The gateway verifies the individual grant for every network read.
    fn blob_session(&self, expected: Option<&str>) -> Result<super::ActiveSession> {
        let session = self.bound_session(expected)?;
        if session.planes.is_empty() {
            return Err(HomieError::InvalidArgument(
                "blob access unavailable".into(),
            ));
        }
        Ok(session)
    }

    /// Returns all currently tracked staged composer attachment uploads in insertion order.
    pub fn blob_upload_snapshot(&self) -> Vec<BlobUploadItem> {
        self.shared.read_state().blob_upload_snapshot()
    }

    /// Use the existing ready queue without downloading the file, trusting `WebView`
    /// metadata, or authorizing a path for any future upload attempt.
    pub async fn stage_history_attachment(
        &self,
        reference: &AttachmentReference,
    ) -> Result<BlobUploadItem> {
        let (session, event) = self.attachment_event(reference).await?;
        let Some(Part::Blob { id, mime, name }) = event
            .kind
            .message_parts()
            .get(reference.part_index as usize)
        else {
            return Err(HomieError::NotFound("conversation attachment".into()));
        };
        let meta = session
            .cancel
            .run_until_cancelled(session.client.blobs().head(id))
            .await
            .ok_or(HomieError::NotConnected)??;
        let seq = self.shared.next_upload_seq();
        let item = BlobUploadItem {
            upload_id: format!("upl_{seq}"),
            local_path: String::new(),
            name: name.clone().unwrap_or_default(),
            mime: mime.clone(),
            is_image: is_compressible_raster_mime(mime),
            stage: BlobUploadStage::Ready,
            progress: 1.0,
            original_bytes: meta.size_bytes,
            uploaded_bytes: Some(meta.size_bytes),
            blob_id: Some(id.to_string()),
            presigned_url: None,
            error: None,
        };
        let snapshot = {
            let mut state = self.shared.write_state();
            if !self.shared.is_current_session(session.generation)
                || state.connection != ConnectionState::Connected
            {
                return Err(HomieError::NotConnected);
            }
            if state.blob_uploads.len() >= MAX_STAGED_BLOB_UPLOADS {
                return Err(HomieError::InvalidArgument(
                    "remove an attachment before adding more files".into(),
                ));
            }
            state.blob_uploads.insert(
                seq,
                StagedBlobUpload {
                    item: item.clone(),
                    canonical_path: None,
                    session_gen: session.generation,
                    presigned_expires_at_ms: None,
                    attempt_gen: 1,
                    cancel: CancelToken::new(),
                },
            );
            state.blob_upload_snapshot()
        };
        self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        Ok(item)
    }

    /// Validates approved local paths, registers them immediately in `RuntimeState.blob_uploads`,
    /// emits `HomieEvent::BlobUploadsChanged`, and launches concurrent background image
    /// compression + streaming upload workers.
    pub async fn stage_blob_uploads(
        &self,
        input: &BlobStageUploadsInput,
    ) -> Result<Vec<BlobUploadItem>> {
        let validated = self.validate_approved_upload_paths(&input.paths).await?;
        if validated.is_empty() {
            return Ok(Vec::new());
        }

        let active_session = self
            .active_session()
            .ok()
            .filter(|_| self.shared.read_state().connection == ConnectionState::Connected);
        let prepared_entries = inspect_staged_files(validated, active_session.is_some()).await;

        let mut created_items = Vec::with_capacity(prepared_entries.len());
        let mut jobs = Vec::with_capacity(prepared_entries.len());
        let snapshot = {
            let mut guard = self.shared.write_state();
            let current_session_gen = self
                .shared
                .session_gen
                .load(std::sync::atomic::Ordering::Acquire);
            for inspected in prepared_entries {
                let seq = self.shared.next_upload_seq();
                let cancel = CancelToken::new();
                let (stage, error) = match inspected.immediate_error {
                    Some(msg) => (BlobUploadStage::Failed, Some(msg)),
                    None => (BlobUploadStage::Preparing, None),
                };
                let item = BlobUploadItem {
                    upload_id: format!("upl_{seq}"),
                    local_path: inspected.raw_path,
                    name: inspected.display_name,
                    mime: inspected.initial_mime,
                    is_image: inspected.is_image,
                    stage,
                    progress: 0.0,
                    original_bytes: inspected.original_bytes,
                    uploaded_bytes: None,
                    blob_id: None,
                    presigned_url: None,
                    error,
                };
                let session_gen = active_session
                    .as_ref()
                    .map_or(current_session_gen, |s| s.generation);
                if stage == BlobUploadStage::Preparing
                    && let Some(ref session) = active_session
                {
                    jobs.push(UploadWorkerJob {
                        seq,
                        attempt_gen: 1,
                        canonical_path: inspected.canonical.clone(),
                        client: session.client.clone(),
                        session_gen: session.generation,
                        session_cancel: session.cancel.clone(),
                        cancel: cancel.clone(),
                    });
                }
                created_items.push(item.clone());
                guard.blob_uploads.insert(
                    seq,
                    StagedBlobUpload {
                        item,
                        canonical_path: Some(inspected.canonical),
                        session_gen,
                        presigned_expires_at_ms: None,
                        attempt_gen: 1,
                        cancel,
                    },
                );
            }
            evict_excess_staged_uploads(&mut guard.blob_uploads, MAX_STAGED_BLOB_UPLOADS);
            guard.blob_upload_snapshot()
        };

        self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        for job in jobs {
            spawn_staged_upload_worker(Arc::clone(&self.shared), job);
        }
        Ok(created_items)
    }

    async fn validate_approved_upload_paths(
        &self,
        raw_paths: &[String],
    ) -> Result<Vec<(String, PathBuf)>> {
        let mut validated = Vec::with_capacity(raw_paths.len());
        for raw_path in raw_paths {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canonical = tokio::fs::canonicalize(Path::new(trimmed))
                .await
                .map_err(|_| {
                    HomieError::InvalidArgument(
                        "attachment file is unavailable or was not approved by user selection"
                            .to_owned(),
                    )
                })?;
            if !self.shared.is_attachment_path_approved(&canonical) {
                return Err(HomieError::InvalidArgument(
                    "attachment path was not approved via native file picker or drag-and-drop"
                        .to_owned(),
                ));
            }
            validated.push((trimmed.to_owned(), canonical));
        }
        Ok(validated)
    }

    /// Immediately cancels an in-flight or staged attachment upload and removes it from staging.
    pub fn cancel_blob_upload(&self, upload_id: &str) {
        let Some(seq) = parse_upload_seq(upload_id) else {
            return;
        };
        let removed_and_snap = {
            let mut guard = self.shared.write_state();
            guard
                .blob_uploads
                .remove(&seq)
                .map(|entry| (entry.cancel, guard.blob_upload_snapshot()))
        };
        if let Some((cancel, snapshot)) = removed_and_snap {
            cancel.cancel();
            self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        }
    }

    /// Retries a failed staged attachment upload in place, preserving its `upload_id` and order.
    pub fn retry_blob_upload(&self, upload_id: &str) -> Result<BlobUploadItem> {
        let seq = parse_upload_seq(upload_id).ok_or_else(|| {
            HomieError::InvalidArgument("invalid attachment upload ID".to_owned())
        })?;
        let active_session = self
            .active_session()
            .ok()
            .filter(|_| self.shared.read_state().connection == ConnectionState::Connected);

        let Some(session) = active_session else {
            let (item, snapshot) = {
                let mut guard = self.shared.write_state();
                let Some(entry) = guard.blob_uploads.get_mut(&seq) else {
                    return Err(HomieError::InvalidArgument(
                        "attachment upload was not found or already removed".to_owned(),
                    ));
                };
                entry.item.stage = BlobUploadStage::Failed;
                entry.item.progress = 0.0;
                entry.item.error = Some("当前未连接到 O-Machine，连接后可点击重试".to_owned());
                (entry.item.clone(), guard.blob_upload_snapshot())
            };
            self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
            return Ok(item);
        };

        let (item, snapshot, prev_cancel, job) = {
            let mut guard = self.shared.write_state();
            let Some(entry) = guard.blob_uploads.get_mut(&seq) else {
                return Err(HomieError::InvalidArgument(
                    "attachment upload was not found or already removed".to_owned(),
                ));
            };
            let canonical_path = entry.canonical_path.clone().ok_or_else(|| {
                HomieError::InvalidArgument(
                    "select this file from the conversation library again".into(),
                )
            })?;
            let old_cancel = std::mem::replace(&mut entry.cancel, CancelToken::new());
            entry.attempt_gen = entry.attempt_gen.saturating_add(1);
            entry.session_gen = session.generation;
            entry.presigned_expires_at_ms = None;
            entry.item.stage = BlobUploadStage::Preparing;
            entry.item.progress = 0.0;
            entry.item.uploaded_bytes = None;
            entry.item.blob_id = None;
            entry.item.presigned_url = None;
            entry.item.error = None;

            let job = UploadWorkerJob {
                seq,
                attempt_gen: entry.attempt_gen,
                canonical_path,
                client: session.client.clone(),
                session_gen: session.generation,
                session_cancel: session.cancel.clone(),
                cancel: entry.cancel.clone(),
            };
            let item = entry.item.clone();
            let snap = guard.blob_upload_snapshot();
            (item, snap, old_cancel, job)
        };

        prev_cancel.cancel();
        self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        spawn_staged_upload_worker(Arc::clone(&self.shared), job);
        Ok(item)
    }

    /// Mints (or returns a fresh cached) short-lived inline presigned download URL for any
    /// content-addressed `BlobId`, updating matching chat/Bot attachment caches in place.
    pub async fn presign_blob(&self, input: &BlobPresignInput) -> Result<BlobPresignOutput> {
        let session = self.active_session()?;
        let blob_id = parse_blob_id(&input.blob_id)?;
        let blob_id_str = blob_id.as_str();

        // Reject delayed WebView retries before consulting the new machine's cache or client.
        if let Some(handle) = &input.previous_local_handle
            && !session.blob_urls.issued_for(handle, &blob_id)
        {
            return Err(HomieError::InvalidArgument(
                "attachment handle does not belong to this session and blob".to_owned(),
            ));
        }
        if !input.force_refresh {
            let cached = {
                let guard = self.shared.read_state();
                if !self.shared.is_current_session(session.generation) {
                    return Err(HomieError::NotConnected);
                }
                guard.chat.cached_presigned_url(blob_id_str).or_else(|| {
                    guard
                        .bots
                        .active_open_thread()
                        .and_then(|thread| thread.cached_presigned_url(blob_id_str))
                })
            };
            if let Some((presigned_url, expires_at_ms)) = cached
                && session.blob_urls.can_reuse_url(&presigned_url, &blob_id)
            {
                return Ok(BlobPresignOutput {
                    blob_id: blob_id_str.to_owned(),
                    presigned_url,
                    expires_at_ms,
                });
            }
        }

        let receipt = session
            .client
            .blobs()
            .presign(
                &blob_id,
                Some(DEFAULT_PRESIGN_TTL_SECS),
                BlobDisposition::Inline,
            )
            .await?;
        let presigned_url = self.shared.attachment_url(session.generation, &receipt)?;

        {
            let mut guard = self.shared.write_state();
            if !self.shared.is_current_session(session.generation) {
                return Err(HomieError::NotConnected);
            }
            guard
                .chat
                .record_presigned_url(blob_id_str, &presigned_url, receipt.expires_at_ms);
            if let Some(thread) = guard.bots.active_open_thread_mut() {
                thread.record_presigned_url(blob_id_str, &presigned_url, receipt.expires_at_ms);
            }
        }

        Ok(BlobPresignOutput {
            blob_id: blob_id_str.to_owned(),
            presigned_url,
            expires_at_ms: receipt.expires_at_ms,
        })
    }

    /// Non-destructively validates that every `upload_id` exists in the active session and is in
    /// [`BlobUploadStage::Ready`], returning ready protocol and UI attachment parts.
    pub(crate) fn resolve_ready_uploads(
        &self,
        session_gen: u64,
        upload_ids: &[String],
    ) -> Result<ResolvedReadyUploads> {
        if upload_ids.is_empty() {
            return Ok(ResolvedReadyUploads::default());
        }
        let guard = self.shared.read_state();
        let mut out = ResolvedReadyUploads::default();
        for raw_id in upload_ids {
            let seq = parse_upload_seq(raw_id).ok_or_else(|| {
                HomieError::InvalidArgument(
                    "attachment upload ID is invalid or expired; please re-attach".to_owned(),
                )
            })?;
            let Some(entry) = guard.blob_uploads.get(&seq) else {
                return Err(HomieError::InvalidArgument(
                    "attachment upload is missing or expired; please re-attach".to_owned(),
                ));
            };
            if entry.session_gen != session_gen {
                return Err(HomieError::InvalidArgument(
                    "attachment belongs to a previous server session; please re-attach".to_owned(),
                ));
            }
            match entry.item.stage {
                BlobUploadStage::Preparing | BlobUploadStage::Uploading => {
                    return Err(HomieError::InvalidArgument(
                        "wait until all attachments finish uploading before sending".to_owned(),
                    ));
                }
                BlobUploadStage::Failed => {
                    return Err(HomieError::InvalidArgument(
                        "remove or retry failed attachments before sending".to_owned(),
                    ));
                }
                BlobUploadStage::Ready => {
                    let raw_blob_id = entry.item.blob_id.as_deref().ok_or_else(|| {
                        HomieError::InvalidArgument("ready attachment missing blob ID".to_owned())
                    })?;
                    let blob_id = parse_blob_id(raw_blob_id)?;
                    let name = Some(entry.item.name.clone()).filter(|s| !s.is_empty());
                    let now_ms = super::chat::now_epoch_ms();
                    let fresh_url = match (
                        entry.item.presigned_url.as_ref(),
                        entry.presigned_expires_at_ms,
                    ) {
                        (Some(url), Some(exp)) if exp > now_ms => {
                            out.presigned
                                .push((blob_id.as_str().to_owned(), url.clone(), exp));
                            Some(url.clone())
                        }
                        _ => None,
                    };
                    out.proto_parts.push(Part::Blob {
                        id: blob_id.clone(),
                        mime: entry.item.mime.clone(),
                        name: name.clone(),
                    });
                    out.ui_parts.push(ChatPart::Attachment {
                        blob_id: blob_id.as_str().to_owned(),
                        mime: entry.item.mime.clone(),
                        name,
                        presigned_url: fresh_url,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Removes successfully dispatched staged uploads from `RuntimeState.blob_uploads` and emits
    /// the updated snapshot.
    pub(crate) fn consume_ready_uploads(&self, upload_ids: &[String]) {
        if upload_ids.is_empty() {
            return;
        }
        let mut removed_cancels = Vec::new();
        let maybe_snapshot = {
            let mut guard = self.shared.write_state();
            let mut changed = false;
            for raw_id in upload_ids {
                if let Some(seq) = parse_upload_seq(raw_id)
                    && let Some(entry) = guard.blob_uploads.remove(&seq)
                {
                    removed_cancels.push(entry.cancel);
                    changed = true;
                }
            }
            changed.then(|| guard.blob_upload_snapshot())
        };
        for cancel in removed_cancels {
            cancel.cancel();
        }
        if let Some(snapshot) = maybe_snapshot {
            self.shared.emit(HomieEvent::BlobUploadsChanged(snapshot));
        }
    }
}

struct InspectedStagedFile {
    raw_path: String,
    canonical: PathBuf,
    display_name: String,
    initial_mime: String,
    is_image: bool,
    original_bytes: u64,
    immediate_error: Option<String>,
}

async fn inspect_staged_files(
    validated: Vec<(String, PathBuf)>,
    connected: bool,
) -> Vec<InspectedStagedFile> {
    let max_bytes = DEFAULT_MAX_BLOB_UPLOAD_BYTES;
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut out = Vec::with_capacity(validated.len());
    for (raw_path, canonical) in validated {
        let meta = tokio::fs::metadata(&canonical).await.ok();
        let is_file = meta.as_ref().is_some_and(std::fs::Metadata::is_file);
        let original_bytes = meta.as_ref().map_or(0, std::fs::Metadata::len);
        let display_name = canonical
            .file_name()
            .and_then(|s| s.to_str())
            .map_or_else(|| "attachment".to_owned(), str::to_owned);
        let initial_mime = detect_attachment_mime(&canonical, &[]);
        let is_image = is_compressible_raster_mime(&initial_mime);
        let immediate_error = if !is_file {
            Some("仅支持上传常规文件".to_owned())
        } else if original_bytes > max_bytes_u64 {
            Some(format!("附件超过 {} MiB 上限", max_bytes / (1024 * 1024)))
        } else if !connected {
            Some("当前未连接到 O-Machine，连接后可点击重试".to_owned())
        } else {
            None
        };
        out.push(InspectedStagedFile {
            raw_path,
            canonical,
            display_name,
            initial_mime,
            is_image,
            original_bytes,
            immediate_error,
        });
    }
    out
}

fn parse_upload_seq(upload_id: &str) -> Option<u64> {
    upload_id.trim().strip_prefix("upl_")?.parse::<u64>().ok()
}

fn evict_excess_staged_uploads(
    uploads: &mut std::collections::BTreeMap<u64, StagedBlobUpload>,
    max_entries: usize,
) {
    while uploads.len() > max_entries {
        let victim = uploads
            .iter()
            .find(|(_, entry)| {
                matches!(
                    entry.item.stage,
                    BlobUploadStage::Ready | BlobUploadStage::Failed
                )
            })
            .map(|(seq, _)| *seq)
            .or_else(|| uploads.keys().next().copied());
        let Some(seq) = victim else {
            break;
        };
        if let Some(removed) = uploads.remove(&seq) {
            removed.cancel.cancel();
        }
    }
}

fn parse_blob_id(raw: &str) -> Result<BlobId> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.'))
    {
        return Err(HomieError::InvalidArgument(format!(
            "invalid blob_id '{raw}'"
        )));
    }
    BlobId::new(trimmed).map_err(|err| HomieError::InvalidArgument(err.to_string()))
}
