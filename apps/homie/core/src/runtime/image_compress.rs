// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side pure-Rust raster image optimization aligned with O-Machine `MediaPolicy`:
//! EXIF orientation normalization, `2048px` long-edge downscaling, alpha-aware JPEG/PNG
//! progressive compression (`<= 1 MiB` target), never-bloat pass-through, and filename extension
//! synchronization.

use std::path::Path;

use bytes::Bytes;
use image::codecs::png::CompressionType;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageFormat};
use raster::{
    AnimationPolicy, DecodeBudget, JpegOptions, RasterFormat, composite_rgba_on_white, encode_png,
};

/// Hard pre-decode memory guard for source images (`32 MiB`, matching `crates/oracle`).
const MAX_DECODE_SOURCE_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const DECODE_BUDGET: DecodeBudget = DecodeBudget {
    max_edge: 16_384,
    max_bytes: 128 * 1024 * 1024,
};

/// Long-edge pixel cap (`2048px`) matching OpenAI/Gemini/Anthropic vision sweet spots while
/// keeping Retina UI text razor-sharp.
pub const MAX_CLIENT_IMAGE_EDGE_PX: u32 = 2_048;
/// Upright native images at or below `512 KiB` and `2048px` pass through losslessly untouched.
pub const PASSTHROUGH_IMAGE_BYTES: usize = 512 * 1024;
/// Target compressed image byte budget (`1 MiB`, matching `DEFAULT_ORACLE_TARGET_IMAGE_BYTES`).
pub const TARGET_CLIENT_IMAGE_BYTES: usize = 1024 * 1024;

const JPEG: JpegOptions = JpegOptions {
    qualities: [85, 78, 70],
    fallback_edge: 1440,
    fallback_filter: FilterType::CatmullRom,
};

/// Result of preparing a local file payload for `POST /v1/blobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBlobPayload {
    /// Final raw bytes to transmit over the Blob Plane.
    pub bytes: Bytes,
    /// Final canonical MIME type (updated when transcoded, e.g. `image/png` -> `image/jpeg`).
    pub mime: String,
    /// Final filename (extension synced when transcoded so downloads & macOS Preview match MIME).
    pub name: Option<String>,
    /// `true` when image resizing/re-encoding actually transformed the payload.
    pub compressed: bool,
}

/// Returns `true` when `mime` is a raster image format eligible for client-side optimization.
/// Animated `image/gif` and vector `image/svg+xml` are intentionally excluded.
#[must_use]
pub fn is_compressible_raster_mime(mime: &str) -> bool {
    RasterFormat::from_mime(mime).is_some_and(RasterFormat::can_optimize_upload)
}

/// Optimizes compressible raster images for fast upload while passing through non-images,
/// animated GIFs, SVGs, already-lightweight upright images, and undecodable files untouched.
#[must_use]
pub fn optimize_image_for_upload(
    raw: Bytes,
    detected_mime: &str,
    name: Option<String>,
) -> PreparedBlobPayload {
    if !is_compressible_raster_mime(detected_mime) || raw.len() > MAX_DECODE_SOURCE_IMAGE_BYTES {
        return passthrough(raw, detected_mime, name);
    }

    let Some(format) = image::guess_format(&raw)
        .ok()
        .or_else(|| ImageFormat::from_mime_type(detected_mime))
    else {
        return passthrough(raw, detected_mime, name);
    };
    let Some(mut decoder) = DECODE_BUDGET.open(&raw, format, AnimationPolicy::Skip) else {
        return passthrough(raw, detected_mime, name);
    };
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (orig_w, orig_h) = decoder.dimensions();
    let orig_max_edge = orig_w.max(orig_h);

    // Lossless fast-path: already upright, native web format, within edge & byte budgets.
    if is_native_web_format(format)
        && orientation == Orientation::NoTransforms
        && orig_max_edge <= MAX_CLIENT_IMAGE_EDGE_PX
        && raw.len() <= PASSTHROUGH_IMAGE_BYTES
    {
        drop(decoder);
        return passthrough(raw, detected_mime, name);
    }

    let Ok(mut img) = DynamicImage::from_decoder(decoder) else {
        return passthrough(raw, detected_mime, name);
    };

    // Downscale BEFORE applying EXIF orientation so rotated huge images never allocate a second
    // full-resolution buffer during rotation/flip.
    if img.width().max(img.height()) > MAX_CLIENT_IMAGE_EDGE_PX {
        img = img.resize(
            MAX_CLIENT_IMAGE_EDGE_PX,
            MAX_CLIENT_IMAGE_EDGE_PX,
            FilterType::CatmullRom,
        );
    }
    img.apply_orientation(orientation);

    let encoded = if img.color().has_alpha() {
        let rgba = img.into_rgba8();
        if rgba.pixels().any(|px| px[3] < u8::MAX) {
            encode_alpha_aware(&rgba)
        } else {
            JPEG.encode(
                DynamicImage::ImageRgba8(rgba).into_rgb8(),
                TARGET_CLIENT_IMAGE_BYTES,
            )
            .map(|bytes| ("image/jpeg", bytes))
        }
    } else {
        JPEG.encode(img.into_rgb8(), TARGET_CLIENT_IMAGE_BYTES)
            .map(|bytes| ("image/jpeg", bytes))
    };

    let Some((target_mime, encoded_bytes)) = encoded else {
        return passthrough(raw, detected_mime, name);
    };

    // Never-bloat guard: if geometry/orientation didn't require transformation and output isn't
    // smaller than the original native format, keep the untouched original bytes.
    if is_native_web_format(format)
        && orientation == Orientation::NoTransforms
        && orig_max_edge <= MAX_CLIENT_IMAGE_EDGE_PX
        && encoded_bytes.len() >= raw.len()
    {
        return passthrough(raw, detected_mime, name);
    }

    let synced_name = name.map(|n| sync_filename_extension(&n, target_mime));
    PreparedBlobPayload {
        bytes: Bytes::from(encoded_bytes),
        mime: target_mime.to_owned(),
        name: synced_name,
        compressed: true,
    }
}

fn passthrough(raw: Bytes, mime: &str, name: Option<String>) -> PreparedBlobPayload {
    PreparedBlobPayload {
        bytes: raw,
        mime: mime.to_owned(),
        name,
        compressed: false,
    }
}

const fn is_native_web_format(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    )
}

fn encode_alpha_aware(rgba: &image::RgbaImage) -> Option<(&'static str, Vec<u8>)> {
    let png_attempt = encode_png(rgba, CompressionType::Fast).ok();
    if let Some(ref png) = png_attempt
        && png.len() <= TARGET_CLIENT_IMAGE_BYTES
    {
        return png_attempt.map(|bytes| ("image/png", bytes));
    }

    let flattened = composite_rgba_on_white(rgba);
    let jpeg_attempt = JPEG.encode(flattened, TARGET_CLIENT_IMAGE_BYTES);
    match (png_attempt, jpeg_attempt) {
        (Some(png), Some(jpg)) => {
            if jpg.len() < png.len() {
                Some(("image/jpeg", jpg))
            } else {
                Some(("image/png", png))
            }
        }
        (None, Some(jpg)) => Some(("image/jpeg", jpg)),
        (Some(png), None) => Some(("image/png", png)),
        (None, None) => None,
    }
}

/// Keeps filename extension aligned with transcoded MIME type (`screenshot.png` -> `screenshot.jpg`).
#[must_use]
pub fn sync_filename_extension(name: &str, target_mime: &str) -> String {
    let target_ext = match target_mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        _ => return name.to_owned(),
    };
    let path = Path::new(name);
    let current_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let already_matches = match target_ext {
        "jpg" => matches!(current_ext.as_deref(), Some("jpg" | "jpeg")),
        "png" => current_ext.as_deref() == Some("png"),
        _ => false,
    };
    if already_matches {
        return name.to_owned();
    }
    match path.file_stem().and_then(|s| s.to_str()) {
        Some(stem) if !stem.is_empty() => format!("{stem}.{target_ext}"),
        _ => format!("{name}.{target_ext}"),
    }
}
