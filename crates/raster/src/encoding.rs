// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared encoders. The caller owns output format, quality and byte policy.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder as _, Rgb, RgbImage, RgbaImage};

pub fn composite_rgba_on_white(rgba: &RgbaImage) -> RgbImage {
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

pub fn encode_png(
    rgba: &RgbaImage,
    compression: CompressionType,
) -> Result<Vec<u8>, image::ImageError> {
    let (w, h) = rgba.dimensions();
    let mut buf = Vec::new();
    let encoder = PngEncoder::new_with_quality(&mut buf, compression, PngFilterType::Adaptive);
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

/// Try larger, sharper candidates first. The smallest candidate is returned
/// if the soft target is unreachable. Only the caller knows the hard limit.
pub struct JpegOptions {
    pub qualities: [u8; 3],
    pub fallback_edge: u32,
    pub fallback_filter: FilterType,
}

impl JpegOptions {
    pub fn encode(&self, mut rgb: RgbImage, target_bytes: usize) -> Option<Vec<u8>> {
        let mut smallest: Option<Vec<u8>> = None;
        for (edge, qualities) in [
            (None, self.qualities.as_slice()),
            (Some(self.fallback_edge), &[75, 65][..]),
        ] {
            if let Some(edge) = edge {
                if edge == 0 || rgb.width().max(rgb.height()) <= edge {
                    break;
                }
                rgb = DynamicImage::ImageRgb8(rgb)
                    .resize(edge, edge, self.fallback_filter)
                    .into_rgb8();
            }
            for &quality in qualities {
                let Ok(bytes) = encode_jpeg(&rgb, quality) else {
                    continue;
                };
                if bytes.len() <= target_bytes {
                    return Some(bytes);
                }
                if smallest
                    .as_ref()
                    .is_none_or(|previous| bytes.len() < previous.len())
                {
                    smallest = Some(bytes);
                }
            }
        }
        smallest
    }
}
