// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cohesive O-Machine terminal visual palette (`owo-colors`) and rounded UTF-8 table presets
//! (`comfy-table`), with automatic plain-text degradation under `NO_COLOR` or non-TTY streams.

use std::io::{IsTerminal as _, stdin, stdout};

use comfy_table::presets::{NOTHING, UTF8_FULL_CONDENSED};
use comfy_table::{Cell, Color, ColumnConstraint, ContentArrangement, Table};
use owo_colors::{OwoColorize as _, Rgb};

use crate::env::{EnvVarSpec, EnvVarStatus};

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
    /// Pure resolution from stdout TTY state and `NO_COLOR` presence.
    #[inline]
    #[must_use]
    pub const fn resolve(is_tty: bool, no_color: bool) -> Self {
        if is_tty && !no_color {
            Self::Enabled
        } else {
            Self::Plain
        }
    }
}

/// Returns `true` when both `stdin` and `stdout` are attached to an interactive terminal.
#[must_use]
pub fn is_interactive_tty() -> bool {
    stdin().is_terminal() && stdout().is_terminal()
}

/// Returns `true` when `stdout` is attached to an interactive terminal.
#[must_use]
pub fn is_stdout_tty() -> bool {
    stdout().is_terminal()
}

/// Renders the minimal geometric O-Machine wordmark header.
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

/// Styles an active status footer line (e.g. `● Running · Press Ctrl+C to stop`).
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

/// Formats a positive millisecond duration into a compact human-readable unit (`5m`, `2h`, `90s`).
#[must_use]
pub fn format_ttl_short(ttl_ms: i64) -> String {
    let secs = ttl_ms.max(0) / 1000;
    if secs >= 3600 && secs % 3600 == 0 {
        format!("{}h", secs / 3600)
    } else if secs >= 60 && secs % 60 == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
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

/// Renders a multi-column table with O-Machine header accents and optional `ContentWidth` column
/// pins (preventing narrow status/ID columns from wrapping vertically).
#[must_use]
pub fn render_table(
    headers: &[&str],
    rows: &[Vec<String>],
    content_width_cols: &[usize],
    mode: ColorMode,
) -> String {
    let mut table = Table::new();
    match mode {
        ColorMode::Enabled => {
            table
                .set_content_arrangement(ContentArrangement::DynamicFullWidth)
                .load_style(UTF8_FULL_CONDENSED.with_rounded_corners());
            let styled_headers: Vec<Cell> = headers
                .iter()
                .enumerate()
                .map(|(idx, title)| {
                    let color = match idx {
                        0 => Color::Rgb {
                            r: 56,
                            g: 189,
                            b: 248,
                        },
                        1 => Color::Rgb {
                            r: 52,
                            g: 211,
                            b: 153,
                        },
                        _ => Color::Rgb {
                            r: 148,
                            g: 163,
                            b: 184,
                        },
                    };
                    Cell::new(*title).fg(color)
                })
                .collect();
            table.set_header(styled_headers);
        }
        ColorMode::Plain => {
            table
                .set_content_arrangement(ContentArrangement::Disabled)
                .load_style(NOTHING);
            table.set_header(headers.iter().copied());
        }
    }

    for row in rows {
        table.add_row(row.iter().map(Cell::new));
    }
    for &col_idx in content_width_cols {
        if let Some(col) = table.column_mut(col_idx) {
            col.set_constraint(ColumnConstraint::ContentWidth);
        }
    }
    table.to_string()
}

/// Renders the self-documenting environment registry table for `config env`.
#[must_use]
pub fn render_env_table(
    entries: &[(&'static EnvVarSpec, EnvVarStatus)],
    mode: ColorMode,
) -> String {
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|(spec, status)| {
            let current = match status {
                EnvVarStatus::Unset => "<unset>".to_owned(),
                EnvVarStatus::Set(val) => val.clone(),
                EnvVarStatus::SetRedacted => "[SET]".to_owned(),
            };
            let detail = format!(
                "{} · {} (default: {})",
                spec.scope, spec.description, spec.default_hint
            );
            vec![spec.name.to_owned(), current, detail]
        })
        .collect();
    render_table(
        &["Variable", "Current", "Description"],
        &rows,
        &[0, 1],
        mode,
    )
}
