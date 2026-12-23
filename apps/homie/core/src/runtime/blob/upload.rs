// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Run one attempt for a previously approved upload. Queue ownership and
//! retry identity remain in the session.

use bytes::Bytes;
use proto::{DEFAULT_MAX_BLOB_UPLOAD_BYTES, control::BlobDisposition, event::BlobData};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt as _;

use super::{DEFAULT_PRESIGN_TTL_SECS, StagedBlobUpload, UploadWorkerJob};
use crate::contract::{BlobUploadStage, HomieEvent};
use crate::runtime::{
    RuntimeState, SharedRuntime,
    chat::detect_attachment_mime,
    image_compress::{is_compressible_raster_mime, optimize_image_for_upload},
};

const PROGRESS_EMIT_MIN_INTERVAL: Duration = Duration::from_millis(50);
const PROGRESS_EMIT_MIN_DELTA: f32 = 0.03;
const STREAM_PROGRESS_CEILING: f32 = 0.92;
const PRESIGN_PROGRESS_MARK: f32 = 0.95;

pub(super) fn spawn_staged_upload_worker(shared: Arc<SharedRuntime>, job: UploadWorkerJob) {
    tokio::spawn(async move {
        let permit = tokio::select! {
            () = job.cancel.cancelled() => return,
            () = job.session_cancel.cancelled() => return,
            res = Arc::clone(&shared.blob_upload_sem).acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => return,
            },
        };
        let _permit = permit;
        run_staged_upload_pipeline(shared, job).await;
    });
}

async fn run_staged_upload_pipeline(shared: Arc<SharedRuntime>, job: UploadWorkerJob) {
    if is_job_stale(&shared, &job) {
        return;
    }

    let max_bytes = DEFAULT_MAX_BLOB_UPLOAD_BYTES;
    let max_bytes_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let prepared =
        match prepare_local_file(&job.canonical_path, max_bytes, max_bytes_u64, &job).await {
            Ok(Some(payload)) if !is_job_stale(&shared, &job) => payload,
            Ok(_) => return,
            Err(err) => {
                if !is_job_stale(&shared, &job) {
                    mark_upload_failed(&shared, &job, err);
                }
                return;
            }
        };

    let upload_byte_len = u64::try_from(prepared.bytes.len()).unwrap_or(u64::MAX);
    let prepared_mime = prepared.mime.clone();
    let prepared_name = prepared.name.clone();
    update_upload_if_current(&shared, &job, |entry| {
        entry.item.stage = BlobUploadStage::Uploading;
        entry.item.progress = 0.0;
        entry.item.mime.clone_from(&prepared_mime);
        if let Some(ref next_name) = prepared_name {
            entry.item.name.clone_from(next_name);
        }
        entry.item.uploaded_bytes = Some(upload_byte_len);
        entry.item.error = None;
    });

    let Some(receipt) = stream_upload_payload(&shared, &job, prepared).await else {
        return;
    };
    finalize_staged_upload(&shared, &job, receipt).await;
}

async fn stream_upload_payload(
    shared: &Arc<SharedRuntime>,
    job: &UploadWorkerJob,
    prepared: crate::runtime::image_compress::PreparedBlobPayload,
) -> Option<sdk::BlobUploadReceipt> {
    let throttle = Arc::new(Mutex::new((
        Instant::now()
            .checked_sub(PROGRESS_EMIT_MIN_INTERVAL)
            .unwrap_or_else(Instant::now),
        -1.0_f32,
    )));
    let cb_shared = Arc::clone(shared);
    let cb_seq = job.seq;
    let cb_attempt = job.attempt_gen;
    let cb_session = job.session_gen;
    let cb_cancel = job.cancel.clone();
    let cb_session_cancel = job.session_cancel.clone();

    let blobs = job.client.blobs();
    let upload_fut = blobs.upload_with_progress(
        BlobData::new(prepared.mime, prepared.name, prepared.bytes),
        move |sent, total| {
            if cb_cancel.is_cancelled()
                || cb_session_cancel.is_cancelled()
                || !cb_shared.is_current_session(cb_session)
            {
                return;
            }
            let mapped = compute_stream_progress(sent, total);
            let should_emit = {
                let mut state = throttle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let now = Instant::now();
                if sent == total
                    || state.1 < 0.0
                    || (mapped - state.1) >= PROGRESS_EMIT_MIN_DELTA
                    || now.duration_since(state.0) >= PROGRESS_EMIT_MIN_INTERVAL
                {
                    *state = (now, mapped);
                    true
                } else {
                    false
                }
            };
            if should_emit {
                let snapshot = {
                    let mut guard = cb_shared.write_state();
                    if let Some(entry) = guard.blob_uploads.get_mut(&cb_seq)
                        && entry.attempt_gen == cb_attempt
                        && entry.item.stage == BlobUploadStage::Uploading
                    {
                        entry.item.progress = mapped.max(entry.item.progress);
                        Some(guard.blob_upload_snapshot())
                    } else {
                        None
                    }
                };
                if let Some(snap) = snapshot {
                    cb_shared.emit(HomieEvent::BlobUploadsChanged(snap));
                }
            }
        },
    );

    let outcome = tokio::select! {
        () = job.cancel.cancelled() => return None,
        () = job.session_cancel.cancelled() => return None,
        res = upload_fut => res,
    };
    if is_job_stale(shared, job) {
        return None;
    }
    match outcome {
        Ok(receipt) => Some(receipt),
        Err(err) => {
            mark_upload_failed(shared, job, err.to_string());
            None
        }
    }
}

async fn finalize_staged_upload(
    shared: &Arc<SharedRuntime>,
    job: &UploadWorkerJob,
    receipt: sdk::BlobUploadReceipt,
) {
    update_upload_if_current(shared, job, |entry| {
        entry.item.progress = PRESIGN_PROGRESS_MARK;
    });

    let blobs = job.client.blobs();
    let presign_fut = blobs.presign(
        &receipt.id,
        Some(DEFAULT_PRESIGN_TTL_SECS),
        BlobDisposition::Inline,
    );
    let presigned = tokio::select! {
        () = job.cancel.cancelled() => return,
        () = job.session_cancel.cancelled() => return,
        res = presign_fut => match res {
            Ok(ticket) => shared.attachment_url(job.session_gen, &ticket).ok()
                .map(|url| (url, ticket.expires_at_ms)),
            Err(err) => {
                tracing::debug!(error = %err, blob_id = %receipt.id, "staged upload presign skipped");
                None
            }
        },
    };
    if is_job_stale(shared, job) {
        return;
    }

    update_upload_if_current(shared, job, |entry| {
        entry.item.stage = BlobUploadStage::Ready;
        entry.item.progress = 1.0;
        entry.item.blob_id = Some(receipt.id.as_str().to_owned());
        entry.item.mime.clone_from(&receipt.mime);
        if let Some(ref receipt_name) = receipt.name {
            entry.item.name.clone_from(receipt_name);
        }
        entry.item.uploaded_bytes = Some(receipt.size_bytes);
        if let Some((ref url, exp)) = presigned {
            entry.item.presigned_url = Some(url.clone());
            entry.presigned_expires_at_ms = Some(exp);
        }
        entry.item.error = None;
    });
}

fn compute_stream_progress(sent: u64, total: u64) -> f32 {
    if total == 0 {
        return STREAM_PROGRESS_CEILING;
    }
    let permille = u128::from(sent.min(total))
        .saturating_mul(1_000)
        .checked_div(u128::from(total))
        .unwrap_or(1_000);
    let clamped = u16::try_from(permille).unwrap_or(1_000).min(1_000);
    (f32::from(clamped) / 1_000.0) * STREAM_PROGRESS_CEILING
}

async fn prepare_local_file(
    canonical_path: &Path,
    max_bytes: usize,
    max_bytes_u64: u64,
    job: &UploadWorkerJob,
) -> std::result::Result<Option<crate::runtime::image_compress::PreparedBlobPayload>, String> {
    let meta = tokio::fs::symlink_metadata(canonical_path)
        .await
        .map_err(|err| format!("无法读取文件：{err}"))?;
    if !meta.file_type().is_file() {
        return Err("仅支持上传常规文件".to_owned());
    }
    if meta.len() > max_bytes_u64 {
        return Err(format!("附件超过 {} MiB 上限", max_bytes / (1024 * 1024)));
    }

    let read_fut = async {
        let file = tokio::fs::File::open(canonical_path)
            .await
            .map_err(|err| format!("无法打开文件：{err}"))?;
        let mut raw_bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.take(max_bytes_u64.saturating_add(1))
            .read_to_end(&mut raw_bytes)
            .await
            .map_err(|err| format!("读取文件失败：{err}"))?;
        if raw_bytes.len() > max_bytes {
            return Err(format!("附件超过 {} MiB 上限", max_bytes / (1024 * 1024)));
        }
        Ok(raw_bytes)
    };
    let raw_bytes = tokio::select! {
        () = job.cancel.cancelled() => return Ok(None),
        () = job.session_cancel.cancelled() => return Ok(None),
        res = read_fut => res?,
    };

    let detected_mime = detect_attachment_mime(canonical_path, &raw_bytes);
    let file_name = canonical_path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned);

    let bytes = Bytes::from(raw_bytes);
    if !is_compressible_raster_mime(&detected_mime) {
        return Ok(Some(crate::runtime::image_compress::PreparedBlobPayload {
            bytes,
            mime: detected_mime,
            name: file_name,
            compressed: false,
        }));
    }

    let compress_task = tokio::task::spawn_blocking(move || {
        optimize_image_for_upload(bytes, &detected_mime, file_name)
    });
    tokio::select! {
        () = job.cancel.cancelled() => Ok(None),
        () = job.session_cancel.cancelled() => Ok(None),
        res = compress_task => res
            .map(Some)
            .map_err(|err| format!("图片压缩任务异常：{err}")),
    }
}

fn is_job_stale(shared: &SharedRuntime, job: &UploadWorkerJob) -> bool {
    if job.cancel.is_cancelled()
        || job.session_cancel.is_cancelled()
        || !shared.is_current_session(job.session_gen)
    {
        return true;
    }
    let guard = shared.read_state();
    !is_current_attempt(&guard, job.seq, job.attempt_gen)
}

fn is_current_attempt(state: &RuntimeState, seq: u64, attempt_gen: u64) -> bool {
    state
        .blob_uploads
        .get(&seq)
        .is_some_and(|entry| entry.attempt_gen == attempt_gen)
}

fn update_upload_if_current(
    shared: &SharedRuntime,
    job: &UploadWorkerJob,
    mutate: impl FnOnce(&mut StagedBlobUpload),
) {
    let snapshot = {
        let mut guard = shared.write_state();
        if let Some(entry) = guard.blob_uploads.get_mut(&job.seq)
            && entry.attempt_gen == job.attempt_gen
        {
            mutate(entry);
            Some(guard.blob_upload_snapshot())
        } else {
            None
        }
    };
    if let Some(snap) = snapshot {
        shared.emit(HomieEvent::BlobUploadsChanged(snap));
    }
}

fn mark_upload_failed(shared: &SharedRuntime, job: &UploadWorkerJob, message: String) {
    update_upload_if_current(shared, job, |entry| {
        entry.item.stage = BlobUploadStage::Failed;
        entry.item.progress = 0.0;
        entry.item.error = Some(message);
    });
}
