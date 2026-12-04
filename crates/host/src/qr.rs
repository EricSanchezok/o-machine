// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Adaptive terminal QR code rendering:
//! - True 1:1 square inline PNG for modern terminals (`iTerm2` / `WezTerm` via `OSC 1337`,
//!   `Ghostty` / `Kitty` via Kitty Graphics Protocol `APC G`), zero external image dependencies.
//! - Compact Unicode half-block fallback (`EcLevel::L`, 1-module quiet zone) for plain SSH,
//!   multiplexers (`tmux`/`screen`), pipes, and `NO_COLOR=1`.

use std::fmt::Write as _;
use std::io::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use qrcode::{Color as QrColor, EcLevel, QrCode};

use crate::env::TerminalGraphics;
use crate::error::{HostError, Result};
use crate::theme::{ColorMode, accent, format_ttl_short, muted};

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const INLINE_PNG_QUIET_MODULES: usize = 2;
const INLINE_PNG_PIXEL_SCALE: usize = 8;
const ITERM2_DISPLAY_PX: u32 = 180;
const KITTY_CHUNK_LEN: usize = 4096;

/// Encodes `payload` into a dense Unicode half-block QR matrix (`EcLevel::L`, 1-module light quiet zone).
pub fn render_terminal_qr(payload: &str) -> Result<String> {
    let code = encode_qr_code(payload)?;
    Ok(render_half_block_qr(&code, 1, ""))
}

/// Renders `payload` using native 1:1 square inline PNG when supported by `graphics`, or
/// falls back cleanly to indented Unicode half-blocks.
pub fn render_adaptive_terminal_qr(
    payload: &str,
    graphics: TerminalGraphics,
    indent: &str,
) -> Result<String> {
    let code = encode_qr_code(payload)?;
    match graphics {
        TerminalGraphics::ITerm2 => {
            let png = encode_qr_png(&code, INLINE_PNG_QUIET_MODULES, INLINE_PNG_PIXEL_SCALE)?;
            Ok(format_iterm2_inline_png(&png, ITERM2_DISPLAY_PX, indent))
        }
        TerminalGraphics::Kitty => {
            let png = encode_qr_png(&code, INLINE_PNG_QUIET_MODULES, INLINE_PNG_PIXEL_SCALE)?;
            Ok(format_kitty_inline_png(&png, indent))
        }
        TerminalGraphics::UnicodeFallback => Ok(render_half_block_qr(&code, 1, indent)),
    }
}

/// Renders a cohesive, aligned pairing QR section (title + single-use expiry + 1:1 QR + URI)
/// shared symmetrically by `o-machine-server serve` and `o-machine pair create`.
#[must_use]
pub fn render_pairing_qr_block(
    title: &str,
    ttl_ms: i64,
    uri: &str,
    mode: ColorMode,
    graphics: TerminalGraphics,
) -> String {
    let ttl_label = format_ttl_short(ttl_ms);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "\n  {} {}",
        accent(title, mode),
        muted(&format!("(single-use · expires in {ttl_label})"), mode)
    );
    if let Ok(qr) = render_adaptive_terminal_qr(uri, graphics, "  ") {
        let _ = writeln!(out, "\n{qr}");
    }
    let _ = write!(out, "\n  {}", muted(uri, mode));
    out
}

/// Encodes a [`QrCode`] into a crisp 8-bit grayscale ISO PNG (`0x00` dark modules on `0xFF` white canvas).
pub fn encode_qr_png(code: &QrCode, quiet: usize, scale: usize) -> Result<Vec<u8>> {
    let matrix_w = code.width();
    let colors = code.to_colors();
    let total_modules = matrix_w + quiet * 2;
    let pixel_side = total_modules * scale;
    let dim_u32 = u32::try_from(pixel_side)
        .map_err(|_| HostError::InvalidArgument("QR PNG dimension overflow".to_owned()))?;

    let mut raw_scanlines = Vec::with_capacity((pixel_side + 1) * pixel_side);
    for mod_r in 0..total_modules {
        let mut row = Vec::with_capacity(pixel_side + 1);
        row.push(0_u8); // PNG filter type 0 (None)
        for mod_c in 0..total_modules {
            let is_light = mod_r < quiet
                || mod_c < quiet
                || mod_r >= quiet + matrix_w
                || mod_c >= quiet + matrix_w
                || colors[(mod_r - quiet) * matrix_w + (mod_c - quiet)] == QrColor::Light;
            let pixel = if is_light { 0xFF_u8 } else { 0x00_u8 };
            for _ in 0..scale {
                row.push(pixel);
            }
        }
        for _ in 0..scale {
            raw_scanlines.extend_from_slice(&row);
        }
    }

    let mut zlib = ZlibEncoder::new(Vec::new(), Compression::fast());
    zlib.write_all(&raw_scanlines)?;
    let idat = zlib.finish()?;

    let mut png = Vec::with_capacity(64 + idat.len());
    png.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0_u8; 13];
    ihdr[0..4].copy_from_slice(&dim_u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&dim_u32.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 0; // color type 0: grayscale
    ihdr[10] = 0; // compression: deflate
    ihdr[11] = 0; // filter: adaptive
    ihdr[12] = 0; // interlace: none
    write_png_chunk(&mut png, *b"IHDR", &ihdr)?;
    write_png_chunk(&mut png, *b"IDAT", &idat)?;
    write_png_chunk(&mut png, *b"IEND", &[])?;
    Ok(png)
}

fn encode_qr_code(payload: &str) -> Result<QrCode> {
    QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::L)
        .map_err(|err| HostError::InvalidArgument(format!("failed to encode QR code: {err}")))
}

fn format_iterm2_inline_png(png_bytes: &[u8], display_px: u32, indent: &str) -> String {
    let encoded = BASE64_STANDARD.encode(png_bytes);
    // Source: iTerm2 Inline Images Protocol — https://iterm2.com/documentation-images.html
    // Derived: explicit equal width/height px + preserveAspectRatio=1 yields an exact 1:1 square
    // independent of terminal font line-height; `cXIucG5n` is base64("qr.png").
    format!(
        "{indent}\x1b]1337;File=name=cXIucG5n;size={};width={display_px}px;height={display_px}px;preserveAspectRatio=1;inline=1:{encoded}\x07",
        png_bytes.len()
    )
}

fn format_kitty_inline_png(png_bytes: &[u8], indent: &str) -> String {
    let encoded = BASE64_STANDARD.encode(png_bytes);
    let bytes = encoded.as_bytes();
    let mut out = String::with_capacity(indent.len() + encoded.len() + 64);
    out.push_str(indent);
    // Source: Kitty Terminal Graphics Protocol — https://sw.kovidgoyal.net/kitty/graphics-protocol/
    // Derived: f=100 (PNG), t=d (direct), a=T (transmit+display), q=2 (suppress terminal replies).
    let chunks: Vec<&[u8]> = bytes.chunks(KITTY_CHUNK_LEN).collect();
    let last_idx = chunks.len().saturating_sub(1);
    for (idx, chunk) in chunks.iter().enumerate() {
        let more = usize::from(idx < last_idx);
        let text = std::str::from_utf8(chunk).unwrap_or("");
        if idx == 0 {
            let _ = write!(out, "\x1b_Ga=T,f=100,t=d,q=2,m={more};{text}\x1b\\");
        } else {
            let _ = write!(out, "\x1b_Gm={more};{text}\x1b\\");
        }
    }
    out
}

fn render_half_block_qr(code: &QrCode, quiet: usize, indent: &str) -> String {
    let width = code.width();
    let colors = code.to_colors();
    let total = width + quiet * 2;
    let is_light = |r: usize, c: usize| -> bool {
        if r < quiet || c < quiet || r >= quiet + width || c >= quiet + width {
            true
        } else {
            colors[(r - quiet) * width + (c - quiet)] == QrColor::Light
        }
    };

    let mut out = String::with_capacity((total + indent.len() + 1) * total.div_ceil(2) * 3);
    for r in (0..total).step_by(2) {
        if r > 0 {
            out.push('\n');
        }
        out.push_str(indent);
        let has_bottom = r + 1 < total;
        for c in 0..total {
            let top_light = is_light(r, c);
            let bottom_light = has_bottom && is_light(r + 1, c);
            let glyph = match (top_light, bottom_light) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(glyph);
        }
    }
    out
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len())
        .map_err(|_| HostError::InvalidArgument("PNG chunk exceeds 4 GiB".to_owned()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_ieee(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(())
}

fn crc32_ieee(chunk_type: [u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320_u32 & mask);
        }
    }
    !crc
}
