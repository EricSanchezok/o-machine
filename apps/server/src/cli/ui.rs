// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal presentation primitives for `o-machine-server` CLI: Unicode QR code rendering,
//! one-time `RecoveryKey` security banner, bootstrap pairing output, preflight notices, and
//! interactive TTY detection.

use std::io::{IsTerminal as _, stdin, stdout};

use kernel::identity::RecoveryKey;
use qrcode::QrCode;
use qrcode::render::unicode;

use crate::assembly::PreflightReport;
use crate::error::{Result, ServerError};
use crate::runtime::BootstrapPairing;

/// Encodes `payload` (e.g. an `om://pair?v=1&data=...` URI) into a compact terminal Unicode QR code.
pub fn render_terminal_qr(payload: &str) -> Result<String> {
    let code = QrCode::new(payload.as_bytes())
        .map_err(|err| ServerError::InvalidArgument(format!("failed to encode QR code: {err}")))?;
    Ok(code
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

/// Returns `true` when both `stdin` and `stdout` are attached to an interactive terminal.
#[must_use]
pub fn is_interactive_tty() -> bool {
    stdin().is_terminal() && stdout().is_terminal()
}

/// Prints the one-time offline `RecoveryKey` warning banner.
pub fn print_recovery_key_banner(recovery_key: &RecoveryKey) {
    println!(
        "\nIMPORTANT: Save this offline Recovery Key in a password manager (shown ONCE, never saved to disk):"
    );
    println!("  {}", recovery_key.to_recovery_string());
}

/// Prints a single-use bootstrap pairing URI alongside its terminal QR code.
pub fn print_bootstrap_pairing_banner(bootstrap: &BootstrapPairing) {
    println!("\n=== Bootstrap Admin Pairing (single-use) ===");
    println!("URI: {}", bootstrap.uri);
    if let Ok(qr) = render_terminal_qr(&bootstrap.uri) {
        println!("\n{qr}");
    }
}

/// Prints any non-fatal startup preflight advisories cleanly to `stderr`.
pub fn print_preflight_warnings(report: &PreflightReport) {
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
}
