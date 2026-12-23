// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validate RIFF ranges against the bytes in hand. The image decoder can
//! seek past EOF while inspecting headers and allocate the advertised
//! metadata length later, including during orientation lookup.

use super::DecodeBudget;

const MAX_METADATA_BYTES: usize = 1024 * 1024;

pub(super) fn check_container(bytes: &[u8], budget: DecodeBudget) -> Option<()> {
    let (header, mut remaining) = bytes.split_at_checked(12)?;
    if &header[..4] != b"RIFF"
        || &header[8..] != b"WEBP"
        || u32::from_le_bytes(header[4..8].try_into().ok()?) as usize != bytes.len() - 8
    {
        return None;
    }

    while !remaining.is_empty() {
        let (header, data) = remaining.split_at_checked(8)?;
        let length = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
        let (payload, tail) = data.split_at_checked(length)?;
        remaining = tail.get(length % 2..)?;
        match &header[..4] {
            b"EXIF" | b"ICCP" | b"XMP " if length > MAX_METADATA_BYTES => return None,
            b"VP8X" if length != 10 => return None,
            // A lossy frame can carry dimensions independent of the canvas.
            b"VP8 " => {
                let width = u16::from_le_bytes(payload.get(6..8)?.try_into().ok()?) & 0x3fff;
                let height = u16::from_le_bytes(payload.get(8..10)?.try_into().ok()?) & 0x3fff;
                budget.check_dimensions(width.into(), height.into())?;
            }
            _ => {}
        }
    }
    Some(())
}
