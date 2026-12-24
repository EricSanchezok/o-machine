// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A display derivative is disposable. Never use it for original downloads,
//! upload optimization, or model input with its own format restrictions.

use super::{AnimationPolicy, DecodeBudget, RasterFormat, Resize};
use image::{DynamicImage, ImageFormat, codecs::jpeg::JpegEncoder};
use std::io::Cursor;

pub struct Preview {
    pub format: RasterFormat,
    pub bytes: Vec<u8>,
}

impl Preview {
    /// Admit only bounded, non-animated JPEG/PNG headers before a host passes
    /// a downloaded preview to its native renderer. This does not decode pixels.
    pub fn accepts_header(bytes: &[u8], mime: &str, max_edge: u32) -> bool {
        let format = match mime {
            "image/jpeg" => ImageFormat::Jpeg,
            "image/png" => ImageFormat::Png,
            _ => return false,
        };
        DecodeBudget {
            max_edge,
            max_bytes: 16 * 1024 * 1024,
        }
        .open(bytes, format, AnimationPolicy::Skip)
        .is_some()
    }
}

impl DecodeBudget {
    /// Fit a still into the consumer's display and transfer budgets. Opaque
    /// images (including opaque RGBA from a camera) need no alpha channel.
    pub fn preview(self, source: &[u8], max_edge: u32, max_bytes: usize) -> Option<Preview> {
        let pixels = self
            .decode(source, AnimationPolicy::Skip, Resize::Thumbnail(max_edge))?
            .pixels;
        let mut frame = if pixels.color().has_alpha() {
            let rgba = pixels.into_rgba8();
            if rgba.pixels().any(|p| p[3] != u8::MAX) {
                DynamicImage::ImageRgba8(rgba)
            } else {
                DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(rgba).into_rgb8())
            }
        } else {
            DynamicImage::ImageRgb8(pixels.into_rgb8())
        };
        let quality = if max_edge <= 384 { 76 } else { 86 };
        loop {
            let mut bytes = Vec::new();
            let format = if let Some(rgb) = frame.as_rgb8() {
                JpegEncoder::new_with_quality(&mut bytes, quality)
                    .encode_image(rgb)
                    .ok()?;
                RasterFormat::Jpeg
            } else {
                frame
                    .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
                    .ok()?;
                RasterFormat::Png
            };
            if bytes.len() <= max_bytes {
                return Some(Preview { format, bytes });
            }
            // High entropy and transparency can defeat lossless compression.
            // Reduce both dimensions proportionally, including thin strips.
            let edge = frame.width().max(frame.height());
            if edge <= 1 {
                return None;
            }
            let next = edge - edge.div_ceil(4);
            frame = frame.thumbnail(next, next);
        }
    }
}
