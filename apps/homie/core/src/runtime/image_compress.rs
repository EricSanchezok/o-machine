// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side pure-Rust raster image optimization aligned with O-Machine `MediaPolicy`:
//! EXIF orientation normalization, `2048px` long-edge downscaling, alpha-aware JPEG/PNG
//! progressive compression (`<= 1 MiB` target), never-bloat pass-through, and filename extension
//! synchronization.

use std::io::Cursor;
use std::path::Path;

use bytes::Bytes;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, ImageDecoder as _, ImageEncoder as _, ImageFormat, ImageReader, Limits, Rgb,
    RgbImage,
};

/// Hard pre-decode memory guard for source images (`32 MiB`, matching `crates/oracle`).
const MAX_DECODE_SOURCE_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGE_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

/// Long-edge pixel cap (`2048px`) matching OpenAI/Gemini/Anthropic vision sweet spots while
/// keeping Retina UI text razor-sharp.
pub const MAX_CLIENT_IMAGE_EDGE_PX: u32 = 2_048;
/// Upright native images at or below `512 KiB` and `2048px` pass through losslessly untouched.
pub const PASSTHROUGH_IMAGE_BYTES: usize = 512 * 1024;
/// Target compressed image byte budget (`1 MiB`, matching `DEFAULT_ORACLE_TARGET_IMAGE_BYTES`).
pub const TARGET_CLIENT_IMAGE_BYTES: usize = 1024 * 1024;

const JPEG_QUALITY_LADDER: [u8; 3] = [85, 78, 70];
const FALLBACK_DOWNSCALE_EDGE_PX: u32 = 1_440;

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
    matches!(
        mime.split(';').next().map_or("", str::trim),
        "image/png" | "image/jpeg" | "image/webp" | "image/bmp"
    )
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

    let Ok(guessed) = ImageReader::new(Cursor::new(raw.as_ref())).with_guessed_format() else {
        return passthrough(raw, detected_mime, name);
    };
    let Some(format) = guessed
        .format()
        .or_else(|| ImageFormat::from_mime_type(detected_mime))
    else {
        return passthrough(raw, detected_mime, name);
    };
    if format == ImageFormat::Gif || is_animated_image(format, raw.as_ref()) {
        return passthrough(raw, detected_mime, name);
    }

    let mut reader = ImageReader::with_format(Cursor::new(raw.as_ref()), format);
    reader.limits(decode_limits());
    let Ok(mut decoder) = reader.into_decoder() else {
        return passthrough(raw, detected_mime, name);
    };

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (orig_w, orig_h) = decoder.dimensions();
    if orig_w == 0 || orig_h == 0 {
        drop(decoder);
        return passthrough(raw, detected_mime, name);
    }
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
        let rgba = img.to_rgba8();
        if rgba.pixels().any(|px| px[3] < u8::MAX) {
            encode_alpha_aware(&rgba)
        } else {
            let rgb = img.to_rgb8();
            encode_jpeg_ladder(&rgb).map(|bytes| ("image/jpeg", bytes))
        }
    } else {
        let rgb = img.to_rgb8();
        encode_jpeg_ladder(&rgb).map(|bytes| ("image/jpeg", bytes))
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

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_DECODE_ALLOC_BYTES);
    limits
}

fn is_animated_image(format: ImageFormat, raw: &[u8]) -> bool {
    match format {
        ImageFormat::WebP => is_animated_webp(raw),
        ImageFormat::Png => is_animated_png(raw),
        _ => false,
    }
}

/// Detects animated WebP containers via RIFF `VP8X` animation flag (`0x02`) or `ANIM` chunk.
fn is_animated_webp(raw: &[u8]) -> bool {
    if raw.len() < 12 || &raw[0..4] != b"RIFF" || &raw[8..12] != b"WEBP" {
        return false;
    }
    let mut offset = 12_usize;
    while offset.saturating_add(8) <= raw.len() {
        let fourcc = &raw[offset..offset + 4];
        let chunk_len = u32::from_le_bytes([
            raw[offset + 4],
            raw[offset + 5],
            raw[offset + 6],
            raw[offset + 7],
        ]) as usize;
        let payload_start = offset + 8;
        if fourcc == b"VP8X" && payload_start < raw.len() {
            return (raw[payload_start] & 0x02) != 0;
        }
        if fourcc == b"ANIM" {
            return true;
        }
        let padded = chunk_len.saturating_add(chunk_len & 1);
        offset = match payload_start.checked_add(padded) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }
    false
}

/// Detects APNG containers by scanning PNG chunk headers before `IDAT` for an `acTL` chunk.
fn is_animated_png(raw: &[u8]) -> bool {
    if raw.len() < 8 || &raw[0..8] != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let mut offset = 8_usize;
    while offset.saturating_add(12) <= raw.len() {
        let chunk_len = u32::from_be_bytes([
            raw[offset],
            raw[offset + 1],
            raw[offset + 2],
            raw[offset + 3],
        ]) as usize;
        let kind = &raw[offset + 4..offset + 8];
        if kind == b"acTL" {
            return true;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        offset = match offset
            .checked_add(12)
            .and_then(|v| v.checked_add(chunk_len))
        {
            Some(next) if next > offset => next,
            _ => break,
        };
    }
    false
}

fn composite_rgba_on_white(rgba: &image::RgbaImage) -> RgbImage {
    let (width, height) = rgba.dimensions();
    RgbImage::from_fn(width, height, |px, py| {
        let [red, green, blue, alpha_byte] = rgba.get_pixel(px, py).0;
        let alpha = u16::from(alpha_byte);
        let inv = 255_u16.saturating_sub(alpha);
        let blend = |ch: u8| -> u8 {
            let val = (u16::from(ch) * alpha + 255 * inv + 127) / 255;
            u8::try_from(val).unwrap_or(u8::MAX)
        };
        Rgb([blend(red), blend(green), blend(blue)])
    })
}

fn encode_alpha_aware(rgba: &image::RgbaImage) -> Option<(&'static str, Vec<u8>)> {
    let png_attempt = encode_png(rgba).ok();
    if let Some(ref png) = png_attempt
        && png.len() <= TARGET_CLIENT_IMAGE_BYTES
    {
        return png_attempt.map(|bytes| ("image/png", bytes));
    }

    let flattened = composite_rgba_on_white(rgba);
    let jpeg_attempt = encode_jpeg_ladder(&flattened);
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

fn encode_png(rgba: &image::RgbaImage) -> Result<Vec<u8>, image::ImageError> {
    let (w, h) = rgba.dimensions();
    let mut buf = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilterType::Adaptive);
    encoder.write_image(rgba.as_raw(), w, h, image::ExtendedColorType::Rgba8)?;
    Ok(buf)
}

fn encode_jpeg(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>, image::ImageError> {
    let (w, h) = rgb.dimensions();
    let mut buf = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    encoder.write_image(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)?;
    Ok(buf)
}

fn encode_jpeg_ladder(rgb: &RgbImage) -> Option<Vec<u8>> {
    let mut smallest: Option<Vec<u8>> = None;
    for quality in JPEG_QUALITY_LADDER {
        if let Ok(encoded) = encode_jpeg(rgb, quality) {
            if encoded.len() <= TARGET_CLIENT_IMAGE_BYTES {
                return Some(encoded);
            }
            if smallest
                .as_ref()
                .is_none_or(|prev| encoded.len() < prev.len())
            {
                smallest = Some(encoded);
            }
        }
    }
    if rgb.width().max(rgb.height()) > FALLBACK_DOWNSCALE_EDGE_PX {
        let smaller = DynamicImage::ImageRgb8(rgb.clone())
            .resize(
                FALLBACK_DOWNSCALE_EDGE_PX,
                FALLBACK_DOWNSCALE_EDGE_PX,
                FilterType::CatmullRom,
            )
            .to_rgb8();
        for quality in [75_u8, 65_u8] {
            if let Ok(encoded) = encode_jpeg(&smaller, quality) {
                if encoded.len() <= TARGET_CLIENT_IMAGE_BYTES {
                    return Some(encoded);
                }
                if smallest
                    .as_ref()
                    .is_none_or(|prev| encoded.len() < prev.len())
                {
                    smallest = Some(encoded);
                }
            }
        }
    }
    smallest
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
