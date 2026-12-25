// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::io::Cursor;

use bytes::Bytes;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageEncoder as _, ImageReader, Rgba, RgbaImage};
use o_machine_homie_core::runtime::{
    MAX_CLIENT_IMAGE_EDGE_PX, TARGET_CLIENT_IMAGE_BYTES, is_compressible_raster_mime,
    optimize_image_for_upload, sync_filename_extension,
};

use crate::TestResult;

fn encode_synthetic_rgba_png(width: u32, height: u32, transparent_corner: bool) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    let mut state: u32 = 0x9E37_79B9;
    for (x, y, px) in img.enumerate_pixels_mut() {
        // Low-frequency smooth color blocks with mild per-pixel jitter stay above 1 MiB as fast
        // PNG while compressing well below half size as JPEG.
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let jitter = u8::try_from((state >> 24) & 0x3F).unwrap_or(0);
        let r = u8::try_from((x / 4 + y / 4) % 192)
            .unwrap_or(0)
            .saturating_add(jitter);
        let g = u8::try_from((x / 3 + y / 5) % 192)
            .unwrap_or(0)
            .saturating_add(jitter >> 1);
        let b = u8::try_from((x / 5 + y / 3) % 192)
            .unwrap_or(0)
            .saturating_add(jitter >> 2);
        let a = if transparent_corner && x < 24 && y < 24 {
            0
        } else {
            255
        };
        *px = Rgba([r, g, b, a]);
    }
    let mut buf = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::NoFilter);
    let _ = encoder.write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgba8);
    buf
}

#[test]
fn large_opaque_retina_png_downscales_to_jpeg_and_syncs_extension() -> TestResult {
    // Minimal noisy opaque PNG exceeding 2048px long-edge and 1 MiB target.
    let raw = encode_synthetic_rgba_png(2_100, 280, false);
    assert!(raw.len() > TARGET_CLIENT_IMAGE_BYTES);

    let prepared = optimize_image_for_upload(
        Bytes::from(raw.clone()),
        "image/png",
        Some("Capso Screenshot.png".to_owned()),
    );
    assert!(prepared.compressed);
    assert_eq!(prepared.mime, "image/jpeg");
    assert_eq!(prepared.name.as_deref(), Some("Capso Screenshot.jpg"));
    assert!(prepared.bytes.len() < raw.len() / 2);
    assert!(prepared.bytes.len() <= TARGET_CLIENT_IMAGE_BYTES);

    let decoded = ImageReader::new(Cursor::new(prepared.bytes.as_ref()))
        .with_guessed_format()?
        .decode()?;
    assert!(decoded.width().max(decoded.height()) <= MAX_CLIENT_IMAGE_EDGE_PX);
    Ok(())
}

#[test]
fn small_upright_png_passes_through_losslessly_without_reencoding() {
    let raw = encode_synthetic_rgba_png(120, 80, false);
    let prepared = optimize_image_for_upload(
        Bytes::from(raw.clone()),
        "image/png",
        Some("tiny.png".to_owned()),
    );
    assert!(!prepared.compressed);
    assert_eq!(prepared.mime, "image/png");
    assert_eq!(prepared.name.as_deref(), Some("tiny.png"));
    assert_eq!(prepared.bytes.as_ref(), raw.as_slice());
}

#[test]
fn transparent_png_preserves_alpha_under_budget_and_falls_back_when_oversized() -> TestResult {
    // Modest transparent image exceeding 2048px compresses cleanly as resized PNG under 1 MiB.
    let mut clean_alpha = RgbaImage::from_pixel(2_100, 64, Rgba([40, 120, 200, 255]));
    for y in 0..24 {
        for x in 0..24 {
            clean_alpha.put_pixel(x, y, Rgba([0, 0, 0, 0]));
        }
    }
    let mut small_alpha_png = Vec::new();
    PngEncoder::new_with_quality(
        &mut small_alpha_png,
        CompressionType::Fast,
        FilterType::NoFilter,
    )
    .write_image(
        clean_alpha.as_raw(),
        2_100,
        64,
        image::ExtendedColorType::Rgba8,
    )?;
    let kept_png = optimize_image_for_upload(
        Bytes::from(small_alpha_png),
        "image/png",
        Some("badge.png".to_owned()),
    );
    assert!(kept_png.compressed);
    assert_eq!(kept_png.mime, "image/png");
    assert_eq!(kept_png.name.as_deref(), Some("badge.png"));
    assert!(kept_png.bytes.len() <= TARGET_CLIENT_IMAGE_BYTES);

    // Noisy transparent capture exceeding 1 MiB even as resized PNG composites onto white and
    // compresses to JPEG.
    let huge_alpha = encode_synthetic_rgba_png(2_100, 280, true);
    assert!(huge_alpha.len() > TARGET_CLIENT_IMAGE_BYTES);
    let fallback_jpg = optimize_image_for_upload(
        Bytes::from(huge_alpha.clone()),
        "image/png",
        Some("window.png".to_owned()),
    );
    assert!(fallback_jpg.compressed);
    assert_eq!(fallback_jpg.mime, "image/jpeg");
    assert_eq!(fallback_jpg.name.as_deref(), Some("window.jpg"));
    assert!(fallback_jpg.bytes.len() < huge_alpha.len() / 2);
    Ok(())
}

#[test]
fn non_compressible_mimes_and_extension_sync_behave_deterministically() {
    assert!(is_compressible_raster_mime("image/png"));
    assert!(is_compressible_raster_mime(" IMAGE/PnG ; name=photo"));
    assert!(is_compressible_raster_mime("image/jpeg"));
    assert!(is_compressible_raster_mime("image/webp"));
    assert!(is_compressible_raster_mime("image/bmp"));
    assert!(!is_compressible_raster_mime("image/gif"));
    assert!(!is_compressible_raster_mime("image/svg+xml"));
    assert!(!is_compressible_raster_mime("application/pdf"));

    let raw_gif = Bytes::from_static(b"GIF89a-demo-payload");
    let gif_out = optimize_image_for_upload(raw_gif.clone(), "image/gif", Some("cat.gif".into()));
    assert!(!gif_out.compressed);
    assert_eq!(gif_out.bytes, raw_gif);
    assert_eq!(gif_out.name.as_deref(), Some("cat.gif"));

    assert_eq!(
        sync_filename_extension("photo.PNG", "image/jpeg"),
        "photo.jpg"
    );
    assert_eq!(
        sync_filename_extension("photo.jpeg", "image/jpeg"),
        "photo.jpeg"
    );
    assert_eq!(
        sync_filename_extension("no_ext", "image/jpeg"),
        "no_ext.jpg"
    );
    assert_eq!(
        sync_filename_extension("my.v2.shot.png", "image/jpeg"),
        "my.v2.shot.jpg"
    );

    // Corrupted image bytes must fail soft and pass through untouched without panicking.
    let corrupt = Bytes::from_static(b"\x89PNG\r\n\x1a\nnot-a-valid-png-body");
    let corrupt_out =
        optimize_image_for_upload(corrupt.clone(), "image/png", Some("broken.png".to_owned()));
    assert!(!corrupt_out.compressed);
    assert_eq!(corrupt_out.bytes, corrupt);

    // Animated WebP (`VP8X` with animation flag 0x02) must pass through untouched.
    let mut anim_webp = Vec::new();
    anim_webp.extend_from_slice(b"RIFF");
    anim_webp.extend_from_slice(&22u32.to_le_bytes());
    anim_webp.extend_from_slice(b"WEBP");
    anim_webp.extend_from_slice(b"VP8X");
    anim_webp.extend_from_slice(&10u32.to_le_bytes());
    anim_webp.push(0x02); // animation flag
    anim_webp.extend_from_slice(&[0u8; 9]);
    let anim_webp_bytes = Bytes::from(anim_webp);
    let anim_out = optimize_image_for_upload(
        anim_webp_bytes.clone(),
        "image/webp",
        Some("anim.webp".to_owned()),
    );
    assert!(!anim_out.compressed);
    assert_eq!(anim_out.bytes, anim_webp_bytes);

    // APNG (`acTL` chunk before `IDAT`) must pass through untouched.
    let mut apng = Vec::new();
    apng.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    apng.extend_from_slice(&0u32.to_be_bytes());
    apng.extend_from_slice(b"acTL");
    apng.extend_from_slice(&0u32.to_be_bytes());
    let apng_bytes = Bytes::from(apng);
    let apng_out =
        optimize_image_for_upload(apng_bytes.clone(), "image/png", Some("anim.png".to_owned()));
    assert!(!apng_out.compressed);
    assert_eq!(apng_out.bytes, apng_bytes);
}
