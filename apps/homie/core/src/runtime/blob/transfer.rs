// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Original files become externally visible only after the last byte has been verified.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use proto::{BlobId, DEFAULT_MAX_BLOB_UPLOAD_BYTES, store::BlobMeta};
use sdk::GatewayError;
use tempfile::NamedTempFile;

use super::{
    filenames::split_filename_stem_ext, native_cache::NativeCache, parse_blob_id,
    sanitize_download_filename,
};
use crate::contract::{
    BlobDownloadInput, BlobDownloadOutput, BlobOpenNativeInput, BlobOpenNativeOutput,
    BlobReadTextInput, BlobReadTextOutput, DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES,
    MAX_BLOB_TEXT_PREVIEW_BYTES,
};
use crate::error::{HomieError, Result};
use crate::runtime::{ActiveSession, HomieRuntime};

const MAX_COLLISION_ATTEMPTS: u32 = 999;

impl HomieRuntime {
    /// Reads a bounded UTF-8 text slice of a server blob over the authenticated Blob Plane for
    /// in-app document/code/CSV preview, stripping an optional UTF-8 BOM (`\u{feff}`) and cleanly
    /// avoiding mid-codepoint truncation at the range boundary.
    pub async fn read_blob_text(&self, input: &BlobReadTextInput) -> Result<BlobReadTextOutput> {
        let blob_id = parse_blob_id(&input.blob_id)?;
        let cap = input
            .max_bytes
            .unwrap_or(DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES)
            .clamp(1, MAX_BLOB_TEXT_PREVIEW_BYTES);
        let session = self.blob_session(input.session.as_deref())?;
        let range = session
            .cancel
            .run_until_cancelled(session.client.blobs().download_range(&blob_id, 0, cap - 1))
            .await
            .ok_or(HomieError::NotConnected)?;
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        let (bytes, total_bytes) = match range {
            Ok(pair) => pair,
            Err(GatewayError::RangeNotSatisfiable { total_bytes: 0 }) => (Bytes::new(), 0),
            Err(err) => return Err(err.into()),
        };

        let fetched_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let truncated = total_bytes > fetched_len;
        let decode_slice = if truncated {
            trim_incomplete_utf8_tail(&bytes)
        } else {
            &bytes
        };
        let raw_text = String::from_utf8_lossy(decode_slice);
        let text = raw_text
            .strip_prefix('\u{feff}')
            .unwrap_or(raw_text.as_ref())
            .to_owned();

        Ok(BlobReadTextOutput {
            blob_id: blob_id.as_str().to_owned(),
            text,
            total_bytes,
            truncated,
        })
    }

    /// Publish once, without overwriting an existing file, even under concurrent downloads.
    pub async fn download_blob(&self, input: &BlobDownloadInput) -> Result<BlobDownloadOutput> {
        let session = self.blob_session(input.session.as_deref())?;
        let id = parse_blob_id(&input.blob_id)?;
        let directory = self.resolved_download_dir();
        let (temporary, meta) = receive_original(&session, id, directory.clone()).await?;
        let requested_name = sanitize_download_filename(
            input.suggested_name.as_deref().or(meta.name.as_deref()),
            input.mime.as_deref().or(Some(&meta.mime)),
        );
        let shared = Arc::clone(&self.shared);
        tokio::task::spawn_blocking(move || {
            let (stem, extension) = split_filename_stem_ext(&requested_name);
            let mut file = temporary;
            for attempt in 0..=MAX_COLLISION_ATTEMPTS {
                let file_name = if attempt == 0 {
                    requested_name.clone()
                } else {
                    format!("{stem} ({attempt}){}", extension.unwrap_or_default())
                };
                let target = directory.join(&file_name);
                if !shared.is_current_session(session.generation) {
                    return Err(HomieError::NotConnected);
                }
                match file.persist_noclobber(&target) {
                    Ok(_) => {
                        return Ok(BlobDownloadOutput {
                            saved_path: target.display().to_string(),
                            file_name,
                            byte_len: meta.size_bytes,
                        });
                    }
                    Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                        file = error.file;
                    }
                    Err(error) => return Err(error.error.into()),
                }
            }
            Err(HomieError::Store(
                "too many copies of the selected file".into(),
            ))
        })
        .await
        .map_err(worker_error)?
    }

    /// A local viewer cache hit still requires permission on the current machine and a
    /// matching digest. Other applications may have edited a previously opened file.
    pub async fn prepare_native_blob_file(
        &self,
        input: &BlobOpenNativeInput,
    ) -> Result<BlobOpenNativeOutput> {
        let session = self.blob_session(input.session.as_deref())?;
        let id = parse_blob_id(&input.blob_id)?;
        let root = self.shared.store.layout().blob_cache_dir().to_path_buf();
        let meta = session
            .cancel
            .run_until_cancelled(session.client.blobs().head(&id))
            .await
            .ok_or(HomieError::NotConnected)??;
        let requested_name = sanitize_download_filename(
            input.suggested_name.as_deref().or(meta.name.as_deref()),
            input.mime.as_deref().or(Some(&meta.mime)),
        );
        let path = NativeCache::file_path(&root, &id, &requested_name);
        let cached = {
            let root = root.clone();
            let path = path.clone();
            let id = id.clone();
            tokio::task::spawn_blocking(move || {
                NativeCache::lock(&root)?.verified_hit(&path, &id, meta.size_bytes)
            })
            .await
            .map_err(worker_error)??
        };
        let opened_path = path.display().to_string();
        if !cached {
            // The incoming file is outside every evictable bucket until verified.
            let (temporary, _) = receive_original(&session, id, root.clone()).await?;
            let shared = Arc::clone(&self.shared);
            let generation = session.generation;
            tokio::task::spawn_blocking(move || -> Result<()> {
                let cache = NativeCache::lock(&root)?;
                if !shared.is_current_session(generation) {
                    return Err(HomieError::NotConnected);
                }
                cache.publish(temporary, &path)?;
                Ok(())
            })
            .await
            .map_err(worker_error)??;
        }
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        Ok(BlobOpenNativeOutput { opened_path })
    }
}

// The caller owns the temporary file throughout the transfer. No network
// wait occupies a blocking thread. Cancelling or dropping the future discards it.
async fn receive_original(
    session: &ActiveSession,
    id: BlobId,
    directory: PathBuf,
) -> Result<(NamedTempFile, BlobMeta)> {
    session
        .cancel
        .run_until_cancelled(async {
            let temporary = tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(&directory)?;
                tempfile::Builder::new()
                    .prefix(".homie-")
                    .suffix(".part")
                    .tempfile_in(directory)
            })
            .await
            .map_err(worker_error)??;
            let mut writer = tokio::fs::File::from_std(temporary.as_file().try_clone()?);
            let meta = session
                .client
                .blobs()
                .download_to_writer(&id, DEFAULT_MAX_BLOB_UPLOAD_BYTES, &mut writer)
                .await?;
            writer.sync_all().await?;
            Ok((temporary, meta))
        })
        .await
        .ok_or(HomieError::NotConnected)?
}

fn worker_error(error: tokio::task::JoinError) -> HomieError {
    HomieError::Io(std::io::Error::other(error))
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    let min_idx = bytes.len().saturating_sub(4);
    let mut lead_idx = bytes.len() - 1;
    while lead_idx > min_idx && (bytes[lead_idx] & 0xC0) == 0x80 {
        lead_idx -= 1;
    }
    let lead = bytes[lead_idx];
    let expected_len = match lead {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return bytes,
    };
    if bytes.len() - lead_idx < expected_len {
        &bytes[..lead_idx]
    } else {
        bytes
    }
}
