// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust image pre-flight validation, EXIF orientation normalization, long-edge resizing, and
//! alpha-aware JPEG/PNG progressive compression.

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, ImageDecoder as _, ImageEncoder as _, ImageFormat, ImageReader, Limits, Rgb,
    RgbImage,
};
use proto::Bytes;
use proto::oracle::MediaPolicy;

use crate::media::cache::CompiledAsset;

/// Hard pre-fetch guard for raw source images before decoding into RAM (`32 MiB`).
pub(crate) const MAX_DECODE_SOURCE_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGE_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const JPEG_QUALITY_LADDER: [u8; 3] = [85, 75, 65];
const FALLBACK_DOWNSCALE_EDGE_PX: u32 = 1_024;

/// Decodes, validates, applies EXIF orientation, resizes, and compresses `raw` image bytes under
/// `policy` and `max_edge_px`.
pub(crate) fn compile_image(
    raw: Bytes,
    declared_mime: &str,
    max_edge_px: u32,
    allow_jpeg: bool,
    policy: &MediaPolicy,
) -> CompiledAsset {
    let reader = match ImageReader::new(Cursor::new(raw.as_ref())).with_guessed_format() {
        Ok(reader) => reader,
        Err(err) => return CompiledAsset::Rejected(format!("failed to sniff image format: {err}")),
    };
    let Some(format) = reader
        .format()
        .or_else(|| ImageFormat::from_mime_type(declared_mime))
    else {
        return CompiledAsset::Rejected(format!(
            "unrecognized or unsupported image format ({declared_mime})"
        ));
    };

    let mut reader = ImageReader::with_format(Cursor::new(raw.as_ref()), format);
    reader.limits(decode_limits());
    let mut decoder = match reader.into_decoder() {
        Ok(dec) => dec,
        Err(err) => {
            return CompiledAsset::Rejected(format!(
                "corrupted or undecodable image header: {err}"
            ));
        }
    };

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return CompiledAsset::Rejected("image has zero width or height".to_owned());
    }

    let mut img = match DynamicImage::from_decoder(decoder) {
        Ok(picture) => picture,
        Err(err) => {
            return CompiledAsset::Rejected(format!("corrupted or truncated image payload: {err}"));
        }
    };

    // Lossless fast-path: valid native format, upright EXIF, within edge & target size budgets.
    if let Some(native_mime) = native_inline_image_mime(format)
        && orientation == Orientation::NoTransforms
        && width.max(height) <= max_edge_px
        && raw.len() <= policy.target_image_bytes
        && raw.len() <= policy.max_image_bytes
    {
        return CompiledAsset::Ready {
            mime: native_mime.to_owned(),
            bytes: raw,
        };
    }

    img.apply_orientation(orientation);
    if img.width().max(img.height()) > max_edge_px {
        img = img.resize(max_edge_px, max_edge_px, FilterType::Lanczos3);
    }

    let has_alpha = has_non_opaque_alpha(&img);
    if has_alpha || !allow_jpeg {
        if let Ok(png_bytes) = encode_png(&img)
            && png_bytes.len() <= policy.max_image_bytes
        {
            return CompiledAsset::Ready {
                mime: "image/png".to_owned(),
                bytes: Bytes::from(png_bytes),
            };
        }
        if !allow_jpeg {
            return CompiledAsset::Rejected(format!(
                "PNG image exceeds max_image_bytes ({} bytes) and active model disallows JPEG transcoding",
                policy.max_image_bytes
            ));
        }
        let flattened = composite_rgba_on_white(&img);
        return encode_jpeg_ladder(&flattened, policy);
    }

    let rgb = img.to_rgb8();
    encode_jpeg_ladder(&rgb, policy)
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_DECODE_ALLOC_BYTES);
    limits
}

const fn native_inline_image_mime(format: ImageFormat) -> Option<&'static str> {
    match format {
        ImageFormat::Png => Some("image/png"),
        ImageFormat::Jpeg => Some("image/jpeg"),
        ImageFormat::WebP => Some("image/webp"),
        ImageFormat::Gif => Some("image/gif"),
        _ => None,
    }
}

fn has_non_opaque_alpha(img: &DynamicImage) -> bool {
    if !img.color().has_alpha() {
        return false;
    }
    img.to_rgba8().pixels().any(|px| px[3] < u8::MAX)
}

fn composite_rgba_on_white(img: &DynamicImage) -> RgbImage {
    let rgba = img.to_rgba8();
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

fn encode_png(img: &DynamicImage) -> Result<Vec<u8>, image::ImageError> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut buf = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut buf, CompressionType::Default, PngFilterType::Adaptive);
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

fn encode_jpeg_ladder(rgb: &RgbImage, policy: &MediaPolicy) -> CompiledAsset {
    let mut best: Option<Vec<u8>> = None;
    for quality in JPEG_QUALITY_LADDER {
        if let Ok(encoded) = encode_jpeg(rgb, quality) {
            if encoded.len() <= policy.target_image_bytes {
                return CompiledAsset::Ready {
                    mime: "image/jpeg".to_owned(),
                    bytes: Bytes::from(encoded),
                };
            }
            if best.as_ref().is_none_or(|prev| encoded.len() < prev.len()) {
                best = Some(encoded);
            }
        }
    }

    if rgb.width().max(rgb.height()) > FALLBACK_DOWNSCALE_EDGE_PX {
        let smaller = DynamicImage::ImageRgb8(rgb.clone())
            .resize(
                FALLBACK_DOWNSCALE_EDGE_PX,
                FALLBACK_DOWNSCALE_EDGE_PX,
                FilterType::Lanczos3,
            )
            .to_rgb8();
        for quality in [75_u8, 65_u8] {
            if let Ok(encoded) = encode_jpeg(&smaller, quality) {
                if encoded.len() <= policy.target_image_bytes {
                    return CompiledAsset::Ready {
                        mime: "image/jpeg".to_owned(),
                        bytes: Bytes::from(encoded),
                    };
                }
                if best.as_ref().is_none_or(|prev| encoded.len() < prev.len()) {
                    best = Some(encoded);
                }
            }
        }
    }

    match best {
        Some(encoded) if encoded.len() <= policy.max_image_bytes => CompiledAsset::Ready {
            mime: "image/jpeg".to_owned(),
            bytes: Bytes::from(encoded),
        },
        Some(encoded) => CompiledAsset::Rejected(format!(
            "compressed image size {} bytes exceeds max_image_bytes ({} bytes)",
            encoded.len(),
            policy.max_image_bytes
        )),
        None => CompiledAsset::Rejected("failed to encode normalized image as JPEG".to_owned()),
    }
}
