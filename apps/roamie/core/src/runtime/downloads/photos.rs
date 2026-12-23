// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only a settled timeline tile may fall back to a small original on an old
//! server. The library can have dozens of visible assets. It never does.

use crate::{
    runtime::{
        RuntimeError, RuntimeResult, SessionHandle,
        blob::validate_blob_path,
        control::RequestClass,
        image_compress::{MAX_THUMBNAIL_SOURCE, decoder_slot, render_thumbnail, supports_photo},
    },
    storage::Rendition,
};
use proto::BlobId;
use sdk::BlobPreview;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Timeline,
    Library,
    Viewer,
}

impl SessionHandle {
    /// Quotes, menus and adjacent pages use verified local content only.
    pub async fn cached_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        let thumbnail = (Rendition::Thumbnail, BlobPreview::Thumbnail.max_bytes());
        if let Some((_, image)) = self.read_cached_media(&id, [thumbnail]).await? {
            return Ok(Some(image));
        }
        // Only one large source at a time. A concurrent view may already
        // have produced the thumbnail while this view waited for the slot.
        let permit = decoder_slot().await?;
        let Some((part, source)) = self
            .read_cached_media(
                &id,
                [
                    thumbnail,
                    (Rendition::Viewer, BlobPreview::Viewer.max_bytes()),
                    (Rendition::Original, MAX_THUMBNAIL_SOURCE),
                ],
            )
            .await?
        else {
            return Ok(None);
        };
        if part == Rendition::Thumbnail {
            return Ok(Some(source));
        }
        let Some(image) = render_thumbnail(source, permit).await? else {
            return Ok(None);
        };
        self.remember_download(id, Rendition::Thumbnail, image)
            .await
            .map(Some)
    }

    pub async fn visible_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        self.load_thumbnail(id, Surface::Timeline).await
    }

    pub async fn library_photo_thumbnail(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        self.load_thumbnail(id, Surface::Library).await
    }

    async fn load_thumbnail(&self, id: BlobId, surface: Surface) -> RuntimeResult<Option<Vec<u8>>> {
        let slot = self
            .call(|_, resources| Ok(resources.photo_download_slot.clone()))
            .await?;
        let _download = if let Ok(guard) = slot.try_lock() {
            guard
        } else {
            // A warm tile need not wait for an unrelated transfer.
            if let Some(image) = self.cached_photo_thumbnail(id.clone()).await? {
                return Ok(Some(image));
            }
            slot.lock().await
        };
        if let Some(image) = self.cached_photo_thumbnail(id.clone()).await? {
            return Ok(Some(image));
        }
        self.fetch_photo(id, surface).await
    }

    /// None asks the native viewer to open the original through its existing
    /// file decoder. A previously downloaded original also works offline.
    pub async fn viewer_photo_preview(&self, id: BlobId) -> RuntimeResult<Option<Vec<u8>>> {
        let _owner = self.download_lock(&id, Rendition::Viewer).await?;
        if let Some((_, image)) = self
            .read_cached_media(&id, [(Rendition::Viewer, BlobPreview::Viewer.max_bytes())])
            .await?
        {
            return Ok(Some(image));
        }
        let lookup = id.clone();
        let has_original = self
            .call(move |session, resources| {
                session
                    .stored
                    .chat()?
                    .environment()
                    .require_authenticated()?;
                Ok(resources
                    .store
                    .has_cached_original(&session.pairing, &lookup, MAX_THUMBNAIL_SOURCE)
                    .unwrap_or(false))
            })
            .await?;
        if has_original {
            return Ok(None);
        }
        self.fetch_photo(id, Surface::Viewer).await
    }

    async fn fetch_photo(&self, id: BlobId, surface: Surface) -> RuntimeResult<Option<Vec<u8>>> {
        validate_blob_path(&id)?;
        let (kind, rendition) = match surface {
            Surface::Viewer => (BlobPreview::Viewer, Rendition::Viewer),
            Surface::Timeline | Surface::Library => (BlobPreview::Thumbnail, Rendition::Thumbnail),
        };
        // Cold, selected photos may need both sizes. Share a single HEAD while
        // preserving independent authenticated GETs, cancellation and byte caps.
        let lookup = id.clone();
        let inspection = self
            .call(move |session, _| {
                Ok(super::share_while_active(
                    &mut session.downloads.inspections,
                    lookup,
                ))
            })
            .await?;
        let source = &id;
        let result = self
            .control_with_admission(
                move |_, link, resources| {
                    if surface != Surface::Viewer {
                        resources.host.require_online()?;
                    }
                    link.requests.reserve(RequestClass::Download)
                },
                |client, _| async move {
                    let api = client.blobs();
                    let info = inspection.get_or_try_init(|| api.inspect(source)).await?;
                    let meta = &info.metadata;
                    if meta.size_bytes == 0
                        || !meta.mime.parse().is_ok_and(|mime| supports_photo(&mime))
                    {
                        return Ok(None);
                    }
                    if info.supports_previews {
                        let Some(image) = api.download_preview(source, kind).await? else {
                            return Ok(None);
                        };
                        let format = image::ImageFormat::from_mime_type(&image.mime)
                            .ok_or(RuntimeError::Protocol)?;
                        let (width, height) = image::ImageReader::with_format(
                            std::io::Cursor::new(&image.bytes),
                            format,
                        )
                        .into_dimensions()
                        .map_err(|_| RuntimeError::Protocol)?;
                        if width.min(height) == 0 || width.max(height) > kind.max_edge() {
                            return Err(RuntimeError::Protocol);
                        }
                        return Ok(Some((rendition, image.bytes.to_vec())));
                    }
                    if surface != Surface::Timeline || meta.size_bytes > MAX_THUMBNAIL_SOURCE as u64
                    {
                        return Ok(None);
                    }
                    let original = api.download_bounded(source, MAX_THUMBNAIL_SOURCE).await?;
                    Ok(Some((Rendition::Original, original.bytes.to_vec())))
                },
            )
            .await?;
        let Some((part, bytes)) = result else {
            return Ok(None);
        };
        let bytes = self.remember_download(id.clone(), part, bytes).await?;
        if part != Rendition::Original {
            return Ok(Some(bytes));
        }
        let Some(image) = render_thumbnail(bytes, decoder_slot().await?).await? else {
            return Ok(None);
        };
        self.remember_download(id, Rendition::Thumbnail, image)
            .await
            .map(Some)
    }
}
