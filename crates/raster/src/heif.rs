// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The primary still is decoded directly to a fitted sRGB frame. The codec
//! applies HEIF crop, rotation and mirror properties in container order.

use super::DecodeBudget;
use heifer::{Options, PreviewOptions};
use image::{DynamicImage, RgbaImage};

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
    let frame = heifer::decode_preview_rgba8(bytes, &preview).ok()?;
    budget.check_dimensions(frame.width, frame.height)?;
    if frame.width.max(frame.height) > edge {
        return None;
    }
    RgbaImage::from_raw(frame.width, frame.height, frame.data).map(DynamicImage::ImageRgba8)
}
