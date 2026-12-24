// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fixtures are synthetic red and blue halves encoded with Heifer 1.9:
//! 10-bit HEVC (single image and grid), and AV1 with a quarter-opaque right
//! half. The 12 MP alpha AVIF uses the same red and blue halves encoded by
//! libavif's avifenc (-s 9). The 4x4 grid reuses the primary AV1 color tile of
//! alpha.avif. No camera images, external assets or encoder dependencies.

use super::TestResult;
use image::{DynamicImage, GenericImageView, ImageFormat};
use raster::{AnimationPolicy, DecodeBudget, RasterFormat, Resize};
use std::io::Cursor;

const PHOTO: &[u8] = include_bytes!("../fixtures/photo.heic");
const GRID: &[u8] = include_bytes!("../fixtures/large.heic");
const TRANSPARENT: &[u8] = include_bytes!("../fixtures/alpha.avif");
const MOBILE: DecodeBudget = DecodeBudget {
    max_edge: 8192,
    max_bytes: 64 * 1024 * 1024,
};

#[test]
fn image_hints_round_trip_without_classifying_documents_or_movies() -> TestResult {
    for format in [
        RasterFormat::Jpeg,
        RasterFormat::Png,
        RasterFormat::WebP,
        RasterFormat::Gif,
        RasterFormat::Bmp,
        RasterFormat::Heic,
        RasterFormat::Heif,
        RasterFormat::Avif,
    ] {
        assert_eq!(RasterFormat::from_mime(format.mime()), Some(format));
        assert_eq!(
            RasterFormat::from_extension(format.extension()),
            Some(format)
        );
    }
    assert_eq!(
        RasterFormat::from_mime(" Image/JPG ; q=1"),
        Some(RasterFormat::Jpeg)
    );
    assert_eq!(
        RasterFormat::from_extension("JPEG"),
        Some(RasterFormat::Jpeg)
    );
    for bytes in [
        b"BM sample document".as_slice(),
        b"ftyp",
        b"1234ftypheic",
        b"\0\0\0\x0cftypheic\0\0\0\0",
        b"\0\0\0\x01ftyp\0\0\0\0\0\0\0\x10heic\0\0\0\0",
        b"<svg/>",
    ] {
        assert_eq!(RasterFormat::detect(bytes), None);
    }
    assert_eq!(
        RasterFormat::detect(b"\0\0\0\x01ftyp\0\0\0\0\0\0\0\x18heic\0\0\0\0"),
        Some(RasterFormat::Heic)
    );
    let mut prefix = PHOTO[..32].to_vec();
    for (brand, expected) in [
        (b"heic", Some(RasterFormat::Heic)),
        (b"heix", Some(RasterFormat::Heic)),
        (b"mif1", Some(RasterFormat::Heif)),
        (b"mif2", Some(RasterFormat::Heif)),
        (b"avif", Some(RasterFormat::Avif)),
        (b"isom", None),
        (b"hevc", None),
        (b"avis", None),
        (b"msf1", None),
    ] {
        prefix[8..12].copy_from_slice(brand);
        assert_eq!(RasterFormat::detect(&prefix), expected);
    }
    let mut bmp = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(32, 16).write_to(&mut bmp, ImageFormat::Bmp)?;
    assert_eq!(RasterFormat::detect(bmp.get_ref()), Some(RasterFormat::Bmp));
    let resized = MOBILE
        .decode(bmp.get_ref(), AnimationPolicy::Skip, Resize::Thumbnail(16))
        .ok_or("BMP decode")?;
    assert_eq!(resized.pixels.dimensions(), (16, 8));
    assert_eq!(resized.passthrough_format, None);
    Ok(())
}

#[test]
fn primary_image_rotation_is_applied_exactly_once() -> TestResult {
    let mut rotated = PHOTO.to_vec();
    // Substitute an irot property and padding of the same total length for
    // the optional color property. Keep all item offsets and indices intact.
    let start = rotated
        .windows(4)
        .position(|tag| tag == b"colr")
        .ok_or("color property")?
        - 4;
    rotated[start..start + 19].copy_from_slice(b"\0\0\0\x09irot\x01\0\0\0\x0afree\0\0");
    let image = MOBILE
        .decode(&rotated, AnimationPolicy::Skip, Resize::Thumbnail(128))
        .ok_or("rotated HEIC")?
        .pixels;
    assert_eq!(image.dimensions(), (64, 128));
    assert!(image.get_pixel(32, 16)[2] > 220);
    assert!(image.get_pixel(32, 112)[0] > 220);
    Ok(())
}

#[test]
fn heif_and_avif_preserve_geometry_and_alpha_without_raw_passthrough() -> TestResult {
    let mut generic = PHOTO.to_vec();
    generic[8..12].copy_from_slice(b"mif1");
    let fitted = MOBILE
        .decode(&generic, AnimationPolicy::FirstFrame, Resize::Lanczos3(384))
        .ok_or("generic HEIF")?;
    assert_eq!(fitted.pixels.dimensions(), (384, 192));
    assert_eq!(fitted.passthrough_format, None);
    let alpha = MOBILE
        .decode(TRANSPARENT, AnimationPolicy::Skip, Resize::Thumbnail(384))
        .ok_or("transparent AVIF")?;
    assert_eq!(alpha.pixels.dimensions(), (64, 48));
    assert_eq!(alpha.pixels.get_pixel(5, 5)[3], 255);
    assert!((60..=68).contains(&alpha.pixels.get_pixel(55, 5)[3]));
    assert_eq!(alpha.passthrough_format, None);
    Ok(())
}

#[test]
fn tiled_photos_fit_the_working_budget_and_invalid_limits_fail_closed() -> TestResult {
    // A HeifWriter 4x4 AV1 grid using the color plane from alpha.avif.
    // Full assembly requires 576 KiB under the decoder's working-set cap.
    let av1_grid = include_bytes!("../fixtures/grid.avif");
    let constrained = DecodeBudget {
        max_bytes: 256 * 1024,
        ..MOBILE
    };
    let tile = constrained
        .decode(av1_grid, AnimationPolicy::Skip, Resize::Thumbnail(64))
        .ok_or("bounded AV1 grid")?
        .pixels;
    assert_eq!(tile.dimensions(), (64, 48));
    for row in [0, 16, 31, 47] {
        assert!(tile.get_pixel(1, row)[0] > 220 && tile.get_pixel(10, row)[2] > 220);
    }
    let smaller = DecodeBudget {
        max_bytes: 16 * 1024 * 1024,
        ..MOBILE
    };
    let tile = smaller
        .decode(GRID, AnimationPolicy::Skip, Resize::Thumbnail(384))
        .ok_or("12 MP grid under a 16 MiB frame budget")?;
    assert_eq!(tile.pixels.dimensions(), (384, 288));
    for (bytes, budget, edge) in [
        (&PHOTO[..140], MOBILE, 128),
        (
            PHOTO,
            DecodeBudget {
                max_bytes: 1024,
                ..MOBILE
            },
            128,
        ),
        (
            PHOTO,
            DecodeBudget {
                max_bytes: 0,
                ..MOBILE
            },
            1,
        ),
        (
            GRID,
            DecodeBudget {
                max_edge: 2048,
                ..MOBILE
            },
            128,
        ),
        (
            GRID,
            DecodeBudget {
                max_bytes: 0,
                ..MOBILE
            },
            128,
        ),
        (TRANSPARENT, MOBILE, 0),
    ] {
        assert!(
            budget
                .decode(bytes, AnimationPolicy::Skip, Resize::Thumbnail(edge))
                .is_none()
        );
    }
    Ok(())
}
