// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust image pre-flight validation, EXIF orientation normalization, long-edge resizing, and
//! alpha-aware JPEG/PNG progressive compression.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder as _, Rgb, RgbImage, RgbaImage};
use proto::Bytes;
use proto::oracle::MediaPolicy;
use raster::{AnimationPolicy, DecodeBudget, RasterFormat, Resize};

use crate::media::cache::CompiledAsset;

/// Hard pre-fetch guard for raw source images before decoding into RAM (`32 MiB`).
pub(crate) const MAX_DECODE_SOURCE_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

const DECODE_BUDGET: DecodeBudget = DecodeBudget {
    max_edge: 16_384,
    max_bytes: 128 * 1024 * 1024,
};
const JPEG_QUALITY_LADDER: [u8; 3] = [85, 75, 65];
const FALLBACK_DOWNSCALE_EDGE_PX: u32 = 1_024;

/// Prefer unchanged native bytes when the current model accepts them. All
/// other stills are encoded from the source, independently of UI renditions.
pub(super) fn compile_image(
    raw: Bytes,
    max_edge_px: u32,
    outputs: &[RasterFormat],
    policy: &MediaPolicy,
) -> CompiledAsset {
    let Some(decoded) = DECODE_BUDGET.decode(
        &raw,
        AnimationPolicy::FirstFrame,
        Resize::Lanczos3(max_edge_px),
    ) else {
        return CompiledAsset::Rejected(
            "image is corrupted, unsupported or too large to decode".to_owned(),
        );
    };
    if let Some(format) = decoded.passthrough_format
        && outputs.contains(&format)
        && raw.len() <= policy.target_image_bytes.min(policy.max_image_bytes)
    {
        return CompiledAsset::Ready {
            mime: format.mime().to_owned(),
            bytes: raw,
        };
    }

    let allow_jpeg = outputs.contains(&RasterFormat::Jpeg);
    let image = decoded.pixels;
    if allow_jpeg && !image.color().has_alpha() {
        return encode_jpeg_ladder(image.into_rgb8(), policy);
    }
    let rgba = image.into_rgba8();
    let transparent = rgba.pixels().any(|pixel| pixel[3] < u8::MAX);
    if (transparent || !allow_jpeg)
        && outputs.contains(&RasterFormat::Png)
        && let Ok(png) = encode_png(&rgba)
        && png.len() <= policy.max_image_bytes
    {
        return CompiledAsset::Ready {
            mime: "image/png".to_owned(),
            bytes: Bytes::from(png),
        };
    }
    if !allow_jpeg {
        return CompiledAsset::Rejected(
            "cannot fit this image into a format accepted by the active model".to_owned(),
        );
    }
    let rgb = if transparent {
        composite_rgba_on_white(&rgba)
    } else {
        DynamicImage::ImageRgba8(rgba).into_rgb8()
    };
    encode_jpeg_ladder(rgb, policy)
}

fn composite_rgba_on_white(rgba: &RgbaImage) -> RgbImage {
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

fn encode_png(rgba: &RgbaImage) -> Result<Vec<u8>, image::ImageError> {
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

fn encode_jpeg_ladder(rgb: RgbImage, policy: &MediaPolicy) -> CompiledAsset {
    let mut best: Option<Vec<u8>> = None;
    let target = policy.target_image_bytes.min(policy.max_image_bytes);
    for quality in JPEG_QUALITY_LADDER {
        if let Ok(encoded) = encode_jpeg(&rgb, quality) {
            if encoded.len() <= target {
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
        let smaller = DynamicImage::ImageRgb8(rgb)
            .resize(
                FALLBACK_DOWNSCALE_EDGE_PX,
                FALLBACK_DOWNSCALE_EDGE_PX,
                FilterType::Lanczos3,
            )
            .into_rgb8();
        for quality in [75_u8, 65_u8] {
            if let Ok(encoded) = encode_jpeg(&smaller, quality) {
                if encoded.len() <= target {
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
