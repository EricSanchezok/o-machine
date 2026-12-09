// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure terminal presentation formatters for `om-browser` (`om browser ...`).
//!
//! Mirrors `apps/cli/src/cli/ui/` by delegating palette, rounded UTF-8 summary cards, responsive
//! narrow-pane card fallback, and `NO_COLOR`/pipe degradation to [`host::theme`]. Inside table
//! cells, clean Unicode status glyphs are used without raw ANSI escapes so `comfy-table` column
//! alignment remains exact at every terminal width.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, accent, muted, render_header, render_kv_table_for_width, render_table_for_width,
    success_badge, terminal_width, truncate_single_line, warning_badge,
};

use crate::contract::{
    BrowserProfileListReport, BrowserStateListReport, BrowserStatusReport, BrowserTabListReport,
    CredentialListReport, CredentialSummary, DEFAULT_BROWSER_CONTROL_NAMESPACE, TabStatus,
};

const MAX_URL_DISPLAY_CHARS: usize = 64;

/// Returns the copy-pasteable `om browser` CLI prefix for `namespace` (`"om browser"` for the
/// default `"browser"` namespace, or `"om browser --namespace <ns>"` otherwise).
#[must_use]
pub fn cli_command_prefix(namespace: &str) -> String {
    let trimmed = namespace.trim();
    if trimmed.is_empty() || trimmed == DEFAULT_BROWSER_CONTROL_NAMESPACE {
        "om browser".to_owned()
    } else {
        format!("om browser --namespace {trimmed}")
    }
}

/// Formats a byte count into a concise human-readable unit (`0 B`, `369 B`, `14.2 KiB`, `1.25 MiB`).
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let val = bytes as f64;
    if val >= GIB {
        format!("{:.2} GiB", val / GIB)
    } else if val >= MIB {
        format!("{:.2} MiB", val / MIB)
    } else if val >= KIB {
        format!("{:.1} KiB", val / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Renders the `om browser status` summary card and optional persistent profiles table.
#[must_use]
pub fn render_status_view(
    report: &BrowserStatusReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", render_header("Browser Status", mode));

    let version_suffix = report
        .backend_version
        .as_deref()
        .map_or_else(String::new, |v| format!(" {v}"));
    let health_label = match (report.backend_healthy, mode) {
        (true, ColorMode::Enabled) => "● healthy",
        (true, ColorMode::Plain) => "healthy",
        (false, ColorMode::Enabled) => "▲ unhealthy",
        (false, ColorMode::Plain) => "unhealthy",
    };

    let pool_state = if report.ephemeral_pool_running {
        "pool running"
    } else {
        "pool idle"
    };
    let tabs_summary = if report.paused_handoff_tabs > 0 {
        let mark = match mode {
            ColorMode::Enabled => "▲ ",
            ColorMode::Plain => "",
        };
        format!(
            "{} open · {mark}{} paused handoff",
            report.open_tabs, report.paused_handoff_tabs
        )
    } else {
        format!("{} open", report.open_tabs)
    };

    let vault_summary = if report.credentials_count == 0 {
        "0 credentials".to_owned()
    } else {
        format!(
            "{} domain-locked {}",
            report.credentials_count,
            pluralize(report.credentials_count, "credential", "credentials")
        )
    };

    let rows = vec![
        (
            "Backend",
            format!("{}{version_suffix} · {health_label}", report.backend),
        ),
        ("Group", report.group.clone()),
        (
            "Instances",
            format!(
                "{pool_state} · {} isolated · {} {}",
                report.isolated_instances_running,
                report.profile_instances_running,
                pluralize(
                    report.profile_instances_running,
                    "profile running",
                    "profiles running"
                )
            ),
        ),
        ("Tabs", tabs_summary),
        (
            "Security",
            format!(
                "stealth {} · eval {} · screencast {}",
                report.stealth_level.as_str(),
                format_enabled(report.allow_eval),
                format_enabled(report.allow_screencast),
            ),
        ),
        ("Vault", vault_summary),
    ];

    let _ = write!(out, "{}", render_kv_table_for_width(&rows, mode, max_width));

    if !report.profiles.is_empty() {
        let headers = ["Profile", "State", "Tabs", "Backend ID"];
        let table_rows: Vec<Vec<String>> = report
            .profiles
            .iter()
            .map(|p| {
                vec![
                    p.name.clone(),
                    format_profile_state(p.running, mode).to_owned(),
                    p.open_tabs.to_string(),
                    p.backend_id.clone().unwrap_or_else(|| "—".to_owned()),
                ]
            })
            .collect();
        let _ = write!(
            out,
            "\n\n{}\n{}",
            accent("Profiles", mode),
            render_table_for_width(&headers, &table_rows, &[0, 1, 2], mode, max_width)
        );
    }

    out
}

/// Renders the `om browser profile list` table or guided empty state.
#[must_use]
pub fn render_profiles_view(
    report: &BrowserProfileListReport,
    namespace: &str,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let header = render_header("Browser Profiles", mode);
    if report.profiles.is_empty() {
        let prefix = cli_command_prefix(namespace);
        return format!(
            "{header}\n{}",
            muted(
                &format!(
                    "No persistent profiles yet. Create one with `{prefix} profile create <name>`."
                ),
                mode,
            )
        );
    }
    let headers = ["Profile", "State", "Open Tabs", "Backend ID"];
    let rows: Vec<Vec<String>> = report
        .profiles
        .iter()
        .map(|p| {
            vec![
                p.name.clone(),
                format_profile_state(p.running, mode).to_owned(),
                p.open_tabs.to_string(),
                p.backend_id.clone().unwrap_or_else(|| "—".to_owned()),
            ]
        })
        .collect();
    format!(
        "{header}\n{}",
        render_table_for_width(&headers, &rows, &[0, 1, 2], mode, max_width)
    )
}

/// Renders the `om browser tab list` table or guided empty state.
#[must_use]
pub fn render_tabs_view(
    report: &BrowserTabListReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let header = render_header("Browser Tabs", mode);
    if report.tabs.is_empty() {
        return format!("{header}\n{}", muted("No open browser tabs.", mode));
    }
    let headers = ["Tab ID", "Owner", "Context", "Status", "URL"];
    let rows: Vec<Vec<String>> = report
        .tabs
        .iter()
        .map(|t| {
            let context = match (&t.profile, t.isolated) {
                (Some(profile), _) => format!("profile:{profile}"),
                (None, true) => "isolated".to_owned(),
                (None, false) => "pool".to_owned(),
            };
            let status = format_tab_status(&t.status, t.active, mode);
            vec![
                t.tab_id.clone(),
                t.owner.clone(),
                context,
                status,
                truncate_single_line(&t.url, MAX_URL_DISPLAY_CHARS),
            ]
        })
        .collect();
    format!(
        "{header}\n{}",
        render_table_for_width(&headers, &rows, &[0, 1, 2, 3], mode, max_width)
    )
}

/// Renders the `om browser state list` table or guided empty state.
#[must_use]
pub fn render_states_view(
    report: &BrowserStateListReport,
    namespace: &str,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let header = render_header("Saved Browser States", mode);
    if report.states.is_empty() {
        let prefix = cli_command_prefix(namespace);
        return format!(
            "{header}\n{}",
            muted(
                &format!(
                    "No saved browser states yet. Save one with `{prefix} state save <name> --tab <tab_id>`."
                ),
                mode,
            )
        );
    }
    let headers = ["State", "Cipher", "Size"];
    let rows: Vec<Vec<String>> = report
        .states
        .iter()
        .map(|s| {
            let cipher = if s.encrypted {
                "XChaCha20-Poly1305"
            } else {
                "plaintext"
            };
            let size = s.size_bytes.map_or_else(|| "—".to_owned(), format_bytes);
            vec![s.name.clone(), cipher.to_owned(), size]
        })
        .collect();
    format!(
        "{header}\n{}",
        render_table_for_width(&headers, &rows, &[0, 1, 2], mode, max_width)
    )
}

/// Renders the `om browser credential list` table or guided empty state.
#[must_use]
pub fn render_credentials_view(
    report: &CredentialListReport,
    namespace: &str,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let header = render_header("Browser Credential Vault", mode);
    if report.credentials.is_empty() {
        let prefix = cli_command_prefix(namespace);
        return format!(
            "{header}\n{}",
            muted(
                &format!("No stored credentials yet. Add one with `{prefix} credential set`."),
                mode,
            )
        );
    }
    let headers = ["Handle", "Allowed Domains", "2FA TOTP"];
    let rows: Vec<Vec<String>> = report
        .credentials
        .iter()
        .map(|c| {
            let totp = match (c.has_totp, mode) {
                (true, ColorMode::Enabled) => "✓ enabled",
                (true, ColorMode::Plain) => "enabled",
                (false, _) => "—",
            };
            vec![c.id.clone(), c.domains.join(", "), totp.to_owned()]
        })
        .collect();
    format!(
        "{header}\n{}",
        render_table_for_width(&headers, &rows, &[0, 2], mode, max_width)
    )
}

/// Renders a crisp one-line confirmation for storing a credential.
#[must_use]
pub fn render_credential_saved_line(summary: &CredentialSummary, mode: ColorMode) -> String {
    let totp = if summary.has_totp {
        " · 2FA TOTP enabled"
    } else {
        ""
    };
    success_badge(
        &format!(
            "Stored credential '{}' (domains: {}{totp}).",
            summary.id,
            summary.domains.join(", ")
        ),
        mode,
    )
}

/// Renders a crisp confirmation for pausing a tab for human takeover, including a resume hint.
#[must_use]
pub fn render_handoff_paused(
    tab_id: &str,
    reason: Option<&str>,
    namespace: &str,
    mode: ColorMode,
) -> String {
    let reason_part = reason
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map_or_else(String::new, |r| format!(" (reason: {r})"));
    let prefix = cli_command_prefix(namespace);
    format!(
        "{}\n{}",
        warning_badge(
            &format!("Paused tab '{tab_id}' for human takeover{reason_part}."),
            mode,
        ),
        muted(
            &format!("Resume when done: {prefix} handoff resume {tab_id}"),
            mode
        )
    )
}

/// Prints `render_status_view` using the current terminal width.
pub fn print_status_view(report: &BrowserStatusReport, mode: ColorMode) {
    println!("{}", render_status_view(report, mode, terminal_width()));
}

/// Prints `render_profiles_view` using the current terminal width.
pub fn print_profiles_view(report: &BrowserProfileListReport, namespace: &str, mode: ColorMode) {
    println!(
        "{}",
        render_profiles_view(report, namespace, mode, terminal_width())
    );
}

/// Prints `render_tabs_view` using the current terminal width.
pub fn print_tabs_view(report: &BrowserTabListReport, mode: ColorMode) {
    println!("{}", render_tabs_view(report, mode, terminal_width()));
}

/// Prints `render_states_view` using the current terminal width.
pub fn print_states_view(report: &BrowserStateListReport, namespace: &str, mode: ColorMode) {
    println!(
        "{}",
        render_states_view(report, namespace, mode, terminal_width())
    );
}

/// Prints `render_credentials_view` using the current terminal width.
pub fn print_credentials_view(report: &CredentialListReport, namespace: &str, mode: ColorMode) {
    println!(
        "{}",
        render_credentials_view(report, namespace, mode, terminal_width())
    );
}

const fn format_enabled(flag: bool) -> &'static str {
    if flag { "enabled" } else { "disabled" }
}

const fn pluralize<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

const fn format_profile_state(running: bool, mode: ColorMode) -> &'static str {
    match (running, mode) {
        (true, ColorMode::Enabled) => "● running",
        (true, ColorMode::Plain) => "running",
        (false, ColorMode::Enabled) => "○ idle",
        (false, ColorMode::Plain) => "idle",
    }
}

fn format_tab_status(status: &TabStatus, active: bool, mode: ColorMode) -> String {
    match (status, active, mode) {
        (TabStatus::Active, true, ColorMode::Enabled) => "● active ★".to_owned(),
        (TabStatus::Active, true, ColorMode::Plain) => "active*".to_owned(),
        (TabStatus::Active, false, ColorMode::Enabled) => "● active".to_owned(),
        (TabStatus::Active, false, ColorMode::Plain) => "active".to_owned(),
        (TabStatus::PausedHandoff { reason, .. }, _, ColorMode::Enabled) => {
            format!("▲ handoff ({reason})")
        }
        (TabStatus::PausedHandoff { reason, .. }, _, ColorMode::Plain) => {
            format!("paused_handoff:{reason}")
        }
    }
}
