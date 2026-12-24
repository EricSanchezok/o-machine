// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{BUDGET, TestResult};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage, codecs::gif::GifEncoder};
use raster::{AnimationPolicy, RasterFormat, Resize};
use std::io::Cursor;

fn gif(frames: usize) -> Result<Vec<u8>, image::ImageError> {
    let mut bytes = Vec::new();
    let mut encoder = GifEncoder::new(&mut bytes);
    for color in [12, 215].into_iter().take(frames) {
        encoder.encode_frame(image::Frame::new(RgbaImage::from_pixel(
            2,
            2,
            Rgba([color, 0, 0, 255]),
        )))?;
    }
    drop(encoder);
    Ok(bytes)
}

fn apng() -> Result<Vec<u8>, png::EncodingError> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_animated(2, 0)?;
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&[12; 12])?;
    writer.write_image_data(&[215; 12])?;
    writer.finish()?;
    Ok(bytes)
}

fn chunk(bytes: &mut Vec<u8>, tag: [u8; 4], data: &[u8]) -> TestResult {
    bytes.extend(tag);
    bytes.extend(u32::try_from(data.len())?.to_le_bytes());
    bytes.extend(data);
    if !data.len().is_multiple_of(2) {
        bytes.push(0);
    }
    Ok(())
}

fn animated_webp(x: u8, width: u8) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut body = b"WEBP".to_vec();
    chunk(&mut body, *b"VP8X", &[2, 0, 0, 0, 1, 0, 0, 1, 0, 0])?;
    chunk(&mut body, *b"ANIM", &[0; 6])?;
    for color in [12, 215] {
        let mut encoded = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(2, 2, Rgba([color, 0, 0, 255])))
            .write_to(&mut encoded, ImageFormat::WebP)?;
        let mut frame = vec![x, 0, 0, 0, 0, 0, width - 1, 0, 0, 1, 0, 0, 100, 0, 0, 0];
        frame.extend(&encoded.into_inner()[12..]);
        chunk(&mut body, *b"ANMF", &frame)?;
    }
    let mut bytes = Vec::new();
    chunk(&mut bytes, *b"RIFF", &body)?;
    Ok(bytes)
}

#[test]
fn first_frame_decodes_but_does_not_pass_through_an_animation() -> TestResult {
    for source in [gif(2)?, animated_webp(0, 2)?, apng()?] {
        assert!(BUDGET.preview(&source, 32, 1024).is_none());
        let decoded = BUDGET
            .decode(&source, AnimationPolicy::FirstFrame, Resize::Thumbnail(32))
            .ok_or("missing first frame")?;
        assert_eq!(decoded.passthrough_format, None);
        assert_eq!(decoded.pixels.into_rgb8().get_pixel(0, 0)[0], 12);
    }
    let single = BUDGET
        .decode(&gif(1)?, AnimationPolicy::FirstFrame, Resize::Thumbnail(32))
        .ok_or("single-frame GIF")?;
    assert_eq!(single.passthrough_format, Some(RasterFormat::Gif));
    Ok(())
}

#[test]
fn animated_webp_checks_the_frame_rectangle_and_its_embedded_still_before_decode() -> TestResult {
    for (x, width, valid) in [(0, 2, true), (0, 1, false), (1, 2, false)] {
        let bytes = animated_webp(x, width)?;
        assert_eq!(
            BUDGET
                .open(&bytes, ImageFormat::WebP, AnimationPolicy::FirstFrame)
                .is_some(),
            valid
        );
    }
    Ok(())
}
