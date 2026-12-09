// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure Agent-Native projection and Markdown export formatters for `om-ext-todo`.
//!
//! All model-facing text obeys `.agents/skills/agent-native-surface/SKILL.md`:
//! - Unescaped compact plain-text layout (zero JSON double-escaping).
//! - Unified `<todo_list rev="..." state="..." progress="...">` semantic XML envelope.
//! - Deterministic UTF-8 byte-budget truncation prioritizing unfinished steps and recent findings.
//! - Zero internal architecture jargon (`Zone`, `EventStore`, `BotRecord`, raw epoch ms).

use std::fmt::Write as _;

use proto::time::format_utc_rfc3339;

use crate::contract::{TodoArchiveRecord, TodoItem, TodoList, TodoListState};

/// Renders the compact Agent-Native tool receipt returned directly by `set` and `update`.
#[must_use]
pub fn render_tool_receipt(list: &TodoList) -> String {
    render_todo_envelope(list, usize::MAX, None)
}

/// Renders the concise receipt returned when `set(items: [])` clears a Bot's list.
#[must_use]
pub fn render_cleared_receipt(previous_revision: Option<u64>) -> String {
    match previous_revision {
        Some(rev) => format!("Todo list cleared (archived rev={rev})."),
        None => "Todo list is already empty.".to_owned(),
    }
}

/// Renders the `<todo_list ...>` block injected by `BeforeInfer` strictly within `max_bytes`.
///
/// When `list.state == TodoListState::Paused`, appends one concise footer naming the linked
/// `update` and `set` capabilities so a waking Bot knows how to resume or replace the list.
#[must_use]
pub fn render_before_infer_block(
    list: &TodoList,
    max_bytes: usize,
    wire_update_tool: &str,
    wire_set_tool: &str,
) -> Option<String> {
    if list.items.is_empty() || max_bytes == 0 {
        return None;
    }
    let paused_footer = (list.state == TodoListState::Paused).then(|| {
        format!(
            "Previous turn ended with unfinished items; continue with `{wire_update_tool}` or replace with `{wire_set_tool}` if starting a new task."
        )
    });
    let rendered = render_todo_envelope(list, max_bytes, paused_footer.as_deref());
    if rendered.is_empty() || rendered.len() > max_bytes {
        return None;
    }
    Some(rendered)
}

/// Renders a human-readable Markdown export of live lists and optional archived snapshots.
#[must_use]
pub fn render_markdown_export(
    live: &[TodoList],
    history: &[TodoArchiveRecord],
    include_history: bool,
) -> String {
    let mut out = String::from("# O-Machine Bot Todo Export\n");

    if live.is_empty() {
        out.push_str("\n## Live Lists\n\n_None._\n");
    } else {
        out.push_str("\n## Live Lists\n");
        for list in live {
            let progress = list.progress();
            let _ = write!(
                out,
                "\n### Bot `{}` (rev {} · {} · {}/{} finished · updated {})\n",
                list.bot_id,
                list.revision,
                list.state,
                progress.finished(),
                progress.total,
                format_utc_rfc3339(list.updated_at_ms),
            );
            if let Some(ref goal) = list.goal {
                let _ = writeln!(out, "\nGoal: {goal}");
            }
            out.push('\n');
            for item in &list.items {
                append_item_lines(&mut out, item, true, false);
            }
        }
    }

    if include_history {
        if history.is_empty() {
            out.push_str("\n## Archived History\n\n_None._\n");
        } else {
            out.push_str("\n## Archived History\n");
            for rec in history {
                let progress = rec.progress();
                let _ = write!(
                    out,
                    "\n### Bot `{}` · `{}` (rev {} · {} · {}/{} finished · archived {})\n",
                    rec.bot_id,
                    rec.archive_id,
                    rec.revision,
                    rec.reason,
                    progress.finished(),
                    progress.total,
                    format_utc_rfc3339(rec.archived_at_ms),
                );
                if let Some(ref goal) = rec.goal {
                    let _ = writeln!(out, "\nGoal: {goal}");
                }
                out.push('\n');
                for item in &rec.items {
                    append_item_lines(&mut out, item, true, false);
                }
            }
        }
    }

    out
}

fn render_todo_envelope(list: &TodoList, max_bytes: usize, footer: Option<&str>) -> String {
    let progress = list.progress();
    let open_tag = format!(
        "<todo_list rev=\"{}\" state=\"{}\" progress=\"{}/{}\">\n",
        list.revision,
        list.state.as_str(),
        progress.finished(),
        progress.total,
    );
    let close_tag = "</todo_list>";

    let full = assemble_envelope(&open_tag, close_tag, list, &list.items, true, None, footer);
    if full.len() <= max_bytes {
        return full;
    }

    // Tier 1: compact notes/refs on completed/skipped items while keeping unfinished items rich.
    let compact_terminal =
        assemble_envelope(&open_tag, close_tag, list, &list.items, false, None, footer);
    if compact_terminal.len() <= max_bytes {
        return compact_terminal;
    }

    // Tier 2: prioritize unfinished items first, then keep as many recent terminal items as fit.
    let mut unfinished = Vec::new();
    let mut terminal = Vec::new();
    for item in &list.items {
        if item.status.is_terminal() {
            terminal.push(item.clone());
        } else {
            unfinished.push(item.clone());
        }
    }

    // Try including a suffix of recent terminal items + all unfinished items.
    for drop_terminal in 1..=terminal.len() {
        let mut subset = Vec::with_capacity(terminal.len() - drop_terminal + unfinished.len());
        let kept_terminal_ids: std::collections::HashSet<u32> = terminal[drop_terminal..]
            .iter()
            .map(|item| item.id)
            .collect();
        for item in &list.items {
            if !item.status.is_terminal() || kept_terminal_ids.contains(&item.id) {
                subset.push(item.clone());
            }
        }
        let omitted_line = format!("... ({drop_terminal} earlier finished item(s) omitted)");
        let candidate = assemble_envelope(
            &open_tag,
            close_tag,
            list,
            &subset,
            false,
            Some(&omitted_line),
            footer,
        );
        if candidate.len() <= max_bytes {
            return candidate;
        }
    }

    // Tier 3: hard UTF-8 safe truncation inside the XML envelope when budget is very tight.
    // Prioritize unfinished items over finished items so active steps are never crowded out.
    let overhead = open_tag.len() + close_tag.len() + "\n... (truncated)\n".len();
    if max_bytes < overhead {
        return String::new();
    }
    let body_budget = max_bytes.saturating_sub(overhead);
    let tier3_source = if unfinished.is_empty() {
        compact_terminal
    } else {
        let omitted = (!terminal.is_empty())
            .then(|| format!("... ({} finished item(s) omitted)", terminal.len()));
        assemble_envelope(
            &open_tag,
            close_tag,
            list,
            &unfinished,
            false,
            omitted.as_deref(),
            footer,
        )
    };
    let inner_end = tier3_source
        .len()
        .saturating_sub(close_tag.len())
        .max(open_tag.len());
    let inner = &tier3_source[open_tag.len()..inner_end];
    let cut = floor_char_boundary(inner, body_budget);
    let mut out = String::with_capacity(max_bytes);
    out.push_str(&open_tag);
    out.push_str(inner[..cut].trim_end());
    out.push_str("\n... (truncated)\n");
    out.push_str(close_tag);
    out
}

fn assemble_envelope(
    open_tag: &str,
    close_tag: &str,
    list: &TodoList,
    items: &[TodoItem],
    include_terminal_details: bool,
    omitted_banner: Option<&str>,
    footer: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(open_tag);
    if let Some(ref goal) = list.goal {
        let _ = writeln!(out, "Goal: {}", escape_xml_text(goal));
    }
    if let Some(banner) = omitted_banner {
        let _ = writeln!(out, "{banner}");
    }
    for item in items {
        let include_details = include_terminal_details || !item.status.is_terminal();
        append_item_lines(&mut out, item, include_details, true);
    }
    if let Some(note) = footer {
        let _ = writeln!(out, "{note}");
    }
    out.push_str(close_tag);
    out
}

fn append_item_lines(out: &mut String, item: &TodoItem, include_details: bool, escape_xml: bool) {
    let format_text = |s: &str| {
        if escape_xml {
            escape_xml_text(s)
        } else {
            s.to_owned()
        }
    };
    let _ = writeln!(
        out,
        "{} #{} {}",
        item.status.glyph(),
        item.id,
        format_text(&item.title),
    );
    if !include_details {
        return;
    }
    match (item.note.as_deref(), item.refs.is_empty()) {
        (Some(note), false) => {
            let formatted_refs = item
                .refs
                .iter()
                .map(|r| format_text(r))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "    note: {} | refs: {formatted_refs}",
                format_text(note)
            );
        }
        (Some(note), true) => {
            let _ = writeln!(out, "    note: {}", format_text(note));
        }
        (None, false) => {
            let formatted_refs = item
                .refs
                .iter()
                .map(|r| format_text(r))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "    refs: {formatted_refs}");
        }
        (None, true) => {}
    }
}

/// Neutralizes case-insensitive `<todo_list` / `</todo_list` breakout tags inside item text.
fn escape_xml_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("todo_list") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + 8);
    let bytes = text.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && (lower_bytes[i..].starts_with(b"</todo_list")
                || lower_bytes[i..].starts_with(b"<todo_list"))
        {
            out.push_str("&lt;");
            i += 1;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}
