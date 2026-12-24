// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The primary still is decoded directly to a fitted sRGB frame. The codec
//! applies HEIF crop, rotation and mirror properties in container order.

use super::DecodeBudget;
use heifer::{ImageInfo, Options, PreviewOptions, Region};
use image::{DynamicImage, GenericImage, RgbaImage, imageops};

// A tiled photo can be much larger than one frame. Bound the total work
// independently of how many tiles happen to be in memory.
const MAX_CANVAS_PIXELS: u64 = 64 * 1024 * 1024;
// Heifer 1.9 accumulates four channels and one count per output pixel.
// Include the final RGBA frame. Wider sums occur only for tiny outputs.
const GRID_BYTES_PER_OUTPUT_PIXEL: u64 = 5 * 4 + 4;

pub(super) fn decode(bytes: &[u8], budget: DecodeBudget, edge: u32) -> Option<DynamicImage> {
    let info = heifer::read_info(bytes).ok()?;
    let pixels = u64::from(info.width) * u64::from(info.height);
    if !info.has_primary_image
        || info.has_sequence
        || info.width.max(info.height) > budget.max_edge
        || !(1..=MAX_CANVAS_PIXELS).contains(&pixels)
    {
        return None;
    }
    let grid = &info.item_type.0 == b"grid";
    let edge = if grid && !info.has_alpha {
        edge.min(u32::try_from((budget.max_bytes / GRID_BYTES_PER_OUTPUT_PIXEL).isqrt()).ok()?)
    } else {
        edge
    };
    // Both zero limits mean "unlimited" in the codec.
    if edge == 0 || budget.max_bytes < 4 {
        return None;
    }
    let mut options = Options::new()
        .with_max_threads(1)
        .with_max_pixels(budget.max_bytes / 4)
        .with_fallback_to_coded_color(true);
    // Derived images can retain multiple buffers. Apply the codec's
    // conservative graph limit only where those buffers are needed.
    if grid || info.has_alpha || matches!(&info.item_type.0, b"iovl" | b"iden") {
        options = options.with_max_memory_bytes(budget.max_bytes);
    }
    let preview = PreviewOptions::new(edge, edge)
        .with_max_canvas_pixels(MAX_CANVAS_PIXELS)
        .with_decode_options(options);
    let frame = match heifer::decode_preview_rgba8(bytes, &preview) {
        Ok(frame) => frame,
        // Heifer 1.9 streams plain HEVC grids but tries to assemble a full
        // AV1 grid. Its region decoder handles both under the original cap.
        Err(_) if grid && !info.has_alpha && pixels > budget.max_bytes / 12 => {
            return grid_preview(bytes, &info, edge, budget, options);
        }
        Err(_) => return None,
    };
    budget.check_dimensions(frame.width, frame.height)?;
    if frame.width.max(frame.height) > edge {
        return None;
    }
    RgbaImage::from_raw(frame.width, frame.height, frame.data).map(DynamicImage::ImageRgba8)
}

// The source can be larger than the decoded frame allowance. Map consecutive
// output rows to disjoint source strips and fit each strip into the remaining
// budget. Only the region decoder knows how to apply crop and rotation.
fn grid_preview(
    bytes: &[u8],
    info: &ImageInfo,
    edge: u32,
    budget: DecodeBudget,
    options: Options,
) -> Option<DynamicImage> {
    let longest = info.width.max(info.height);
    let fit = |dimension: u32| {
        let scaled = u64::from(dimension) * u64::from(edge.min(longest));
        u32::try_from((scaled + u64::from(longest / 2)) / u64::from(longest))
            .ok()
            .map(|n| n.max(1))
    };
    let width = fit(info.width)?;
    let height = fit(info.height)?;
    budget.check_dimensions(width, height)?;
    // Allow one complete output plus a resized strip. Heifer charges
    // 12 bytes per decoded RGBA8 pixel for derived-image working buffers.
    let available = budget
        .max_bytes
        .checked_sub(8 * u64::from(width) * u64::from(height))?;
    let rows = available / (12 * u64::from(info.width));
    let strip_height = u32::try_from(
        (rows.min(u64::from(info.height)) * u64::from(height)) / u64::from(info.height),
    )
    .ok()?;
    if strip_height == 0 || height.div_ceil(strip_height) > 32 {
        return None;
    }
    let options = options.with_max_memory_bytes(available);
    let mut output = RgbaImage::new(width, height);
    let mut top = 0;
    let mut source_top = 0;
    while top < height {
        let bottom = top.saturating_add(strip_height).min(height);
        let source_bottom =
            u32::try_from(u64::from(bottom) * u64::from(info.height) / u64::from(height)).ok()?;
        let region = Region::new(0, source_top, info.width, source_bottom - source_top);
        let decoded = heifer::decode_region_srgb_rgba8(bytes, region, &options).ok()?;
        if (decoded.width, decoded.height) != (region.width, region.height) {
            return None;
        }
        let strip = RgbaImage::from_raw(decoded.width, decoded.height, decoded.data)?;
        output
            .copy_from(&imageops::thumbnail(&strip, width, bottom - top), 0, top)
            .ok()?;
        top = bottom;
        source_top = source_bottom;
    }
    Some(DynamicImage::ImageRgba8(output))
}
