// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Original files become externally visible only after the last byte has been verified.

use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use proto::{BlobId, DEFAULT_MAX_BLOB_UPLOAD_BYTES, store::BlobMeta};
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;

use super::{
    MAX_BLOB_CACHE_BUCKETS, MAX_BLOB_CACHE_BYTES, MAX_COLLISION_ATTEMPTS, blob_cache_key,
    parse_blob_id, prune_blob_cache_dir, sanitize_download_filename, split_filename_stem_ext,
};
use crate::contract::{
    BlobDownloadInput, BlobDownloadOutput, BlobOpenNativeInput, BlobOpenNativeOutput,
};
use crate::error::{HomieError, Result};
use crate::runtime::{ActiveSession, HomieRuntime};

impl HomieRuntime {
    /// Publish once, without overwriting an existing file, even under concurrent downloads.
    pub async fn download_blob(&self, input: &BlobDownloadInput) -> Result<BlobDownloadOutput> {
        let session = self.attachment_session(input.session.as_deref())?;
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
        let session = self.attachment_session(input.session.as_deref())?;
        let id = parse_blob_id(&input.blob_id)?;
        let root = self.shared.store.layout().blob_cache_dir().to_path_buf();
        let bucket = root.join(blob_cache_key(&id));
        let meta = session
            .cancel
            .run_until_cancelled(session.client.blobs().head(&id))
            .await
            .ok_or(HomieError::NotConnected)??;
        let requested_name = sanitize_download_filename(
            input.suggested_name.as_deref().or(meta.name.as_deref()),
            input.mime.as_deref().or(Some(&meta.mime)),
        );
        let path = bucket.join(requested_name);
        let cached = {
            let path = path.clone();
            let id = id.clone();
            tokio::task::spawn_blocking(move || verified_file(&path, &id, meta.size_bytes))
                .await
                .map_err(worker_error)?
        };
        let opened_path = path.display().to_string();
        if !cached {
            let (temporary, _) = receive_original(&session, id, bucket).await?;
            let shared = Arc::clone(&self.shared);
            let generation = session.generation;
            tokio::task::spawn_blocking(move || -> Result<()> {
                if !shared.is_current_session(generation) {
                    return Err(HomieError::NotConnected);
                }
                temporary.persist(path).map_err(|err| err.error)?;
                prune_blob_cache_dir(&root, MAX_BLOB_CACHE_BYTES, MAX_BLOB_CACHE_BUCKETS);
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

// The SDK's sink is synchronous. Keep slow storage and fsync off the async executor.
// The worker owns the temporary file, so a dropped caller can never publish it.
async fn receive_original(
    session: &ActiveSession,
    id: BlobId,
    directory: PathBuf,
) -> Result<(NamedTempFile, BlobMeta)> {
    let client = session.client.clone();
    let cancel = session.cancel.clone();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&directory)?;
        let mut file = tempfile::Builder::new()
            .prefix(".homie-")
            .suffix(".part")
            .tempfile_in(directory)?;
        let blobs = client.blobs();
        let transfer = blobs.download_to(&id, DEFAULT_MAX_BLOB_UPLOAD_BYTES, |chunk| {
            file.write_all(chunk.bytes)
        });
        let meta = runtime
            .block_on(cancel.run_until_cancelled(transfer))
            .ok_or(HomieError::NotConnected)??;
        file.as_file().sync_all()?;
        Ok((file, meta))
    })
    .await
    .map_err(worker_error)?
}

fn verified_file(path: &Path, expected: &BlobId, length: u64) -> bool {
    if length > DEFAULT_MAX_BLOB_UPLOAD_BYTES as u64
        || !std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.file_type().is_file() && m.len() == length)
    {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = file.take(length + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return BlobId::from_sha256(hash.finalize().into()) == *expected,
            Ok(bytes) => hash.update(&buffer[..bytes]),
            Err(_) => return false,
        }
    }
}

fn worker_error(error: tokio::task::JoinError) -> HomieError {
    HomieError::Io(std::io::Error::other(error))
}
