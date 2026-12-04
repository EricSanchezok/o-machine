// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cohesive O-Machine terminal visual palette (`owo-colors`) and rounded UTF-8 table presets
//! (`comfy-table`), with automatic plain-text degradation under `NO_COLOR` or non-TTY streams.

use std::io::{IsTerminal as _, stdout};

use comfy_table::presets::{NOTHING, UTF8_FULL_CONDENSED};
use comfy_table::{Cell, Color, ColumnConstraint, ContentArrangement, Table};
use owo_colors::{OwoColorize as _, Rgb};

use crate::env::{EnvVarSpec, EnvVarStatus, ProviderEnvStatus, is_no_color_set};

const ACCENT_CYAN: Rgb = Rgb(56, 189, 248);
const ACCENT_TEAL: Rgb = Rgb(45, 212, 191);
const EMERALD: Rgb = Rgb(52, 211, 153);
const AMBER: Rgb = Rgb(251, 191, 36);
const CORAL: Rgb = Rgb(248, 113, 113);
const SLATE_MUTED: Rgb = Rgb(148, 163, 184);

/// Whether terminal styling (truecolor ANSI + rounded box borders) should be emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// Rich truecolor + rounded UTF-8 tables (interactive TTY without `NO_COLOR`).
    Enabled,
    /// Clean plain text suitable for pipes, CI logs, and `NO_COLOR=1`.
    Plain,
}

impl ColorMode {
    /// Auto-detects color capability from `stdout` TTY state and the `NO_COLOR` convention.
    #[must_use]
    pub fn detect() -> Self {
        if stdout().is_terminal() && !is_no_color_set() {
            Self::Enabled
        } else {
            Self::Plain
        }
    }
}

/// Renders the minimal geometric O-Machine wordmark header (hook point for a future brand ASCII logo).
#[must_use]
pub fn render_header(subtitle: &str, mode: ColorMode) -> String {
    let version = env!("CARGO_PKG_VERSION");
    match mode {
        ColorMode::Enabled => format!(
            "{}  {}  {}",
            "◆ O-MACHINE".color(ACCENT_CYAN).bold(),
            format!("v{version}").color(SLATE_MUTED),
            format!("· {subtitle}").color(ACCENT_TEAL)
        ),
        ColorMode::Plain => format!("O-MACHINE v{version} · {subtitle}"),
    }
}

/// Styles a primary accent string (cyan bold when colored).
#[must_use]
pub fn accent(text: &str, mode: ColorMode) -> String {
    match mode {
        ColorMode::Enabled => format!("{}", text.color(ACCENT_CYAN).bold()),
        ColorMode::Plain => text.to_owned(),
    }
}

/// Styles secondary muted metadata text.
#[must_use]
pub fn muted(text: &str, mode: ColorMode) -> String {
    match mode {
        ColorMode::Enabled => format!("{}", text.color(SLATE_MUTED)),
        ColorMode::Plain => text.to_owned(),
    }
}

/// Styles an active autonomous-engine status footer line (e.g. `● Running · Press Ctrl+C to stop`).
#[must_use]
pub fn running_badge(status: &str, hint: &str, mode: ColorMode) -> String {
    match mode {
        ColorMode::Enabled => format!(
            "{} {} {}",
            "●".color(EMERALD).bold(),
            status.bold(),
            format!("· {hint}").color(SLATE_MUTED)
        ),
        ColorMode::Plain => format!("[{}] {hint}", status.to_ascii_lowercase()),
    }
}

/// Styles a success status indicator line.
#[must_use]
pub fn success_badge(text: &str, mode: ColorMode) -> String {
    match mode {
        ColorMode::Enabled => format!("{} {}", "✓".color(EMERALD).bold(), text),
        ColorMode::Plain => format!("[ok] {text}"),
    }
}

/// Styles an advisory warning line.
#[must_use]
pub fn warning_badge(text: &str, mode: ColorMode) -> String {
    match mode {
        ColorMode::Enabled => format!("{} {}", "▲".color(AMBER).bold(), text.color(AMBER)),
        ColorMode::Plain => format!("warning: {text}"),
    }
}

/// Styles an error line.
#[must_use]
pub fn error_badge(text: &str, mode: ColorMode) -> String {
    match mode {
        ColorMode::Enabled => format!("{} {}", "✕".color(CORAL).bold(), text.color(CORAL)),
        ColorMode::Plain => format!("error: {text}"),
    }
}

/// Renders a crisp two-column key/value summary card using rounded UTF-8 borders on TTYs and
/// clean aligned plain text when piped.
#[must_use]
pub fn render_kv_table(rows: &[(&str, String)], mode: ColorMode) -> String {
    let mut table = Table::new();
    table.set_content_arrangement(ContentArrangement::Dynamic);
    match mode {
        ColorMode::Enabled => {
            table.load_style(UTF8_FULL_CONDENSED.with_rounded_corners());
            for (key, value) in rows {
                table.add_row(vec![
                    Cell::new(*key).fg(Color::Rgb {
                        r: 56,
                        g: 189,
                        b: 248,
                    }),
                    Cell::new(value),
                ]);
            }
        }
        ColorMode::Plain => {
            table.load_style(NOTHING);
            for (key, value) in rows {
                table.add_row(vec![Cell::new(format!("{key}:")), Cell::new(value)]);
            }
        }
    }
    if let Some(col) = table.column_mut(0) {
        col.set_constraint(ColumnConstraint::ContentWidth);
    }
    table.to_string()
}

/// Renders the self-documenting environment registry table for `o-machine-server config env`.
#[must_use]
pub fn render_env_table(
    entries: &[(&'static EnvVarSpec, EnvVarStatus)],
    mode: ColorMode,
) -> String {
    let mut table = Table::new();
    match mode {
        ColorMode::Enabled => {
            table
                .set_content_arrangement(ContentArrangement::DynamicFullWidth)
                .load_style(UTF8_FULL_CONDENSED.with_rounded_corners());
            table.set_header(vec![
                Cell::new("Variable").fg(Color::Rgb {
                    r: 56,
                    g: 189,
                    b: 248,
                }),
                Cell::new("Current").fg(Color::Rgb {
                    r: 52,
                    g: 211,
                    b: 153,
                }),
                Cell::new("Description").fg(Color::Rgb {
                    r: 148,
                    g: 163,
                    b: 184,
                }),
            ]);
        }
        ColorMode::Plain => {
            table
                .set_content_arrangement(ContentArrangement::Disabled)
                .load_style(NOTHING);
            table.set_header(vec!["Variable", "Current", "Description"]);
        }
    }

    for (spec, status) in entries {
        let current = match status {
            EnvVarStatus::Unset => "<unset>".to_owned(),
            EnvVarStatus::Set(val) => val.clone(),
            EnvVarStatus::SetRedacted => "[SET]".to_owned(),
        };
        let detail = format!(
            "{} · {} (default: {})",
            spec.scope, spec.description, spec.default_hint
        );
        table.add_row(vec![
            Cell::new(spec.name),
            Cell::new(current),
            Cell::new(detail),
        ]);
    }
    if let Some(col) = table.column_mut(0) {
        col.set_constraint(ColumnConstraint::ContentWidth);
    }
    if let Some(col) = table.column_mut(1) {
        col.set_constraint(ColumnConstraint::ContentWidth);
    }
    table.to_string()
}

/// Renders active LLM provider credentials (values always redacted) with single-track provenance
/// (`process` vs `secrets.env`) for `o-machine-server config env`.
#[must_use]
pub fn render_provider_env_table(entries: &[ProviderEnvStatus], mode: ColorMode) -> String {
    let mut table = Table::new();
    match mode {
        ColorMode::Enabled => {
            table
                .set_content_arrangement(ContentArrangement::DynamicFullWidth)
                .load_style(UTF8_FULL_CONDENSED.with_rounded_corners());
            table.set_header(vec![
                Cell::new("Provider").fg(Color::Rgb {
                    r: 56,
                    g: 189,
                    b: 248,
                }),
                Cell::new("Variable").fg(Color::Rgb {
                    r: 52,
                    g: 211,
                    b: 153,
                }),
                Cell::new("Status").fg(Color::Rgb {
                    r: 148,
                    g: 163,
                    b: 184,
                }),
            ]);
        }
        ColorMode::Plain => {
            table
                .set_content_arrangement(ContentArrangement::Disabled)
                .load_style(NOTHING);
            table.set_header(vec!["Provider", "Variable", "Status"]);
        }
    }

    for entry in entries {
        let status = if entry.shadows_process_env {
            "[SET · secrets.env (overrides env)]".to_owned()
        } else {
            format!("[SET · {}]", entry.source.as_str())
        };
        table.add_row(vec![
            Cell::new(format!("{} ({})", entry.provider_name, entry.provider_id)),
            Cell::new(&entry.env_var),
            Cell::new(status),
        ]);
    }
    if let Some(col) = table.column_mut(1) {
        col.set_constraint(ColumnConstraint::ContentWidth);
    }
    if let Some(col) = table.column_mut(2) {
        col.set_constraint(ColumnConstraint::ContentWidth);
    }
    table.to_string()
}
