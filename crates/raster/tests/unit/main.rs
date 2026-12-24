// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Regression tests exercise admission before allocating a frame.

mod animation;
mod stills;

use std::io::Cursor;

use image::{DynamicImage, ImageFormat};
use raster::{AnimationPolicy, DecodeBudget};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const BUDGET: DecodeBudget = DecodeBudget {
    max_edge: 1024,
    max_bytes: 256 * 1024,
};

#[test]
fn truncated_webp_and_excessive_metadata_are_rejected_before_orientation() -> TestResult {
    let mut encoded = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(16, 16).write_to(&mut encoded, ImageFormat::WebP)?;
    let mut bytes = encoded.into_inner();
    let open = |bytes: &[u8]| {
        BUDGET
            .open(bytes, ImageFormat::WebP, AnimationPolicy::Skip)
            .is_some()
    };
    assert!(open(&bytes));
    let mut truncated = bytes.clone();
    truncated.pop();
    assert!(!open(&truncated));
    for length in [32_u32, 1_048_577] {
        let start = bytes.len();
        bytes.extend_from_slice(b"EXIF");
        bytes.extend_from_slice(&length.to_le_bytes());
        if length > 32 {
            bytes.resize(bytes.len() + length as usize + 1, 0);
        }
        let riff_size = u32::try_from(bytes.len() - 8)?;
        bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
        assert!(!open(&bytes));
        bytes.truncate(start);
    }
    Ok(())
}

#[test]
fn progressive_scans_have_a_separate_working_set_cost() -> TestResult {
    // Generated with cjpeg -progressive from a solid 64 x 64 gray PGM.
    let bytes = include_bytes!("progressive.jpg");
    let tight = DecodeBudget {
        max_bytes: 64 * 64 * 4,
        ..BUDGET
    };
    assert!(
        tight
            .open(bytes, ImageFormat::Jpeg, AnimationPolicy::Skip)
            .is_none()
    );
    let decoder = BUDGET
        .open(bytes, ImageFormat::Jpeg, AnimationPolicy::Skip)
        .ok_or("regular progressive photo")?;
    assert_eq!(DynamicImage::from_decoder(decoder)?.width(), 64);
    Ok(())
}

#[test]
fn decoded_depth_and_pixel_limits_both_apply() -> TestResult {
    for (source, allowed) in [
        (DynamicImage::new_rgba8(256, 256), true),
        (DynamicImage::new_rgba16(256, 256), false),
        (DynamicImage::new_luma8(257, 256), false),
        (DynamicImage::new_luma8(1025, 1), false),
    ] {
        let mut encoded = Cursor::new(Vec::new());
        source.write_to(&mut encoded, ImageFormat::Png)?;
        assert_eq!(
            BUDGET
                .open(encoded.get_ref(), ImageFormat::Png, AnimationPolicy::Skip)
                .is_some(),
            allowed
        );
    }
    Ok(())
}
