// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only a settled timeline tile may fall back to a small original on an old
//! server. The library can have dozens of visible assets. It never does.

use crate::{
    runtime::{
        RuntimeError, RuntimeResult, SessionHandle,
        blob::{MAX_CACHED_ORIGINAL_BYTES, validate_blob_path},
        control::RequestClass,
        images::{decoder_slot, render_preview, try_decoder_slot},
        session::Session,
    },
    storage::{LocalStore, Rendition},
};
use proto::{AttachmentCategory, BlobId};
use raster::RasterFormat;
use sdk::{BlobInspection, BlobPreview};
use std::sync::Arc;
use tokio::sync::{Mutex, OnceCell, OwnedMutexGuard, SemaphorePermit};

const THUMBNAIL: Rendition = Rendition::Preview(BlobPreview::Thumbnail);
const VIEWER: Rendition = Rendition::Preview(BlobPreview::Viewer);
const THUMBNAIL_SOURCES: &[(Rendition, usize)] = &[
    (THUMBNAIL, BlobPreview::Thumbnail.max_bytes()),
    (VIEWER, BlobPreview::Viewer.max_bytes()),
    (Rendition::Original, MAX_CACHED_ORIGINAL_BYTES),
];
const VIEWER_SOURCES: &[(Rendition, usize)] = &[
    (VIEWER, BlobPreview::Viewer.max_bytes()),
    (Rendition::Original, MAX_CACHED_ORIGINAL_BYTES),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PhotoRequest {
    CachedThumbnail,
    Thumbnail,
    ThumbnailOrSmallOriginal,
    Viewer,
}

impl PhotoRequest {
    fn size(self) -> BlobPreview {
        match self {
            Self::Viewer => BlobPreview::Viewer,
            _ => BlobPreview::Thumbnail,
        }
    }
}

enum PhotoRead {
    // Native viewers can use a verified conventional original directly.
    Ready(Option<Vec<u8>>),
    Render(Vec<u8>, SemaphorePermit<'static>),
    WaitForDecoder,
    WaitForTransfer(Arc<Mutex<()>>),
    Download {
        owner: OwnedMutexGuard<()>,
        inspection: Arc<OnceCell<BlobInspection>>,
        thumbnail_slot: Option<Arc<Mutex<()>>>,
    },
}

impl Session {
    /// A hot read and a cold miss each need one worker visit. Only readers
    /// waiting for this same image or an occupied decoder revisit the cache.
    fn plan_photo_read(
        &mut self,
        store: &LocalStore,
        id: BlobId,
        request: PhotoRequest,
        local_render_failed: bool,
        mut decoder: Option<SemaphorePermit<'static>>,
    ) -> RuntimeResult<PhotoRead> {
        let viewer = request == PhotoRequest::Viewer;
        let target = Rendition::Preview(request.size());
        // After a failed local conversion, a concurrent transfer may have
        // filled the exact slot. Do not select the failed input again.
        let exact = [(target, request.size().max_bytes())];
        let sources = if local_render_failed {
            &exact[..]
        } else if viewer {
            VIEWER_SOURCES
        } else {
            THUMBNAIL_SOURCES
        };
        let cached = self.read_cached_media(store, &id, sources, |rendition, bytes| {
            if rendition == target {
                return PhotoRead::Ready(Some(bytes.to_vec()));
            }
            // A complete original without a raster signature is a file.
            // Never repeatedly ask the server to decode those same bytes.
            let Some(format) = RasterFormat::detect(bytes) else {
                return PhotoRead::Ready(None);
            };
            if viewer
                && matches!(
                    format,
                    RasterFormat::Jpeg | RasterFormat::Png | RasterFormat::WebP
                )
            {
                return PhotoRead::Ready(None);
            }
            // Reserve before copying a multi-megabyte source out of SQLite.
            match decoder.take().or_else(try_decoder_slot) {
                Some(permit) => PhotoRead::Render(bytes.to_vec(), permit),
                None => PhotoRead::WaitForDecoder,
            }
        })?;
        if let Some(hit) = cached {
            return Ok(hit);
        }
        if request == PhotoRequest::CachedThumbnail {
            return Ok(PhotoRead::Ready(None));
        }
        let transfer = super::share_while_active(&mut self.downloads.pending, (id.clone(), target));
        let Ok(owner) = transfer.clone().try_lock_owned() else {
            return Ok(PhotoRead::WaitForTransfer(transfer));
        };
        Ok(PhotoRead::Download {
            owner,
            inspection: super::share_while_active(&mut self.downloads.inspections, id),
            thumbnail_slot: (!viewer).then(|| self.downloads.thumbnail_slot.clone()),
        })
    }
}

impl SessionHandle {
    /// Quotes, menus and adjacent pages use verified local content only.
    pub async fn cached_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        self.read_photo(id, PhotoRequest::CachedThumbnail).await
    }

    /// Only a visible conversation photo may fetch a small legacy original.
    pub async fn visible_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        self.read_photo(id, PhotoRequest::ThumbnailOrSmallOriginal)
            .await
    }

    /// Tiles and selected photos may download a thumbnail, never an original.
    pub async fn derived_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        self.read_photo(id, PhotoRequest::Thumbnail).await
    }

    /// None asks the native viewer to open the original through its file decoder.
    pub async fn viewer_photo_preview(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        self.read_photo(id, PhotoRequest::Viewer).await
    }

    async fn read_photo(
        &self,
        id: BlobId,
        mut request: PhotoRequest,
    ) -> RuntimeResult<Option<Vec<u8>>> {
        let mut decoder = None;
        let mut local_render_failed = false;
        loop {
            let lookup = id.clone();
            let read = self
                .call(move |session, resources| {
                    if local_render_failed && !resources.host.can_connect() {
                        return Ok(PhotoRead::Ready(None));
                    }
                    session.plan_photo_read(
                        &resources.store,
                        lookup,
                        request,
                        local_render_failed,
                        decoder,
                    )
                })
                .await?;
            decoder = None;
            match read {
                PhotoRead::Ready(image) => return Ok(image),
                PhotoRead::WaitForDecoder => decoder = Some(decoder_slot().await?),
                PhotoRead::WaitForTransfer(transfer) => drop(transfer.lock().await),
                PhotoRead::Render(bytes, permit) => {
                    let rendered = self
                        .make_preview(id.clone(), request.size(), bytes, permit)
                        .await?;
                    if rendered.is_some() || request == PhotoRequest::CachedThumbnail {
                        return Ok(rendered);
                    }
                    // The server may have a larger decode budget. Never fetch
                    // the same original a second time from a legacy server.
                    local_render_failed = true;
                    if request == PhotoRequest::ThumbnailOrSmallOriginal {
                        request = PhotoRequest::Thumbnail;
                    }
                }
                PhotoRead::Download {
                    owner: _owner,
                    inspection,
                    thumbnail_slot,
                } => {
                    let _slot = match thumbnail_slot {
                        Some(slot) => Some(slot.lock_owned().await),
                        None => None,
                    };
                    return self.fetch_photo(id, request, inspection).await;
                }
            }
        }
    }

    async fn make_preview(
        &self,
        id: BlobId,
        size: BlobPreview,
        source: Vec<u8>,
        permit: SemaphorePermit<'static>,
    ) -> RuntimeResult<Option<Vec<u8>>> {
        let Some(image) = render_preview(source, size, permit).await? else {
            return Ok(None);
        };
        self.cache_rendition(id, Rendition::Preview(size), image)
            .await
            .map(Some)
    }

    async fn fetch_photo(
        &self,
        id: BlobId,
        request: PhotoRequest,
        inspection: Arc<OnceCell<BlobInspection>>,
    ) -> RuntimeResult<Option<Vec<u8>>> {
        validate_blob_path(&id)?;
        let size = request.size();
        let source = &id;
        let result = self
            .control_with_admission(
                move |_, link, resources| {
                    if request != PhotoRequest::Viewer {
                        resources.host.require_online()?;
                    }
                    link.requests.reserve(RequestClass::Download)
                },
                |client, _| async move {
                    let api = client.blobs();
                    let info = inspection.get_or_try_init(|| api.inspect(source)).await?;
                    let meta = &info.metadata;
                    if meta.size_bytes == 0
                        || AttachmentCategory::from_mime(&meta.mime) != AttachmentCategory::Photo
                    {
                        return Ok(None);
                    }
                    if info.supports_previews {
                        let Some(image) = api.download_preview(source, size).await? else {
                            return Ok(None);
                        };
                        return tokio::task::spawn_blocking(move || {
                            if !raster::Preview::accepts_header(
                                &image.bytes,
                                &image.mime,
                                size.max_edge(),
                            ) {
                                return Err(RuntimeError::Protocol);
                            }
                            Ok(Some((Rendition::Preview(size), Vec::from(image.bytes))))
                        })
                        .await
                        .map_err(|_| RuntimeError::RuntimeUnavailable)?;
                    }
                    if request != PhotoRequest::ThumbnailOrSmallOriginal
                        || meta.size_bytes > MAX_CACHED_ORIGINAL_BYTES as u64
                        || !matches!(
                            RasterFormat::from_mime(&meta.mime),
                            Some(RasterFormat::Jpeg | RasterFormat::Png | RasterFormat::WebP)
                        )
                    {
                        return Ok(None);
                    }
                    let original = api
                        .download_bounded(source, MAX_CACHED_ORIGINAL_BYTES)
                        .await?;
                    Ok(Some((Rendition::Original, Vec::from(original.bytes))))
                },
            )
            .await?;
        let Some((rendition, bytes)) = result else {
            return Ok(None);
        };
        let bytes = self.cache_rendition(id.clone(), rendition, bytes).await?;
        if rendition == Rendition::Original {
            return self
                .make_preview(id, size, bytes, decoder_slot().await?)
                .await;
        }
        Ok(Some(bytes))
    }
}
