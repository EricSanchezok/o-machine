// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Inspect the complete RIFF tree before the decoder reads metadata or
//! allocates frame buffers. Dimensions in a VP8 bitstream, ANMF rectangle
//! and VP8X canvas are independent declarations. See the WebP RIFF spec:
//! <https://developers.google.com/speed/webp/docs/riff_container>.

use super::DecodeBudget;

const MAX_METADATA_BYTES: usize = 1024 * 1024;
type Dimensions = (u32, u32);

pub(super) fn check_container(bytes: &[u8], budget: DecodeBudget) -> Option<()> {
    let (header, mut remaining) = bytes.split_at_checked(12)?;
    if &header[..4] != b"RIFF"
        || &header[8..] != b"WEBP"
        || u32::from_le_bytes(header[4..8].try_into().ok()?) as usize != bytes.len() - 8
    {
        return None;
    }

    let mut canvas = None;
    let mut animated = false;
    let mut has_image = false;
    while !remaining.is_empty() {
        let (tag, payload) = next_chunk(&mut remaining)?;
        match tag {
            b"EXIF" | b"ICCP" | b"XMP " if payload.len() > MAX_METADATA_BYTES => return None,
            b"VP8X" => {
                if canvas.is_some() || has_image || payload.len() != 10 {
                    return None;
                }
                animated = payload[0] & 2 != 0;
                let size = dimensions(&payload[4..])?;
                budget.check_dimensions(size.0, size.1)?;
                canvas = Some(size);
            }
            b"ANMF" => {
                if !animated {
                    return None;
                }
                check_frame(payload, canvas?)?;
                has_image = true;
            }
            b"VP8 " | b"VP8L" => {
                let size = bitstream_size(tag, payload)?;
                if animated || has_image || canvas.is_some_and(|expected| expected != size) {
                    return None;
                }
                budget.check_dimensions(size.0, size.1)?;
                has_image = true;
            }
            _ => {}
        }
    }
    has_image.then_some(())
}

fn check_frame(payload: &[u8], canvas: Dimensions) -> Option<()> {
    let (header, mut chunks) = payload.split_at_checked(16)?;
    let x = 2 * u24(header)?;
    let y = 2 * u24(&header[3..])?;
    let (width, height) = dimensions(&header[6..])?;
    // The canvas has already been admitted under the pixel and byte limits.
    if x + width > canvas.0 || y + height > canvas.1 {
        return None;
    }
    let (tag, data) = next_chunk(&mut chunks)?;
    let (tag, data) = if tag == b"ALPH" {
        let (tag, data) = next_chunk(&mut chunks)?;
        if tag != b"VP8 " {
            return None;
        }
        (tag, data)
    } else {
        (tag, data)
    };
    if bitstream_size(tag, data)? != (width, height) {
        return None;
    }
    // Extension chunks may follow an image, but never a second frame payload.
    while !chunks.is_empty() {
        let (tag, _) = next_chunk(&mut chunks)?;
        if matches!(tag, b"ALPH" | b"VP8 " | b"VP8L" | b"ANMF" | b"VP8X") {
            return None;
        }
    }
    Some(())
}

fn next_chunk<'a>(bytes: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    let (header, body) = bytes.split_at_checked(8)?;
    let length = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
    let (payload, tail) = body.split_at_checked(length)?;
    *bytes = tail.get(length % 2..)?;
    Some((&header[..4], payload))
}

fn bitstream_size(tag: &[u8], payload: &[u8]) -> Option<Dimensions> {
    match tag {
        b"VP8 " if payload.get(3..6)? == [0x9d, 0x01, 0x2a] => {
            let width = u16::from_le_bytes(payload.get(6..8)?.try_into().ok()?) & 0x3fff;
            let height = u16::from_le_bytes(payload.get(8..10)?.try_into().ok()?) & 0x3fff;
            Some((width.into(), height.into()))
        }
        b"VP8L" if payload.first()? == &0x2f => {
            let bits = u32::from_le_bytes(payload.get(1..5)?.try_into().ok()?);
            Some((1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff)))
        }
        _ => None,
    }
}

fn dimensions(bytes: &[u8]) -> Option<Dimensions> {
    Some((1 + u24(bytes)?, 1 + u24(bytes.get(3..)?)?))
}

fn u24(bytes: &[u8]) -> Option<u32> {
    let &[low, middle, high, ..] = bytes else {
        return None;
    };
    Some(u32::from_le_bytes([low, middle, high, 0]))
}
