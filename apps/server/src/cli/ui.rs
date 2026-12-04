// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! High-level terminal presentation components for `o-machine-server` CLI: rounded `comfy-table`
//! dashboards, Unicode QR framing, one-time `RecoveryKey` security callouts, and preflight notices.

use std::io::{IsTerminal as _, stdin, stdout};

use kernel::identity::RecoveryKey;
use oracle::ProbeReport;
use proto::identity::{IdentityLog, SignedIdentityProfile};

use crate::assembly::PreflightReport;
pub use crate::cli::qr::{render_adaptive_terminal_qr, render_terminal_qr};
use crate::cli::theme::{
    ColorMode, accent, muted, render_header, render_kv_table, running_badge, success_badge,
    warning_badge,
};
use crate::config::DaemonConfig;
use crate::env::detect_terminal_graphics;
use crate::layout::ServerLayout;
use crate::runtime::{BootstrapPairing, ServerDaemon};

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
    let storage_label = if daemon.preflight().storage_volatile {
        format!(
            "{} (volatile · resets on restart)",
            daemon.preflight().storage_backend
        )
    } else {
        daemon.preflight().storage_backend.to_owned()
    };
    let providers_label = if daemon.preflight().route_aliases > 0 {
        format!(
            "{} active · {} routes · default: {}",
            daemon.preflight().configured_providers,
            daemon.preflight().route_aliases,
            config.kernel.default_model
        )
    } else {
        format!(
            "{} active · default: {}",
            daemon.preflight().configured_providers,
            config.kernel.default_model
        )
    };
    let rows = vec![
        ("Endpoint", daemon.local_http_url()),
        ("MachineId", daemon.machine_id().to_string()),
        ("Storage", storage_label),
        (
            "Workspace",
            daemon.layout().workspace_dir().display().to_string(),
        ),
        ("Providers", providers_label),
        ("Logging", log_target),
    ];
    println!("{}", render_header("Ready", mode));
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
    println!("{}", render_header("Verified Identity", mode));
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

/// Prints a single-use bootstrap pairing QR code (native 1:1 inline PNG when supported, or
/// compact Unicode half-blocks) alongside its copyable URI.
pub fn print_bootstrap_pairing_banner(bootstrap: &BootstrapPairing) {
    let mode = ColorMode::detect();
    let ttl_label = format_ttl_short(
        bootstrap
            .summary
            .expires_at
            .saturating_sub(bootstrap.summary.created_at),
    );
    let graphics = detect_terminal_graphics(stdout().is_terminal());

    println!(
        "\n  {} {}",
        accent("Pair first device", mode),
        muted(&format!("(single-use · expires in {ttl_label})"), mode)
    );
    if let Ok(qr) = render_adaptive_terminal_qr(&bootstrap.uri, graphics, "  ") {
        println!("\n{qr}");
    }
    println!("\n  {}", muted(&bootstrap.uri, mode));
}

/// Prints the unambiguous closing status line confirming the autonomous engine is running.
pub fn print_running_footer() {
    let mode = ColorMode::detect();
    println!(
        "\n{}",
        running_badge("Running", "Press Ctrl+C to stop", mode)
    );
}

/// Prints actionable startup warnings for `serve`, omitting the routine volatile-storage note
/// that is already displayed inline inside the dashboard `Storage` row.
pub fn print_serve_warnings(report: &PreflightReport) {
    let mode = ColorMode::detect();
    for warning in &report.warnings {
        if report.storage_volatile && warning.starts_with("storage backend '") {
            continue;
        }
        eprintln!("{}", warning_badge(warning, mode));
    }
}

/// Prints any non-fatal startup preflight advisories cleanly to `stderr`.
pub fn print_preflight_warnings(report: &PreflightReport) {
    let mode = ColorMode::detect();
    for warning in &report.warnings {
        eprintln!("{}", warning_badge(warning, mode));
    }
}

fn format_ttl_short(ttl_ms: i64) -> String {
    let secs = ttl_ms.max(0) / 1000;
    if secs >= 3600 && secs % 3600 == 0 {
        format!("{}h", secs / 3600)
    } else if secs >= 60 && secs % 60 == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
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
