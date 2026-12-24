// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded raster decoding shared by the server and companion apps. Consumers
//! own source byte limits, scheduling, target geometry and fallback.

mod encoding;
mod format;
mod heif;
mod preview;
mod webp;

use std::io::Cursor;

use image::codecs::{jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType,
    metadata::Orientation,
};
use zune_jpeg::zune_core::{bytestream::ZCursor, options::DecoderOptions};

pub use encoding::{JpegOptions, composite_rgba_on_white, encode_png};
pub use format::RasterFormat;
pub use preview::Preview;

/// Fit within the given longest edge without upscaling. The filter applies
/// to conventional rasters. HEIF uses the codec's integrated area reduction
/// so tiled photos can be decoded without allocating the whole canvas.
#[derive(Clone, Copy)]
pub enum Resize {
    Thumbnail(u32),
    Lanczos3(u32),
}

pub struct DecodedImage {
    pub pixels: DynamicImage,
    /// Set only when the original can represent the same upright frame at
    /// the requested size. The consumer still chooses its output formats.
    pub passthrough_format: Option<RasterFormat>,
}

/// Pixel output and codec working space have different costs. Enforce
/// both before requesting metadata or allocating a full image.
#[derive(Clone, Copy)]
pub struct DecodeBudget {
    /// Maximum width or height in pixels.
    pub max_edge: u32,
    /// Decoded byte ceiling, also charged for progressive JPEG work buffers.
    pub max_bytes: u64,
}

/// A preview or a photo optimizer must never silently flatten an animation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AnimationPolicy {
    /// Preserve the source file and skip still-image processing.
    Skip,
    /// Permit a representative frame for multimodal inference.
    FirstFrame,
}

impl DecodeBudget {
    /// Decode the actual bytes, never a filename or a provider's MIME hint.
    pub fn decode(
        self,
        bytes: &[u8],
        animation: AnimationPolicy,
        resize: Resize,
    ) -> Option<DecodedImage> {
        let edge = match resize {
            Resize::Thumbnail(edge) | Resize::Lanczos3(edge) => edge,
        }
        .min(self.max_edge);
        if edge == 0 {
            return None;
        }
        let format = RasterFormat::detect(bytes)?;
        let codec = match format {
            RasterFormat::Heic | RasterFormat::Heif | RasterFormat::Avif => {
                return Some(DecodedImage {
                    pixels: heif::decode(bytes, self, edge)?,
                    passthrough_format: None,
                });
            }
            RasterFormat::Jpeg => ImageFormat::Jpeg,
            RasterFormat::Png => ImageFormat::Png,
            RasterFormat::WebP => ImageFormat::WebP,
            RasterFormat::Bmp => ImageFormat::Bmp,
            RasterFormat::Gif => ImageFormat::Gif,
        };
        let (mut decoder, animated) = self.inspect(bytes, codec, animation)?;
        let orientation = decoder.orientation().ok()?;
        let (width, height) = decoder.dimensions();
        let mut pixels = DynamicImage::from_decoder(decoder).ok()?;
        let downscale = width.max(height) > edge;
        if downscale {
            pixels = match resize {
                Resize::Thumbnail(_) => pixels.thumbnail(edge, edge),
                Resize::Lanczos3(_) => pixels.resize(edge, edge, FilterType::Lanczos3),
            };
        }
        pixels.apply_orientation(orientation);
        Some(DecodedImage {
            pixels,
            passthrough_format: (!animated
                && !downscale
                && orientation == Orientation::NoTransforms)
                .then_some(format),
        })
    }

    /// Inspect a source under bounded metadata, dimension and output budgets.
    /// On rejection callers can still offer the unmodified file.
    pub fn open<'a>(
        self,
        bytes: &'a [u8],
        format: ImageFormat,
        animation: AnimationPolicy,
    ) -> Option<Box<dyn ImageDecoder + 'a>> {
        self.inspect(bytes, format, animation)
            .map(|(decoder, _)| decoder)
    }

    fn inspect<'a>(
        self,
        bytes: &'a [u8],
        format: ImageFormat,
        animation: AnimationPolicy,
    ) -> Option<(Box<dyn ImageDecoder + 'a>, bool)> {
        let mut limits = Limits::default();
        limits.max_image_width = Some(self.max_edge);
        limits.max_image_height = Some(self.max_edge);
        limits.max_alloc = Some(self.max_bytes);
        let input = Cursor::new(bytes);
        let mut animated = false;
        let decoder: Box<dyn ImageDecoder + '_> = match format {
            ImageFormat::Png => {
                let decoder = PngDecoder::with_limits(input, limits).ok()?;
                animated = decoder.is_apng().ok()?;
                Box::new(decoder)
            }
            ImageFormat::Jpeg => {
                self.check_jpeg_budget(bytes)?;
                let mut decoder = JpegDecoder::new(input).ok()?;
                decoder.set_limits(limits).ok()?;
                Box::new(decoder)
            }
            ImageFormat::WebP => {
                webp::check_container(bytes, self)?;
                let decoder = WebPDecoder::new(input).ok()?;
                animated = decoder.has_animation();
                Box::new(decoder)
            }
            ImageFormat::Gif if animation == AnimationPolicy::Skip => return None,
            ImageFormat::Bmp | ImageFormat::Gif => {
                if format == ImageFormat::Gif {
                    // Scan headers only, retaining passthrough for a verified
                    // single-frame GIF on models that actually accept it.
                    let mut options = gif::DecodeOptions::new();
                    options.skip_frame_decoding(true);
                    let mut headers = options.read_info(bytes).ok()?;
                    headers.next_frame_info().ok()??;
                    animated = headers.next_frame_info().ok()?.is_some();
                }
                let mut reader = ImageReader::with_format(input, format);
                reader.limits(limits);
                Box::new(reader.into_decoder().ok()?)
            }
            _ => return None,
        };
        let (width, height) = decoder.dimensions();
        if animated && animation == AnimationPolicy::Skip {
            return None;
        }
        self.check_dimensions(width, height)?;
        (decoder.total_bytes() <= self.max_bytes).then_some((decoder, animated))
    }

    fn check_dimensions(self, width: u32, height: u32) -> Option<()> {
        let pixels = u64::from(width) * u64::from(height);
        (pixels != 0 && width.max(height) <= self.max_edge && pixels <= self.max_bytes / 4)
            .then_some(())
    }

    fn check_jpeg_budget(self, bytes: &[u8]) -> Option<()> {
        let options = DecoderOptions::default()
            .set_strict_mode(false)
            .set_max_width(self.max_edge as usize)
            .set_max_height(self.max_edge as usize);
        let mut header = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
        header.decode_headers().ok()?;
        let info = header.info()?;
        if info.sof.is_progressive() {
            // Progressive scans retain coefficients as well as output pixels.
            // Reserve room for padded blocks and multiple coefficient planes.
            let pixels = u64::from(info.width).next_multiple_of(32)
                * u64::from(info.height).next_multiple_of(32);
            let bytes_per_pixel = 4 + 4 * u64::from(info.components).max(2);
            if pixels > self.max_bytes / bytes_per_pixel {
                return None;
            }
        }
        Some(())
    }
}
