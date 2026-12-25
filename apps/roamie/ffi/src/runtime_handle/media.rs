// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keep signed addresses out of records. The native renderer and file consumer
//! explicitly cancel long waits, including on hosts that keep polling cancelled tasks.

use super::{RoamieRuntimeHandle, SessionHandle};
use crate::{
    BridgeError,
    callbacks::{MediaReader, MediaWriter},
    executor::execute,
    types::BlobDisposition,
};
use o_machine_roamie_core::{
    RoamieError,
    runtime::{MediaChunk, MediaUpload, RuntimeError, RuntimeResult},
    storage::StorageError,
};
use std::{io, sync::Arc};
use tokio::sync::Semaphore;

mod link;
pub use link::*;

#[derive(uniffi::Object)]
pub struct MediaCancellation {
    token: proto::CancelToken,
}

#[uniffi::export]
impl MediaCancellation {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            token: proto::CancelToken::new(),
        })
    }

    pub fn cancel(&self) {
        self.token.cancel();
    }
}

impl MediaCancellation {
    pub(super) async fn run<T>(
        &self,
        task: impl Future<Output = RuntimeResult<T>>,
    ) -> RuntimeResult<T> {
        self.token
            .run_until_cancelled(task)
            .await
            .ok_or(RoamieError::OperationCancelled)?
    }
}

/// A reader can outlive the caller while one native read completes. Avoid issuing
/// more reads after cancellation and keep every foreign buffer bounded.
pub(super) struct NativeReader {
    reader: Box<dyn MediaReader>,
    cancelled: proto::CancelToken,
    scope_ended: Option<Arc<proto::CancelToken>>,
}

impl NativeReader {
    pub(super) fn for_upload(
        mime: String,
        name: Option<String>,
        size_bytes: u64,
        reader: Box<dyn MediaReader>,
        cancellation: &MediaCancellation,
        scope_ended: Option<Arc<proto::CancelToken>>,
    ) -> RuntimeResult<(MediaUpload, proto::CancelGuard)> {
        let size = usize::try_from(size_bytes).map_err(|_| StorageError::MediaTooLarge)?;
        let cancelled = cancellation.token.child();
        let stop_reading = cancelled.drop_guard();
        let source = Self {
            reader,
            cancelled,
            scope_ended,
        };
        Ok((
            MediaUpload::from_reader(mime, name, size, source),
            stop_reading,
        ))
    }
}

impl io::Read for NativeReader {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        const MAX_READ: u32 = 256 * 1024;
        if destination.is_empty() {
            return Ok(0);
        }
        if self.cancelled.is_cancelled()
            || self
                .scope_ended
                .as_ref()
                .is_some_and(|scope| scope.is_cancelled())
        {
            return Err(io::Error::other("media read cancelled"));
        }
        let limit = u32::try_from(destination.len())
            .unwrap_or(MAX_READ)
            .min(MAX_READ);
        let data = self.reader.read(limit).map_err(io::Error::other)?;
        if data.len() > limit as usize {
            return Err(io::Error::other(
                "native reader exceeded the requested size",
            ));
        }
        destination[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }
}

// The runtime lends each range until this callback returns. UniFFI transfers
// ownership of one bounded buffer. No subsequent range can overtake a write.
fn write_range(
    writer: &dyn MediaWriter,
    chunk: &MediaChunk<'_>,
    stopped: &proto::CancelToken,
) -> io::Result<()> {
    tokio::task::block_in_place(|| {
        let bytes = chunk.bytes.to_vec();
        if stopped.is_cancelled() {
            return Err(io::Error::other("media write cancelled"));
        }
        writer
            .write(chunk.offset as u64, chunk.total_bytes as u64, bytes)
            .map_err(io::Error::other)
    })
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    pub async fn media_cache_bytes(&self, instance: String) -> Result<u64, BridgeError> {
        Ok(self.runtime.media_cache_bytes(instance).await?)
    }

    pub async fn clear_media_cache(&self, instance: String) -> Result<(), BridgeError> {
        self.runtime.clear_media_cache(instance).await?;
        Ok(())
    }
}

#[uniffi::export]
impl SessionHandle {
    pub async fn cached_photo_thumbnail(
        &self,
        blob_id: String,
    ) -> Result<Option<Vec<u8>>, BridgeError> {
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        execute(async move { session.cached_photo_thumbnail(id).await }).await
    }

    pub async fn visible_photo_thumbnail(
        &self,
        blob_id: String,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<Option<Vec<u8>>, BridgeError> {
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        execute(async move { cancellation.run(session.visible_photo_thumbnail(id)).await }).await
    }

    pub async fn derived_photo_thumbnail(
        &self,
        blob_id: String,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<Option<Vec<u8>>, BridgeError> {
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        execute(async move { cancellation.run(session.derived_photo_thumbnail(id)).await }).await
    }

    pub async fn viewer_photo_preview(
        &self,
        blob_id: String,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<Option<Vec<u8>>, BridgeError> {
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        execute(async move { cancellation.run(session.viewer_photo_preview(id)).await }).await
    }

    pub async fn media(
        &self,
        blob_id: String,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<Vec<u8>, BridgeError> {
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        execute(async move { cancellation.run(session.media(id)).await }).await
    }

    pub async fn stream_media(
        &self,
        blob_id: String,
        writer: Box<dyn MediaWriter>,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<(), BridgeError> {
        self.write_media(blob_id, writer, cancellation, TransferPolicy::NetworkOnly)
            .await
    }

    pub async fn stream_viewer_original(
        &self,
        blob_id: String,
        writer: Box<dyn MediaWriter>,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<(), BridgeError> {
        self.write_media(
            blob_id,
            writer,
            cancellation,
            TransferPolicy::CacheSmallFiles,
        )
        .await
    }

    pub async fn clear_media_cache(&self) -> Result<u64, BridgeError> {
        Ok(self.session.clear_media_cache().await? as u64)
    }

    pub async fn media_link(
        &self,
        blob_id: String,
        disposition: BlobDisposition,
        lifetime_secs: Option<u64>,
    ) -> Result<Arc<MediaLink>, BridgeError> {
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        let link = execute(async move {
            session
                .media_link(id, disposition.into(), lifetime_secs)
                .await
        })
        .await?;
        Ok(MediaLink::new(link))
    }
}

enum TransferPolicy {
    NetworkOnly,
    CacheSmallFiles,
}

impl SessionHandle {
    async fn write_media(
        &self,
        blob_id: String,
        writer: Box<dyn MediaWriter>,
        cancellation: Arc<MediaCancellation>,
        policy: TransferPolicy,
    ) -> Result<(), BridgeError> {
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        // Poll cancellation outside the download task. A synchronous foreign
        // write cannot yield, even when Tokio makes its worker available.
        let stopped = cancellation.token.child();
        let _stop_on_drop = stopped.drop_guard();
        let download = execute(async move {
            // Keep the slot until the last callback exits, even across session
            // changes. Never queue another range behind a blocked native write.
            static NATIVE_WRITER_SLOTS: Semaphore = Semaphore::const_new(4);
            let _slot = NATIVE_WRITER_SLOTS
                .try_acquire()
                .map_err(|_| RuntimeError::AtCapacity)?;
            let write = |chunk: MediaChunk<'_>| write_range(writer.as_ref(), &chunk, &stopped);
            let transfer = async {
                match policy {
                    TransferPolicy::NetworkOnly => session.stream_media(&id, write).await,
                    TransferPolicy::CacheSmallFiles => {
                        session.stream_viewer_original(id, write).await
                    }
                }
            };
            stopped
                .run_until_cancelled(transfer)
                .await
                .ok_or(RoamieError::OperationCancelled)?
        });
        tokio::select! {
            biased;
            () = cancellation.token.cancelled() => Err(RoamieError::OperationCancelled.into()),
            result = download => result,
        }
    }
}
