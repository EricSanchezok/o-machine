// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic pure-Rust QR vector path encoding for Homie pairing dialogs.
//!
//! Produces a compact horizontal-run-merged SVG `<path d="...">` string (`M x y h w v 1 h -w z`)
//! so `apps/homie/web` renders HiDPI-crisp QR codes without raw HTML injection or npm QR packages.

use std::fmt::Write as _;

use qrcode::{Color as QrColor, EcLevel, QrCode};

use crate::error::{HomieError, Result};

/// Pure vector geometry describing a square QR code matrix on `[0..module_count]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedQrVector {
    /// Square QR matrix side length in modules (excluding outer quiet zone).
    pub module_count: u32,
    /// Deterministic SVG path data tracing every dark module using merged horizontal runs.
    pub svg_path: String,
}

/// Encodes `payload` into a deterministic SVG vector path using `EcLevel::M` (15% recovery for
/// glare-resilient screen-to-phone scanning).
pub fn encode_qr_svg_path(payload: &str) -> Result<EncodedQrVector> {
    if payload.trim().is_empty() {
        return Err(HomieError::InvalidArgument(
            "QR code payload must not be empty".to_owned(),
        ));
    }

    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M)
        .map_err(|err| HomieError::InvalidArgument(format!("failed to encode QR code: {err}")))?;
    let width = code.width();
    let module_count = u32::try_from(width)
        .map_err(|_| HomieError::InvalidArgument("QR matrix dimension overflow".to_owned()))?;
    let colors = code.to_colors();

    let mut svg_path = String::with_capacity(width * width * 2);
    for row in 0..width {
        let mut col = 0;
        while col < width {
            if colors[row * width + col] != QrColor::Dark {
                col += 1;
                continue;
            }
            let run_start = col;
            while col < width && colors[row * width + col] == QrColor::Dark {
                col += 1;
            }
            let run_len = col - run_start;
            let _ = write!(svg_path, "M{run_start} {row}h{run_len}v1h-{run_len}z");
        }
    }

    Ok(EncodedQrVector {
        module_count,
        svg_path,
    })
}
