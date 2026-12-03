// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compact Unicode half-block terminal QR code rendering for initial headless server onboarding.

use qrcode::QrCode;
use qrcode::render::unicode;

use crate::error::{Result, ServerError};

/// Encodes `payload` into a scannable UTF-8 half-block (`▀`/`▄`/`█`/` `) terminal QR code string.
pub fn render_terminal_qr(payload: &str) -> Result<String> {
    let code = QrCode::new(payload.as_bytes())
        .map_err(|err| ServerError::InvalidArgument(format!("failed to encode QR code: {err}")))?;
    let rendered = code
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    Ok(rendered)
}
