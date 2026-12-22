// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A renewal can hold the URL cursor for most of a ticket's lifetime.
//! Only the renderer sees the URL. Publish non-secret display data separately.

use super::MediaCancellation;
use crate::{
    BridgeError,
    executor::{Cursor, execute},
};
use o_machine_roamie_core::{
    RoamieError,
    runtime::{self, RuntimeResult},
};
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Clone, uniffi::Object)]
pub struct MediaLink {
    cursor: Arc<Cursor<runtime::MediaLink>>,
    published: Arc<Mutex<Option<PublishedMetadata>>>,
}

#[derive(uniffi::Record, Debug, PartialEq, Eq)]
pub struct MediaLinkMetadata {
    pub expires_at_ms: i64,
    /// Local sequence of successful resolutions, including reuse of a URL.
    pub revision: String,
}

#[derive(Clone, Copy)]
struct PublishedMetadata {
    expires_at_ms: i64,
    revision: u64,
}

enum Resolution {
    Current,
    Renew,
    Refresh,
}

impl MediaLink {
    pub(super) fn new(link: runtime::MediaLink) -> Arc<Self> {
        let initial = PublishedMetadata {
            expires_at_ms: link.expires_at_ms(),
            revision: 0,
        };
        Arc::new(Self {
            cursor: Cursor::new(link),
            published: Arc::new(Mutex::new(Some(initial))),
        })
    }

    fn published_metadata(&self) -> RuntimeResult<PublishedMetadata> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ok_or_else(|| RoamieError::OperationCancelled.into())
    }

    async fn resolve(&self, request: Resolution) -> RuntimeResult<String> {
        self.cursor
            .read(async |link| {
                let revision = self
                    .published_metadata()?
                    .revision
                    .checked_add(1)
                    .ok_or(RoamieError::CounterExhausted)?;
                let url = match request {
                    Resolution::Current => link.current_url().await?,
                    Resolution::Renew => link.renewed_url().await?,
                    Resolution::Refresh => link.refresh().await?,
                }
                .to_owned();

                // Publish before releasing this generation's exclusive URL cursor.
                // A concurrent cancel removes the slot permanently.
                let mut slot = self
                    .published
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *slot.as_mut().ok_or(RoamieError::OperationCancelled)? = PublishedMetadata {
                    expires_at_ms: link.expires_at_ms(),
                    revision,
                };
                Ok(url)
            })
            .await
    }
}

#[uniffi::export]
impl MediaLink {
    pub fn metadata(&self) -> Result<MediaLinkMetadata, BridgeError> {
        let published = self.published_metadata()?;
        Ok(MediaLinkMetadata {
            expires_at_ms: published.expires_at_ms,
            revision: published.revision.to_string(),
        })
    }

    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "Preserve the async UniFFI getter for existing hosts. New callers can use synchronous metadata."
    )]
    pub async fn expires_at_ms(&self) -> Result<i64, BridgeError> {
        Ok(self.published_metadata()?.expires_at_ms)
    }

    pub async fn current_url(&self) -> Result<String, BridgeError> {
        let link = self.clone();
        execute(async move { link.resolve(Resolution::Current).await }).await
    }

    pub async fn renewed_url(
        &self,
        cancellation: Arc<MediaCancellation>,
    ) -> Result<String, BridgeError> {
        let link = self.clone();
        execute(async move {
            cancellation
                .run(Box::pin(link.resolve(Resolution::Renew)))
                .await
        })
        .await
    }

    pub async fn refresh(&self) -> Result<String, BridgeError> {
        let link = self.clone();
        execute(async move { link.resolve(Resolution::Refresh).await }).await
    }

    pub fn cancel(&self) {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.cursor.cancel();
    }
}
