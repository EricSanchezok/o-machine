// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Use generated containers so the tests exercise codec detection as well as MIME selection.

use super::fixtures::TestResult;
use image::{
    ImageEncoder, ImageFormat,
    codecs::{
        jpeg::JpegEncoder,
        webp::{WebPDecoder, WebPEncoder},
    },
};
use o_machine_roamie_core::{
    contract::identifiers::{LocalAttachmentId, LocalMessageId},
    runtime::prepare_photo,
    storage::StagedAttachment,
};
use std::io::Cursor;

fn photo(content: Vec<u8>, mime: &str) -> TestResult<StagedAttachment> {
    Ok(StagedAttachment {
        local_message_id: LocalMessageId::new(1)?,
        attachment_id: LocalAttachmentId::new(2)?,
        content,
        name: Some("photo.original".into()),
        mime: mime.into(),
    })
}

fn png(alpha: bool, animated: bool) -> TestResult<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 3072, 32);
        encoder.set_color(if alpha {
            png::ColorType::Rgba
        } else {
            png::ColorType::Rgb
        });
        encoder.set_compression(png::Compression::NoCompression);
        if animated {
            encoder.set_animated(2, 0)?;
        }
        let mut writer = encoder.write_header()?;
        let len = 3072 * 32 * if alpha { 4 } else { 3 };
        writer.write_image_data(&vec![123; len])?;
        if animated {
            writer.write_image_data(&vec![42; len])?;
        }
        writer.finish()?;
    }
    Ok(bytes)
}

#[tokio::test]
async fn resized_photos_preserve_alpha_and_update_file_type_and_name() -> TestResult {
    for (alpha, format, name) in [
        (true, ImageFormat::Png, "photo.png"),
        (false, ImageFormat::Jpeg, "photo.jpg"),
    ] {
        let source = png(alpha, false)?;
        let original_size = source.len();
        let result = prepare_photo(photo(source, "image/png")?).await?;
        assert!(result.content.len() < original_size);
        assert_eq!(result.mime, format.to_mime_type());
        assert_eq!(result.name.as_deref(), Some(name));
        assert_eq!(image::guess_format(&result.content)?, format);
        let decoded = image::load_from_memory(&result.content)?;
        assert_eq!(decoded.width(), 2048);
        assert_eq!(decoded.color().has_alpha(), alpha);
        if alpha {
            assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0[3], 123);
        }
        assert_eq!(result.attachment_id.get(), 2);
    }
    Ok(())
}

#[tokio::test]
async fn reencoded_photo_uses_a_safe_basename_without_inventing_an_absent_name() -> TestResult {
    for (name, expected) in [
        (Some(".png"), Some("photo.jpg")),
        (Some("dir/"), Some("photo.jpg")),
        (Some(r"C:\album\   .png"), Some("photo.jpg")),
        (Some("dir/summer.trip.png"), Some("summer.trip.jpg")),
        (None, None),
    ] {
        let mut input = photo(png(false, false)?, "image/png")?;
        input.name = name.map(str::to_owned);
        let encoded = prepare_photo(input).await?;
        assert_eq!(encoded.mime, "image/jpeg");
        assert_eq!(encoded.name.as_deref(), expected);
    }
    Ok(())
}

#[tokio::test]
async fn jpeg_orientation_is_applied_before_dropping_the_metadata() -> TestResult {
    let mut source = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut source, 100);
    // Little-endian TIFF with one Orientation tag, value 6 (90 degrees clockwise).
    encoder.set_exif_metadata(vec![
        73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ])?;
    encoder.encode(
        &vec![100; 3072 * 32 * 3],
        3072,
        32,
        image::ExtendedColorType::Rgb8,
    )?;
    let result = prepare_photo(photo(source, "image/jpeg")?).await?;
    let decoded = image::load_from_memory(&result.content)?;
    assert_eq!(decoded.height(), 2048);
    assert!(decoded.width() < decoded.height());
    Ok(())
}

fn riff_chunk(out: &mut Vec<u8>, tag: [u8; 4], bytes: &[u8]) -> TestResult {
    out.extend_from_slice(&tag);
    out.extend_from_slice(&u32::try_from(bytes.len())?.to_le_bytes());
    out.extend_from_slice(bytes);
    if bytes.len() % 2 == 1 {
        out.push(0);
    }
    Ok(())
}

fn animated_webp() -> TestResult<Vec<u8>> {
    let mut body = b"WEBP".to_vec();
    // Canvas and frame rectangles store width and height minus one (3072 by 32).
    let dimensions = [255, 11, 0, 31, 0, 0];
    let mut header = vec![2, 0, 0, 0];
    header.extend(dimensions);
    riff_chunk(&mut body, *b"VP8X", &header)?;
    riff_chunk(&mut body, *b"ANIM", &[0; 6])?;
    for shade in [42, 123] {
        let mut still = Vec::new();
        WebPEncoder::new_lossless(&mut still).write_image(
            &vec![shade; 3072 * 32 * 3],
            3072,
            32,
            image::ExtendedColorType::Rgb8,
        )?;
        let mut frame = vec![0; 6];
        frame.extend(dimensions);
        frame.extend([100, 0, 0, 0]);
        frame.extend_from_slice(&still[12..]);
        riff_chunk(&mut body, *b"ANMF", &frame)?;
    }
    let mut bytes = Vec::new();
    riff_chunk(&mut bytes, *b"RIFF", &body)?;
    assert!(WebPDecoder::new(Cursor::new(&bytes))?.has_animation());
    Ok(bytes)
}

fn animated_gif() -> Vec<u8> {
    // Two 1x1 frames sharing a black and white palette.
    let mut bytes = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
    for pixel in [0x44, 0x4c] {
        bytes.extend([0x21, 0xf9, 4, 0, 10, 0, 0, 0]);
        bytes.extend([0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, pixel, 1, 0]);
    }
    bytes.push(0x3b);
    bytes
}

#[tokio::test]
async fn animations_mislabeled_and_unsupported_files_remain_byte_exact() -> TestResult {
    for (mime, bytes) in [
        ("image/png", png(false, true)?),
        ("image/webp", animated_webp()?),
        ("image/gif", animated_gif()),
        ("image/jpeg", png(false, false)?),
        ("image/png", b"corrupt".to_vec()),
        ("image/heic", vec![1, 2, 3]),
    ] {
        let result = prepare_photo(photo(bytes.clone(), mime)?).await?;
        assert_eq!(result.content, bytes);
        assert_eq!(result.name.as_deref(), Some("photo.original"));
        assert_eq!(result.mime, mime);
    }
    Ok(())
}

#[tokio::test]
async fn still_previews_never_replace_animations_with_one_frame() -> TestResult {
    for bytes in [png(false, true)?, animated_webp()?, animated_gif()] {
        assert_eq!(
            o_machine_roamie_core::runtime::photo_thumbnail(bytes).await?,
            None
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_local_draft_can_exceed_the_automatic_download_limit() -> TestResult {
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2048, 1536).write_to(&mut encoded, image::ImageFormat::Bmp)?;
    let bytes = encoded.into_inner();
    assert!(bytes.len() > 8 * 1024 * 1024);
    let tile = o_machine_roamie_core::runtime::photo_thumbnail(bytes)
        .await?
        .ok_or("local draft thumbnail")?;
    assert_eq!(image::load_from_memory(&tile)?.width(), 384);
    Ok(())
}

#[tokio::test]
async fn deep_color_thumbnails_fit_the_negotiated_read_budget() -> TestResult {
    let mut image = image::DynamicImage::new_rgba16(384, 384);
    let pixels = image.as_mut_rgba16().ok_or("missing rgba16 image")?;
    let mut state = 7_u32;
    for value in pixels.as_mut() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *value = u16::try_from(state >> 16)?;
    }
    let mut encoded = Cursor::new(Vec::new());
    image.write_to(&mut encoded, ImageFormat::Png)?;
    assert!(encoded.get_ref().len() > sdk::BlobPreview::Thumbnail.max_bytes());
    let tile = o_machine_roamie_core::runtime::photo_thumbnail(encoded.into_inner())
        .await?
        .ok_or("missing tile")?;
    assert!(tile.len() <= sdk::BlobPreview::Thumbnail.max_bytes());
    let decoded = image::load_from_memory(&tile)?;
    assert_eq!(decoded.color(), image::ColorType::Rgba8);
    assert_eq!(decoded.width(), 384);
    Ok(())
}
