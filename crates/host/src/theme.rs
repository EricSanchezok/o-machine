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

const TABLE_CYAN: Color = Color::Rgb {
    r: 56,
    g: 189,
    b: 248,
};
const TABLE_EMERALD: Color = Color::Rgb {
    r: 52,
    g: 211,
    b: 153,
};
const TABLE_SLATE: Color = Color::Rgb {
    r: 148,
    g: 163,
    b: 184,
};

/// Minimum plausible terminal width in columns before treating a detected width (such as `0`
/// from uninitialized pseudo-TTYs) as unusable and falling back to `$COLUMNS` or natural width.
const MIN_USABLE_TERMINAL_WIDTH: u16 = 20;
/// Minimum readable content width reserved per flexible column in horizontal mode before
/// switching narrow multi-column tables (`>= 3` columns) to stacked rounded key/value cards.
const MIN_HORIZONTAL_COL_WIDTH: usize = 14;
/// Minimum content width preserved for values in two-column key/value tables before letting
/// unusually long keys wrap naturally.
const MIN_KV_VALUE_WIDTH: usize = 16;
/// Border + cell-padding chrome for a 2-column `UTF8_FULL_CONDENSED` table (`3 * 2 + 1`).
const KV_BORDERED_CHROME_COLS: usize = 7;
/// Separation padding for a 2-column borderless key/value table (`(0, 1)` + `(1, 0)`).
const KV_BORDERLESS_CHROME_COLS: usize = 2;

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

/// Resolves [`ColorMode`] from stdout TTY status and an injected `NO_COLOR` flag.
#[inline]
#[must_use]
pub fn detect_color_mode_from(no_color: bool) -> ColorMode {
    ColorMode::resolve(is_stdout_tty(), no_color)
}

/// Pretty-prints any `Serialize` value as JSON to `stdout`.
pub fn print_json<T: serde::Serialize>(value: &T) -> crate::error::Result<()> {
    let rendered = serde_json::to_string_pretty(value)
        .map_err(|err| crate::error::HostError::Serialization(format!("encode json: {err}")))?;
    println!("{rendered}");
    Ok(())
}

/// Collapses newlines and truncates `raw` to at most `max_chars` Unicode scalar values.
#[must_use]
pub fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let single = raw.replace(['\r', '\n'], " ");
    let trimmed = single.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Pure resolution of usable terminal column width from an OS PTY probe and optional `$COLUMNS`
/// fallback, rejecting zero/bogus pseudo-TTY widths (`< 20` cols) so tables never crush to 1-char
/// vertical columns inside `script`, CI PTYs, or newly created Docker PTYs.
#[must_use]
pub fn resolve_terminal_width(detected: Option<u16>, columns_env: Option<&str>) -> Option<u16> {
    detected
        .filter(|&w| w >= MIN_USABLE_TERMINAL_WIDTH)
        .or_else(|| {
            columns_env
                .and_then(|raw| raw.trim().parse::<u16>().ok())
                .filter(|&w| w >= MIN_USABLE_TERMINAL_WIDTH)
        })
}

/// Returns the detected usable terminal column width for `stdout`, or `None` when unknown or
/// uninitialized (such as `0` cols inside pseudo-TTYs like `script` or CI containers).
#[must_use]
pub fn terminal_width() -> Option<u16> {
    resolve_terminal_width(Table::new().width(), None)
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
    render_kv_table_for_width(rows, mode, terminal_width())
}

/// Renders a two-column key/value summary card bounded to `max_width` (pure width-injectable
/// variant shared by terminal rendering and deterministic unit tests).
#[must_use]
pub fn render_kv_table_for_width(
    rows: &[(&str, String)],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut table = Table::new();
    table.set_content_arrangement(ContentArrangement::Dynamic);
    let chrome = match mode {
        ColorMode::Enabled => {
            table.load_style(UTF8_FULL_CONDENSED.with_rounded_corners());
            for (key, value) in rows {
                table.add_row(vec![Cell::new(*key).fg(TABLE_CYAN), Cell::new(value)]);
            }
            KV_BORDERED_CHROME_COLS
        }
        ColorMode::Plain => {
            table.load_style(NOTHING);
            for (key, value) in rows {
                table.add_row(vec![Cell::new(format!("{key}:")), Cell::new(value)]);
            }
            4
        }
    };
    if let Some(w) = max_width {
        table.set_width(w);
    }
    let max_key_w = table
        .column_max_content_widths()
        .first()
        .copied()
        .map_or(0, usize::from);
    let can_pin_key =
        max_width.is_none_or(|w| usize::from(w) >= max_key_w + chrome + MIN_KV_VALUE_WIDTH);
    if can_pin_key && let Some(col) = table.column_mut(0) {
        col.set_constraint(ColumnConstraint::ContentWidth);
    }
    table.to_string()
}

/// Renders a borderless two-column aligned key/value block bounded to `max_width`, intended for
/// embedding inside outer boxed containers (such as `cliclack::note`) without nested borders.
#[must_use]
pub fn render_kv_borderless(
    rows: &[(&str, String)],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut table = Table::new();
    table
        .set_content_arrangement(ContentArrangement::Dynamic)
        .load_style(NOTHING);
    match mode {
        ColorMode::Enabled => {
            for (key, value) in rows {
                table.add_row(vec![Cell::new(*key).fg(TABLE_CYAN), Cell::new(value)]);
            }
        }
        ColorMode::Plain => {
            for (key, value) in rows {
                table.add_row(vec![Cell::new(format!("{key}:")), Cell::new(value)]);
            }
        }
    }
    if let Some(col) = table.column_mut(0) {
        col.set_padding((0, 1));
    }
    if let Some(col) = table.column_mut(1) {
        col.set_padding((1, 0));
    }
    if let Some(w) = max_width {
        table.set_width(w);
    }
    let max_key_w = table
        .column_max_content_widths()
        .first()
        .copied()
        .map_or(0, usize::from);
    let can_pin_key = max_width.is_none_or(|w| {
        usize::from(w) >= max_key_w + KV_BORDERLESS_CHROME_COLS + MIN_KV_VALUE_WIDTH
    });
    if can_pin_key && let Some(col) = table.column_mut(0) {
        col.set_constraint(ColumnConstraint::ContentWidth);
    }
    table.trim_fmt()
}

/// Renders a responsive multi-column table with O-Machine header accents and priority-ordered
/// `ContentWidth` column pins:
/// - **Wide**: natural horizontal rounded table (`ContentArrangement::Dynamic`).
/// - **Medium**: budget-aware selective pinning strictly bounded to terminal width (zero
///   1-char vertical letter collapse and zero broken borders).
/// - **Narrow (`>= 3` columns)**: automatic stacked rounded key/value cards with uniform width
///   so IDs, labels, and URLs stay unbroken and copy-pasteable.
/// - **`ColorMode::Plain`**: flat unbordered `NOTHING` table for pipes, CI logs, and `NO_COLOR`.
#[must_use]
pub fn render_table(
    headers: &[&str],
    rows: &[Vec<String>],
    content_width_cols: &[usize],
    mode: ColorMode,
) -> String {
    render_table_for_width(headers, rows, content_width_cols, mode, terminal_width())
}

/// Renders a responsive multi-column table bounded to `max_width` (pure width-injectable
/// variant shared by terminal rendering and deterministic unit tests).
#[must_use]
pub fn render_table_for_width(
    headers: &[&str],
    rows: &[Vec<String>],
    content_width_cols: &[usize],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    if mode == ColorMode::Plain {
        return render_plain_table(headers, rows, content_width_cols);
    }

    let mut table = build_styled_table(headers, rows);
    let natural_widths: Vec<usize> = table
        .column_max_content_widths()
        .into_iter()
        .map(usize::from)
        .collect();
    let col_count = natural_widths.len();
    let chrome = col_count * 3 + 1;
    let natural_total = natural_widths.iter().sum::<usize>() + chrome;

    // Regime 1: fits naturally (or width unknown) — render full horizontal table with all pins.
    let Some(max_w) = max_width else {
        apply_column_pins(&mut table, content_width_cols);
        return table.to_string();
    };
    let budget = usize::from(max_w);
    if natural_total <= budget {
        table.set_width(max_w);
        apply_column_pins(&mut table, content_width_cols);
        return table.to_string();
    }

    let min_cols: Vec<usize> = natural_widths
        .iter()
        .map(|&w| w.min(MIN_HORIZONTAL_COL_WIDTH))
        .collect();
    let min_horizontal_total = min_cols.iter().sum::<usize>() + chrome;

    // Regime 3: narrow split pane — switch multi-column records to stacked rounded KV cards.
    if headers.len() >= 3 && !rows.is_empty() && budget < min_horizontal_total {
        return render_stacked_kv_cards(headers, rows, max_w);
    }

    // Regime 2: medium horizontal — pin priority columns only while reserving `min_cols` for others.
    table.set_width(max_w);
    let mut pinned = vec![false; col_count];
    for &col_idx in content_width_cols {
        if col_idx >= col_count || pinned[col_idx] {
            continue;
        }
        let required: usize = chrome
            + (0..col_count)
                .map(|i| {
                    if pinned[i] || i == col_idx {
                        natural_widths[i]
                    } else {
                        min_cols[i]
                    }
                })
                .sum::<usize>();
        if required <= budget {
            pinned[col_idx] = true;
            if let Some(col) = table.column_mut(col_idx) {
                col.set_constraint(ColumnConstraint::ContentWidth);
            }
        }
    }
    table.to_string()
}

fn render_plain_table(
    headers: &[&str],
    rows: &[Vec<String>],
    content_width_cols: &[usize],
) -> String {
    let mut table = Table::new();
    table
        .set_content_arrangement(ContentArrangement::Disabled)
        .load_style(NOTHING);
    table.set_header(headers.iter().copied());
    for row in rows {
        table.add_row(row.iter().map(Cell::new));
    }
    apply_column_pins(&mut table, content_width_cols);
    table.to_string()
}

fn build_styled_table(headers: &[&str], rows: &[Vec<String>]) -> Table {
    let mut table = Table::new();
    table
        .set_content_arrangement(ContentArrangement::Dynamic)
        .load_style(UTF8_FULL_CONDENSED.with_rounded_corners());
    let styled_headers: Vec<Cell> = headers
        .iter()
        .enumerate()
        .map(|(idx, title)| {
            let color = match idx {
                0 => TABLE_CYAN,
                1 => TABLE_EMERALD,
                _ => TABLE_SLATE,
            };
            Cell::new(*title).fg(color)
        })
        .collect();
    table.set_header(styled_headers);
    for row in rows {
        table.add_row(row.iter().map(Cell::new));
    }
    table
}

fn apply_column_pins(table: &mut Table, content_width_cols: &[usize]) {
    for &col_idx in content_width_cols {
        if let Some(col) = table.column_mut(col_idx) {
            col.set_constraint(ColumnConstraint::ContentWidth);
        }
    }
}

fn render_stacked_kv_cards(headers: &[&str], rows: &[Vec<String>], max_w: u16) -> String {
    let mut probe = Table::new();
    for row in rows {
        for (idx, header) in headers.iter().enumerate() {
            let value = row.get(idx).map_or("", String::as_str);
            probe.add_row(vec![Cell::new(*header), Cell::new(value)]);
        }
    }
    let widths = probe.column_max_content_widths();
    let max_key_w = widths.first().copied().map_or(0, usize::from);
    let max_val_w = widths.get(1).copied().map_or(0, usize::from);
    let natural_card_w = max_key_w + max_val_w + KV_BORDERED_CHROME_COLS;
    let card_w = u16::try_from(natural_card_w.min(usize::from(max_w))).unwrap_or(max_w);
    let pin_key = usize::from(card_w) >= max_key_w + KV_BORDERED_CHROME_COLS + MIN_KV_VALUE_WIDTH;

    let cards: Vec<String> = rows
        .iter()
        .map(|row| {
            let mut card = Table::new();
            card.set_content_arrangement(ContentArrangement::DynamicFullWidth)
                .load_style(UTF8_FULL_CONDENSED.with_rounded_corners())
                .set_width(card_w);
            for (idx, header) in headers.iter().enumerate() {
                let value = row.get(idx).map_or("", String::as_str);
                card.add_row(vec![Cell::new(*header).fg(TABLE_CYAN), Cell::new(value)]);
            }
            if pin_key && let Some(col) = card.column_mut(0) {
                col.set_constraint(ColumnConstraint::ContentWidth);
            }
            card.to_string()
        })
        .collect();
    cards.join("\n")
}

/// Renders the self-documenting environment registry table for `config env`.
#[must_use]
pub fn render_env_table(
    entries: &[(&'static EnvVarSpec, EnvVarStatus)],
    mode: ColorMode,
) -> String {
    render_env_table_for_width(entries, mode, terminal_width())
}

/// Renders the environment registry table bounded to `max_width` (width-injectable for tests).
#[must_use]
pub fn render_env_table_for_width(
    entries: &[(&'static EnvVarSpec, EnvVarStatus)],
    mode: ColorMode,
    max_width: Option<u16>,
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
    render_table_for_width(
        &["Variable", "Current", "Description"],
        &rows,
        &[1, 0],
        mode,
        max_width,
    )
}
