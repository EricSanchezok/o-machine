// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! High-level terminal presentation components for `o-machine-server` CLI: rounded `comfy-table`
//! dashboards, Unicode QR framing, one-time `RecoveryKey` security callouts, and preflight notices.

use std::io::{IsTerminal as _, stdin, stdout};

use kernel::identity::RecoveryKey;
use oracle::ProbeReport;
use proto::identity::{IdentityLog, SignedIdentityProfile};
use qrcode::{Color as QrColor, EcLevel, QrCode};

use crate::assembly::PreflightReport;
use crate::cli::theme::{
    ColorMode, accent, muted, render_header, render_kv_table, success_badge, warning_badge,
};
use crate::config::DaemonConfig;
use crate::error::{Result, ServerError};
use crate::layout::ServerLayout;
use crate::runtime::{BootstrapPairing, ServerDaemon};

/// Encodes `payload` (e.g. a compact `om://p/...` URI) into a dense terminal Unicode QR code
/// using `EcLevel::L` and a crisp 1-module light quiet zone (~39x20 cells for typical tickets).
pub fn render_terminal_qr(payload: &str) -> Result<String> {
    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::L)
        .map_err(|err| ServerError::InvalidArgument(format!("failed to encode QR code: {err}")))?;
    Ok(render_half_block_qr(&code, 1))
}

fn render_half_block_qr(code: &QrCode, quiet: usize) -> String {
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

    let mut out = String::with_capacity((total + 1) * total.div_ceil(2) * 3);
    for r in (0..total).step_by(2) {
        if r > 0 {
            out.push('\n');
        }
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

/// Returns `true` when both `stdin` and `stdout` are attached to an interactive terminal.
#[must_use]
pub fn is_interactive_tty() -> bool {
    stdin().is_terminal() && stdout().is_terminal()
}

/// Prints the `o-machine-server serve` startup dashboard card.
pub fn print_serve_dashboard(daemon: &ServerDaemon, config: &DaemonConfig) {
    let mode = ColorMode::detect();
    let log_target = if config.logging.file.enabled {
        format!(
            "stderr ({}) + rolling {}",
            config.logging.format.as_str(),
            daemon.layout().logs_dir().display()
        )
    } else {
        format!("stderr ({})", config.logging.format.as_str())
    };
    let rows = vec![
        ("Endpoint", daemon.local_http_url()),
        ("MachineId", daemon.machine_id().to_string()),
        ("Storage", daemon.preflight().storage_backend.to_owned()),
        (
            "Workspace",
            daemon.layout().workspace_dir().display().to_string(),
        ),
        (
            "Providers",
            format!(
                "{} active · {} route aliases",
                daemon.preflight().configured_providers,
                daemon.preflight().route_aliases
            ),
        ),
        ("Logging", log_target),
    ];
    println!("{}", render_header("Headless Cloud Daemon", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints the `o-machine-server config validate` verification summary card.
pub fn print_validation_card(cfg: &DaemonConfig, layout: &ServerLayout, report: &PreflightReport) {
    let mode = ColorMode::detect();
    let rows = vec![
        ("Schema Version", cfg.schema_version.to_string()),
        ("Bind Address", cfg.server.bind.clone()),
        ("Storage", report.storage_backend.to_owned()),
        ("Identity Dir", layout.identity_dir().display().to_string()),
        (
            "Workspace Dir",
            layout.workspace_dir().display().to_string(),
        ),
        (
            "Logging",
            format!(
                "level={} format={} file={}",
                cfg.logging.level,
                cfg.logging.format.as_str(),
                cfg.logging.file.enabled
            ),
        ),
        (
            "Oracle",
            format!(
                "{} providers · {} routes",
                report.configured_providers, report.route_aliases
            ),
        ),
    ];
    println!("{}", success_badge("Configuration is valid.", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints the verified `o-machine-server identity show` summary card.
pub fn print_identity_card(log: &IdentityLog, signed: &SignedIdentityProfile) {
    let mode = ColorMode::detect();
    let seq = log.events.last().map_or(0, |e| e.seq);
    let endpoints = if signed.profile.endpoints.is_empty() {
        "<unset>".to_owned()
    } else {
        signed.profile.endpoints.join(", ")
    };
    let rows = vec![
        ("MachineId", log.machine_id.to_string()),
        ("Key Rotation Seq", seq.to_string()),
        ("Profile Version", signed.profile.version.to_string()),
        (
            "Display Name",
            signed
                .profile
                .display_name
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
        (
            "Handle",
            signed
                .profile
                .handle
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
        ("Endpoints", endpoints),
    ];
    println!("{}", render_header("Verified Cryptographic Identity", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints the one-time offline `RecoveryKey` security banner.
pub fn print_recovery_key_banner(recovery_key: &RecoveryKey) {
    let mode = ColorMode::detect();
    println!(
        "\n{}",
        warning_badge(
            "Save this offline Recovery Key in a password manager (shown ONCE, never saved to disk):",
            mode
        )
    );
    println!("  {}", accent(&recovery_key.to_recovery_string(), mode));
}

/// Prints a single-use bootstrap pairing URI alongside its terminal QR code.
pub fn print_bootstrap_pairing_banner(bootstrap: &BootstrapPairing) {
    let mode = ColorMode::detect();
    println!("\n{}", accent("Bootstrap Admin Pairing (single-use)", mode));
    println!("{} {}", muted("URI:", mode), bootstrap.uri);
    if let Ok(qr) = render_terminal_qr(&bootstrap.uri) {
        println!("\n{qr}");
    }
}

/// Prints any non-fatal startup preflight advisories cleanly to `stderr`.
pub fn print_preflight_warnings(report: &PreflightReport) {
    let mode = ColorMode::detect();
    for warning in &report.warnings {
        eprintln!("{}", warning_badge(warning, mode));
    }
}

/// Prints the live connectivity verification card for `o-machine-server config probe`.
pub fn print_probe_card(report: &ProbeReport) {
    let mode = ColorMode::detect();
    let mut rows = vec![
        ("Provider", report.provider.clone()),
        ("Model", report.model.clone()),
        ("Latency", format!("{} ms", report.latency_ms)),
    ];
    if let Some(ttft) = report.ttft_ms {
        rows.push(("TTFT", format!("{ttft} ms")));
    }
    rows.push((
        "Reply",
        if report.reply_preview.is_empty() {
            "<authenticated; no visible text>".to_owned()
        } else {
            report.reply_preview.clone()
        },
    ));
    println!("{}", success_badge("Model connectivity verified.", mode));
    println!("{}", render_kv_table(&rows, mode));
}
