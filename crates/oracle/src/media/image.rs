// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust image pre-flight validation, EXIF orientation normalization, long-edge resizing, and
//! alpha-aware JPEG/PNG progressive compression.

use image::{DynamicImage, RgbImage, codecs::png::CompressionType, imageops::FilterType};
use proto::Bytes;
use proto::oracle::MediaPolicy;
use raster::{
    AnimationPolicy, DecodeBudget, JpegOptions, RasterFormat, Resize, composite_rgba_on_white,
    encode_png,
};

use crate::media::cache::CompiledAsset;

/// Hard pre-fetch guard for raw source images before decoding into RAM (`32 MiB`).
pub(crate) const MAX_DECODE_SOURCE_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

// Include room for a 12 MP primary plus auxiliary alpha and transformations.
const HEIF_GRAPH_BYTES: u64 = 160 * 1024 * 1024;
const IMAGE_FRAME_BYTES: u64 = 128 * 1024 * 1024;
const JPEG: JpegOptions = JpegOptions {
    qualities: [85, 75, 65],
    fallback_edge: 1024,
    fallback_filter: FilterType::Lanczos3,
};

/// Prefer unchanged native bytes when the current model accepts them. All
/// other stills are encoded from the source, independently of UI renditions.
pub(super) fn compile_image(
    raw: Bytes,
    max_edge_px: u32,
    outputs: &[RasterFormat],
    policy: &MediaPolicy,
) -> CompiledAsset {
    let budget = DecodeBudget {
        max_edge: 16_384,
        max_bytes: if RasterFormat::detect(&raw).is_some_and(RasterFormat::is_heif) {
            HEIF_GRAPH_BYTES
        } else {
            IMAGE_FRAME_BYTES
        },
    };
    let Some(decoded) = budget.decode(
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
        return compile_jpeg(image.into_rgb8(), policy);
    }
    let rgba = image.into_rgba8();
    let transparent = rgba.pixels().any(|pixel| pixel[3] < u8::MAX);
    if (transparent || !allow_jpeg)
        && outputs.contains(&RasterFormat::Png)
        && let Ok(png) = encode_png(&rgba, CompressionType::Default)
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
    compile_jpeg(rgb, policy)
}

fn compile_jpeg(rgb: RgbImage, policy: &MediaPolicy) -> CompiledAsset {
    let target = policy.target_image_bytes.min(policy.max_image_bytes);
    match JPEG.encode(rgb, target) {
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
