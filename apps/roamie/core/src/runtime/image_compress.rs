// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Photo mode is an explicit composition choice. File sends and outbox retries never transcode.

use super::{RuntimeError, RuntimeResult};
use crate::storage::StagedAttachment;
use image::{
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, Limits,
    codecs::{
        jpeg::{JpegDecoder, JpegEncoder},
        png::{PngDecoder, PngEncoder},
        webp::WebPDecoder,
    },
};
use std::io::Cursor;
use tokio::sync::Semaphore;

const TARGET_BYTES: usize = 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 20 * 1024 * 1024;
const MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_EDGE: u32 = 2048;

/// Prepare one explicitly selected photo before enqueue. Returns the original on an unsupported
/// format, animation, codec failure, excessive decode cost or lack of a smaller encoding.
/// Pass-through bytes can retain EXIF data. This operation is not a metadata scrubber.
pub async fn prepare_photo(mut photo: StagedAttachment) -> RuntimeResult<StagedAttachment> {
    // Keep the permit inside the blocking job even when its caller goes away.
    static DECODER: Semaphore = Semaphore::const_new(1);
    let mime = crate::storage::validate_media(&photo.mime, photo.content.len())?;
    if photo.content.len() > MAX_SOURCE_BYTES
        || !matches!(
            mime.essence_str(),
            "image/jpeg" | "image/png" | "image/webp"
        )
    {
        return Ok(photo);
    }
    let permit = DECODER
        .acquire()
        .await
        .map_err(|_| RuntimeError::RuntimeUnavailable)?;
    let executor =
        tokio::runtime::Handle::try_current().map_err(|_| RuntimeError::RuntimeUnavailable)?;
    executor
        .spawn_blocking(move || {
            let _permit = permit;
            if let Some(encoded) = optimize(&photo.content, mime.essence_str()) {
                photo.content = encoded.content;
                encoded.format.to_mime_type().clone_into(&mut photo.mime);
                if let Some(name) = &mut photo.name {
                    let basename = name.rsplit(['/', '\\']).next().unwrap_or(name);
                    let stem = basename.rsplit_once('.').map_or(basename, |(stem, _)| stem);
                    let stem = if stem.chars().all(|ch| ch == '.' || ch.is_whitespace()) {
                        "photo"
                    } else {
                        stem
                    };
                    let extension = if encoded.format == ImageFormat::Png {
                        "png"
                    } else {
                        "jpg"
                    };
                    *name = format!("{stem}.{extension}");
                }
            }
            photo
        })
        .await
        .map_err(|_| RuntimeError::RuntimeUnavailable)
}

struct EncodedPhoto {
    format: ImageFormat,
    content: Vec<u8>,
}

fn optimize(bytes: &[u8], mime: &str) -> Option<EncodedPhoto> {
    let reader = Cursor::new(bytes);
    let format = image::guess_format(bytes).ok()?;
    if format.to_mime_type() != mime {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    // Inspect the container before decoding any frame. Never turn an animation into a still.
    let mut decoder: Box<dyn ImageDecoder + '_> = match format {
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(reader).ok()?),
        ImageFormat::Png => {
            let png = PngDecoder::with_limits(reader, limits.clone()).ok()?;
            if png.is_apng().ok()? {
                return None;
            }
            Box::new(png)
        }
        ImageFormat::WebP => {
            let webp = WebPDecoder::new(reader).ok()?;
            if webp.has_animation() {
                return None;
            }
            Box::new(webp)
        }
        _ => return None,
    };
    let (width, height) = decoder.dimensions();
    let edge = width.max(height);
    if (edge <= MAX_EDGE && bytes.len() <= TARGET_BYTES)
        || u64::from(width) * u64::from(height) > 16 * 1024 * 1024
        || decoder.total_bytes() > MAX_DECODED_BYTES
    {
        return None;
    }
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if edge > MAX_EDGE {
        image = image.thumbnail(MAX_EDGE, MAX_EDGE);
    }
    image.apply_orientation(orientation);
    encode_smaller(image, bytes.len())
}

fn encode_smaller(mut image: DynamicImage, original_size: usize) -> Option<EncodedPhoto> {
    let alpha = image.color().has_alpha();
    let format = if alpha {
        ImageFormat::Png
    } else {
        ImageFormat::Jpeg
    };
    let mut best = None;
    let mut smallest = original_size;
    for (edge, quality) in [(MAX_EDGE, 88), (1600, 82), (1280, 76), (960, 72)] {
        if image.width().max(image.height()) > edge {
            image = image.thumbnail(edge, edge);
        } else if alpha && edge != MAX_EDGE {
            // PNG has no quality knob. Repeating the same dimensions cannot help.
            continue;
        }
        let mut content = Vec::new();
        if alpha {
            PngEncoder::new(&mut content)
                .write_image(
                    image.to_rgba8().as_raw(),
                    image.width(),
                    image.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .ok()?;
        } else {
            JpegEncoder::new_with_quality(&mut content, quality)
                .encode_image(&image.to_rgb8())
                .ok()?;
        }
        if content.len() < smallest {
            smallest = content.len();
            best = Some(EncodedPhoto { format, content });
            if smallest <= TARGET_BYTES {
                break;
            }
        }
    }
    best
}
