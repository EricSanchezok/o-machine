// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session owns preview bytes. Neither the `WebView` cache nor a subsequent
//! pairing can inherit them. Errors and cancelled reads remain retryable.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use proto::{BlobId, event::BlobData};
use sdk::{BlobPreview, GatewayError, OMachineClient};
use tokio::sync::{OnceCell, Semaphore};

const MAX_CACHED_PHOTOS: usize = 128;
const MAX_ENCODED_BYTES: usize = 24 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(120);

pub(in crate::runtime) struct SessionPreviews {
    photos: Mutex<HashMap<BlobId, Arc<CachedPhoto>>>,
    thumbnails: Arc<Semaphore>,
    viewers: Arc<Semaphore>,
}

impl Default for SessionPreviews {
    fn default() -> Self {
        Self {
            photos: Mutex::default(),
            thumbnails: Arc::new(Semaphore::new(3)),
            viewers: Arc::new(Semaphore::new(2)),
        }
    }
}

struct CachedPhoto {
    expires: Instant,
    supported: OnceCell<bool>,
    thumbnail: OnceCell<Option<BlobData>>,
    viewer: OnceCell<Option<BlobData>>,
}

impl CachedPhoto {
    fn new() -> Self {
        Self {
            expires: Instant::now() + MAX_AGE,
            supported: OnceCell::new(),
            thumbnail: OnceCell::new(),
            viewer: OnceCell::new(),
        }
    }

    fn bytes(&self) -> usize {
        [&self.thumbnail, &self.viewer]
            .into_iter()
            .filter_map(|cell| cell.get()?.as_ref())
            .map(|image| image.bytes.len())
            .sum()
    }
}

impl SessionPreviews {
    /// The local protocol checks the session and the exact rendition grant
    /// before every lookup, including hits. Only in-flight work holds a permit.
    pub(super) async fn read(
        &self,
        client: &OMachineClient,
        id: &BlobId,
        size: BlobPreview,
        authorized: impl Fn() -> bool,
    ) -> Result<Option<BlobData>, GatewayError> {
        let photo = {
            let now = Instant::now();
            let mut photos = self
                .photos
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            photos.retain(|_, entry| entry.expires > now);
            let photo = photos
                .entry(id.clone())
                .or_insert_with(|| Arc::new(CachedPhoto::new()))
                .clone();
            if photos.len() > MAX_CACHED_PHOTOS {
                evict_oldest(&mut photos);
            }
            photo
        };
        let (image, slots) = match size {
            BlobPreview::Thumbnail => (&photo.thumbnail, &self.thumbnails),
            BlobPreview::Viewer => (&photo.viewer, &self.viewers),
        };
        if let Some(cached) = image.get() {
            return Ok(cached.clone());
        }
        let admit = || async {
            let slot = Arc::clone(slots)
                .acquire_owned()
                .await
                .map_err(|_| GatewayError::Connect("preview queue closed".into()))?;
            if !authorized() {
                return Err(GatewayError::Forbidden("preview expired".into()));
            }
            Ok(slot)
        };
        let blobs = client.blobs();
        let supported = photo
            .supported
            .get_or_try_init(|| async {
                let _slot = admit().await?;
                blobs.inspect(id).await.map(|info| info.supports_previews)
            })
            .await?;
        if !supported {
            return Ok(None);
        }
        let result = image
            .get_or_try_init(|| async {
                let slot = admit().await?;
                let Some(data) = blobs.download_preview(id, size).await? else {
                    return Ok::<_, GatewayError>(None);
                };
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    if !raster::Preview::accepts_header(&data.bytes, &data.mime, size.max_edge()) {
                        return Err(GatewayError::Codec(
                            "invalid preview dimensions or type".into(),
                        ));
                    }
                    Ok(Some(data))
                })
                .await
                .map_err(|_| GatewayError::Codec("preview validation failed".into()))?
            })
            .await?;
        let mut photos = self
            .photos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut bytes = photos.values().map(|photo| photo.bytes()).sum::<usize>();
        while bytes > MAX_ENCODED_BYTES && !photos.is_empty() {
            bytes = bytes.saturating_sub(evict_oldest(&mut photos));
        }
        Ok(result.clone())
    }
}

fn evict_oldest(photos: &mut HashMap<BlobId, Arc<CachedPhoto>>) -> usize {
    let Some(oldest) = photos
        .iter()
        .min_by_key(|(_, photo)| photo.expires)
        .map(|(id, _)| id.clone())
    else {
        return 0;
    };
    photos.remove(&oldest).map_or(0, |photo| photo.bytes())
}
