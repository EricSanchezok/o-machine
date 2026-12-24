// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Recognition is independent of the formats a consumer can send or display.

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RasterFormat {
    Jpeg,
    Png,
    WebP,
    Bmp,
    Gif,
    Heic,
    Heif,
    Avif,
}

impl RasterFormat {
    const ALL: [Self; 8] = [
        Self::Jpeg,
        Self::Png,
        Self::WebP,
        Self::Bmp,
        Self::Gif,
        Self::Heic,
        Self::Heif,
        Self::Avif,
    ];

    /// HEIF-family stills can contain tiled and auxiliary image planes.
    pub const fn is_heif(self) -> bool {
        matches!(self, Self::Heic | Self::Heif | Self::Avif)
    }

    /// Only conventional, still-capable codecs are eligible for upload
    /// optimization. Decoding must still check for animation and budgets.
    pub const fn can_optimize_upload(self) -> bool {
        matches!(self, Self::Jpeg | Self::Png | Self::WebP | Self::Bmp)
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        let essence = mime.split(';').next()?.trim();
        if essence.eq_ignore_ascii_case("image/x-ms-bmp") {
            return Some(Self::Bmp);
        }
        if essence.eq_ignore_ascii_case("image/jpg") || essence.eq_ignore_ascii_case("image/pjpeg")
        {
            return Some(Self::Jpeg);
        }
        Self::ALL
            .into_iter()
            .find(|format| essence.eq_ignore_ascii_case(format.mime()))
    }

    pub fn from_extension(extension: &str) -> Option<Self> {
        if extension.eq_ignore_ascii_case("jpeg") {
            return Some(Self::Jpeg);
        }
        Self::ALL
            .into_iter()
            .find(|format| extension.eq_ignore_ascii_case(format.extension()))
    }

    pub const fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::WebP => "image/webp",
            Self::Bmp => "image/bmp",
            Self::Gif => "image/gif",
            Self::Heic => "image/heic",
            Self::Heif => "image/heif",
            Self::Avif => "image/avif",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::WebP => "webp",
            Self::Bmp => "bmp",
            Self::Gif => "gif",
            Self::Heic => "heic",
            Self::Heif => "heif",
            Self::Avif => "avif",
        }
    }

    /// A prefix is sufficient for a type hint. Rendering always requires a
    /// full checked decode. Do not mistake an MP4 or a sequence for a still.
    pub fn detect(prefix: &[u8]) -> Option<Self> {
        if prefix.get(4..8) == Some(b"ftyp") {
            return match major_brand(prefix)? {
                b"heic" | b"heix" => Some(Self::Heic),
                b"mif1" | b"mif2" => Some(Self::Heif),
                b"avif" => Some(Self::Avif),
                _ => None,
            };
        }
        let format = Self::from_mime(image::guess_format(prefix).ok()?.to_mime_type())?;
        // "BM" alone is common in text. Require a plausible bitmap header
        // before treating a document or generic file as a photo.
        if format == Self::Bmp {
            let offset = u32::from_le_bytes(prefix.get(10..14)?.try_into().ok()?);
            let dib = u32::from_le_bytes(prefix.get(14..18)?.try_into().ok()?);
            if !matches!(dib, 12 | 16 | 40 | 52 | 56 | 64 | 108 | 124) || offset < 14 + dib {
                return None;
            }
        }
        Some(format)
    }
}

// ISO base media file type boxes start with a normal or extended length,
// then a four-byte brand, a minor version and optional compatible brands.
fn major_brand(prefix: &[u8]) -> Option<&[u8]> {
    let length = u32::from_be_bytes(prefix.get(..4)?.try_into().ok()?);
    let (payload_len, header) = if length == 1 {
        let extended = u64::from_be_bytes(prefix.get(8..16)?.try_into().ok()?);
        (extended.checked_sub(16)?, prefix.get(16..24)?)
    } else {
        (u64::from(length.checked_sub(8)?), prefix.get(8..16)?)
    };
    (payload_len >= 8 && payload_len.is_multiple_of(4)).then_some(&header[..4])
}
