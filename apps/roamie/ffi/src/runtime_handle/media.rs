// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keep signed addresses out of records. The native renderer and file consumer
//! explicitly cancel long waits, including on hosts that keep polling cancelled tasks.

use super::SessionHandle;
use crate::{
    BridgeError,
    callbacks::{MediaReader, MediaWriter},
    executor::{Cursor, execute},
    types::BlobDisposition,
};
use o_machine_roamie_core::{
    RoamieError,
    runtime::{self, RuntimeResult},
};
use std::{io, sync::Arc};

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
}

impl NativeReader {
    pub(super) fn scoped(
        reader: Box<dyn MediaReader>,
        cancellation: &MediaCancellation,
    ) -> (Self, proto::CancelGuard) {
        let cancelled = cancellation.token.child();
        let stop_reading = cancelled.drop_guard();
        (Self { reader, cancelled }, stop_reading)
    }
}

impl io::Read for NativeReader {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        const MAX_READ: u32 = 256 * 1024;
        if destination.is_empty() {
            return Ok(0);
        }
        if self.cancelled.is_cancelled() {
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

#[uniffi::export]
impl SessionHandle {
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
        let session = self.session.clone();
        let id = blob_id.try_into()?;
        execute(async move {
            cancellation
                .run(session.stream_media(&id, |chunk| {
                    tokio::task::block_in_place(|| {
                        writer
                            .write(
                                chunk.offset as u64,
                                chunk.total_bytes as u64,
                                chunk.bytes.to_vec(),
                            )
                            .map_err(io::Error::other)
                    })
                }))
                .await
        })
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
        Ok(Arc::new(MediaLink {
            cursor: Cursor::new(link),
        }))
    }
}

#[derive(uniffi::Object)]
pub struct MediaLink {
    cursor: Arc<Cursor<runtime::MediaLink>>,
}

#[uniffi::export]
impl MediaLink {
    pub async fn expires_at_ms(&self) -> Result<i64, BridgeError> {
        Ok(self
            .cursor
            .read(async |link| Ok(link.expires_at_ms()))
            .await?)
    }

    pub async fn current_url(&self) -> Result<String, BridgeError> {
        let cursor = self.cursor.clone();
        execute(async move {
            cursor
                .read(async |link| Ok(link.current_url().await?.to_owned()))
                .await
        })
        .await
    }

    pub async fn renewed_url(
        &self,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<String, BridgeError> {
        let cursor = self.cursor.clone();
        execute(async move {
            cancellation
                .run(cursor.read(async |link| Ok(link.renewed_url().await?.to_owned())))
                .await
        })
        .await
    }

    pub async fn refresh(&self) -> Result<String, BridgeError> {
        let cursor = self.cursor.clone();
        execute(async move {
            cursor
                .read(async |link| Ok(link.refresh().await?.to_owned()))
                .await
        })
        .await
    }

    pub fn cancel(&self) {
        self.cursor.cancel();
    }
}
