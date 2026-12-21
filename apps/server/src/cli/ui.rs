// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! High-level terminal presentation components for `oms` CLI: rounded `comfy-table`
//! dashboards, adaptive 1:1 pairing QR banners, one-time `RecoveryKey` callouts, and preflight notices.

pub use host::qr::render_adaptive_terminal_qr;
use std::path::Path;

use host::qr::render_pairing_qr_block;
pub use host::theme::is_interactive_tty;
use host::theme::{
    ColorMode, accent, is_stdout_tty, render_header, render_kv_table, render_table, running_badge,
    success_badge, warning_badge,
};
use kernel::identity::RecoveryKey;
use oracle::ProbeReport;
use proto::identity::{IdentityLog, SignedIdentityProfile};

use crate::assembly::PreflightReport;
use crate::config::DaemonConfig;
use crate::env::{ProviderEnvStatus, detect_color_mode, detect_terminal_graphics};
use crate::layout::ServerLayout;
use crate::runtime::{ServerDaemon, StartupPairing};

/// Prints the `oms serve` startup dashboard card.
pub fn print_serve_dashboard(daemon: &ServerDaemon, config: &DaemonConfig) {
    let mode = detect_color_mode();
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
        format!("{} (durable)", daemon.preflight().storage_backend)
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
    let mut rows = vec![("Endpoint", daemon.local_http_url())];
    if let Some(iroh_uri) = daemon.iroh_endpoint_uri() {
        rows.push(("Iroh Endpoint", iroh_uri));
    } else if config.server.iroh.enabled {
        rows.push((
            "Iroh Endpoint",
            "Listening, no remote pairing route yet".to_owned(),
        ));
    }
    rows.extend([
        ("MachineId", daemon.machine_id().to_string()),
        ("Storage", storage_label),
        (
            "Workspace",
            daemon.layout().workspace_dir().display().to_string(),
        ),
        ("Providers", providers_label),
        ("Logging", log_target),
    ]);
    println!("{}", render_header("Ready", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints the `oms config validate` verification summary card.
pub fn print_validation_card(cfg: &DaemonConfig, layout: &ServerLayout, report: &PreflightReport) {
    let mode = detect_color_mode();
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

/// Prints the verified `oms identity show` summary card.
pub fn print_identity_card(log: &IdentityLog, signed: &SignedIdentityProfile) {
    let mode = detect_color_mode();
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
    let mode = detect_color_mode();
    println!(
        "\n{}",
        warning_badge(
            "Save this offline Recovery Key in a password manager (shown ONCE, never saved to disk):",
            mode
        )
    );
    println!("  {}", accent(&recovery_key.to_recovery_string(), mode));
}

/// Prints a non-secret confirmation banner after writing the first-boot `RecoveryKey` to a `0600`
/// handoff file via `--recovery-key-file` / `OMACHINE_RECOVERY_KEY_FILE`.
pub fn print_recovery_key_file_banner(path: &Path) {
    let mode = detect_color_mode();
    println!(
        "\n{}",
        warning_badge(
            &format!(
                "First-boot offline Recovery Key written with 0600 permissions to '{}'. \
                 Store it safely in a password manager and delete this handoff file once retrieved.",
                path.display()
            ),
            mode
        )
    );
}

/// Prints a single-use startup pairing QR code (native 1:1 inline PNG when supported, or
/// compact Unicode half-blocks) alongside its copyable URI.
pub fn print_startup_pairing_banner(pairing: &StartupPairing) {
    let mode = detect_color_mode();
    let ttl_ms = pairing
        .summary
        .expires_at
        .saturating_sub(kernel::SystemClock::new().now_ms());
    let graphics = detect_terminal_graphics(is_stdout_tty());
    let title = if pairing
        .ticket
        .endpoints
        .iter()
        .all(|ep| gateway::protocol::is_loopback_endpoint(ep))
    {
        "Pair on this computer only"
    } else {
        "Pair a device"
    };
    println!(
        "{}",
        render_pairing_qr_block(title, ttl_ms, &pairing.uri, mode, graphics)
    );
    if let Some(direct) = pairing.ticket.direct_only()
        && direct.endpoints.len() < pairing.ticket.endpoints.len()
        && let Ok(uri) = direct.to_uri()
    {
        let title = if direct
            .endpoints
            .iter()
            .all(|ep| gateway::protocol::is_loopback_endpoint(ep))
        {
            "Older clients on this computer only (same code)"
        } else {
            "Older clients via direct connection (same code)"
        };
        println!(
            "{}",
            render_pairing_qr_block(title, ttl_ms, &uri, mode, graphics)
        );
    }
}

/// Prints the unambiguous closing status line confirming the autonomous engine is running.
pub fn print_running_footer() {
    let mode = detect_color_mode();
    println!(
        "\n{}",
        running_badge("Running", "Press Ctrl+C to stop", mode)
    );
}

/// Prints actionable startup warnings for `serve`, omitting the routine volatile-storage note
/// that is already displayed inline inside the dashboard `Storage` row.
pub fn print_serve_warnings(report: &PreflightReport) {
    let mode = detect_color_mode();
    for warning in &report.warnings {
        if report.storage_volatile && warning.starts_with("storage backend '") {
            continue;
        }
        eprintln!("{}", warning_badge(warning, mode));
    }
}

/// Prints any non-fatal startup preflight advisories cleanly to `stderr`.
pub fn print_preflight_warnings(report: &PreflightReport) {
    let mode = detect_color_mode();
    for warning in &report.warnings {
        eprintln!("{}", warning_badge(warning, mode));
    }
}

/// Prints the live connectivity verification card for `oms config probe`.
pub fn print_probe_card(report: &ProbeReport) {
    let mode = detect_color_mode();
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

/// Renders active LLM provider credentials (values always redacted) with single-track provenance
/// (`secrets.env > Process Env`) for `oms config env`.
#[must_use]
pub fn render_provider_env_table(entries: &[ProviderEnvStatus], mode: ColorMode) -> String {
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            let status = if entry.shadows_process_env {
                "[SET · secrets.env (overrides env)]".to_owned()
            } else {
                format!("[SET · {}]", entry.source.as_str())
            };
            vec![
                format!("{} ({})", entry.provider_name, entry.provider_id),
                entry.env_var.clone(),
                status,
            ]
        })
        .collect();
    render_table(&["Provider", "Variable", "Status"], &rows, &[1, 2], mode)
}
