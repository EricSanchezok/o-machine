// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, width-injectable terminal presentation formatters for `om-todo`, built exclusively on
//! [`host::theme`] for visual parity with O-Machine's `om` and first-party extension CLIs.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, accent, error_badge, muted, render_header, render_kv_table_for_width,
    render_table_for_width, success_badge, truncate_single_line, warning_badge,
};
use proto::time::format_utc_rfc3339;

use crate::contract::{
    TodoArchiveRecord, TodoClearResponse, TodoHistoryResponse, TodoItem, TodoItemStatus, TodoList,
    TodoListResponse, TodoListState, TodoStatusReport,
};

/// Formats a byte count into concise IEC units (`512 B`, `12.4 KiB`, `1.28 MiB`).
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let val = bytes as f64;
    if val >= MIB {
        format!("{:.2} MiB", val / MIB)
    } else if val >= KIB {
        format!("{:.1} KiB", val / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Renders `om todo status`.
#[must_use]
pub fn render_status(report: &TodoStatusReport, mode: ColorMode, max_width: Option<u16>) -> String {
    let counts = &report.counts;
    let counts_text = format!(
        "{} active · {} paused · {} completed · {} archived",
        counts.active, counts.paused, counts.completed, counts.archived
    );
    let rows = vec![
        ("Lists", counts_text),
        ("Max Items", report.max_items.to_string()),
        (
            "Max Inject",
            format_bytes(u64::try_from(report.max_inject_bytes).unwrap_or(0)),
        ),
        (
            "Retention",
            format!("{} days", report.archive_retention_days),
        ),
        (
            "Storage",
            format!(
                "sqlite v{} · {} · config rev {}",
                report.schema_version,
                format_bytes(report.db_size_bytes),
                report.config_revision,
            ),
        ),
    ];

    let mut out = render_header("Todo Extension Status", mode);
    out.push('\n');
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));
    out
}

/// Renders `om todo list`.
#[must_use]
pub fn render_list(resp: &TodoListResponse, mode: ColorMode, max_width: Option<u16>) -> String {
    let mut out = render_header(&format!("Live Bot Todo Lists ({})", resp.lists.len()), mode);
    out.push('\n');
    if resp.lists.is_empty() {
        out.push_str(&muted("No live Bot todo lists.", mode));
        return out;
    }

    let headers = &[
        "Bot",
        "State",
        "Rev",
        "Progress",
        "Current / Goal",
        "Updated",
    ];
    let rows: Vec<Vec<String>> = resp
        .lists
        .iter()
        .map(|entry| {
            let state_badge = format_list_state(entry.state, mode);
            let progress = format!(
                "{}/{} ({} done)",
                entry.progress.finished(),
                entry.progress.total,
                entry.progress.done
            );
            let focus = entry
                .current_item
                .as_deref()
                .or(entry.goal.as_deref())
                .map_or_else(|| "-".to_owned(), |s| truncate_single_line(s, 48));
            vec![
                entry.bot_id.as_str().to_owned(),
                state_badge,
                format!("r{}", entry.revision),
                progress,
                focus,
                format_utc_rfc3339(entry.updated_at_ms),
            ]
        })
        .collect();

    out.push_str(&render_table_for_width(
        headers,
        &rows,
        &[0, 1, 2, 3],
        mode,
        max_width,
    ));
    if let Some(ref cursor) = resp.next_cursor {
        let _ = write!(out, "\n{}", muted(&format!("Next cursor: {cursor}"), mode));
    }
    out
}

/// Renders `om todo show <bot_id>`.
#[must_use]
pub fn render_show(
    bot_id: &str,
    list: Option<&TodoList>,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Bot Todo: {bot_id}"), mode);
    out.push('\n');
    let Some(list) = list else {
        out.push_str(&muted("No live todo list for this Bot.", mode));
        return out;
    };

    let progress = list.progress();
    let mut meta = vec![
        ("State", format_list_state(list.state, mode)),
        ("Revision", format!("rev {}", list.revision)),
        (
            "Progress",
            format!(
                "{}/{} finished ({} done, {} skipped, {} in_progress, {} blocked, {} pending)",
                progress.finished(),
                progress.total,
                progress.done,
                progress.skipped,
                progress.in_progress,
                progress.blocked,
                progress.pending,
            ),
        ),
        ("Updated", format_utc_rfc3339(list.updated_at_ms)),
    ];
    if let Some(ref goal) = list.goal {
        meta.insert(0, ("Goal", goal.clone()));
    }
    out.push_str(&render_kv_table_for_width(&meta, mode, max_width));
    out.push('\n');
    for item in &list.items {
        append_item_display(&mut out, item, mode);
    }
    out
}

/// Renders `om todo history`.
#[must_use]
pub fn render_history(
    resp: &TodoHistoryResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(
        &format!("Archived Bot Todo History ({})", resp.archives.len()),
        mode,
    );
    out.push('\n');
    if resp.archives.is_empty() {
        out.push_str(&muted("No archived todo snapshots.", mode));
        return out;
    }

    let headers = &[
        "Archive ID",
        "Bot",
        "Reason",
        "Rev",
        "Progress",
        "Goal",
        "Archived",
    ];
    let rows: Vec<Vec<String>> = resp.archives.iter().map(format_archive_row).collect();
    out.push_str(&render_table_for_width(
        headers,
        &rows,
        &[0, 1, 2, 3, 4],
        mode,
        max_width,
    ));
    if let Some(ref cursor) = resp.next_cursor {
        let _ = write!(out, "\n{}", muted(&format!("Next cursor: {cursor}"), mode));
    }
    out
}

/// Renders `om todo clear <bot_id>`.
#[must_use]
pub fn render_clear(resp: &TodoClearResponse, mode: ColorMode) -> String {
    if resp.cleared {
        let archive = resp.archive_id.as_deref().unwrap_or("-");
        format!(
            "{} Cleared live todo list for bot '{}' (archived as {}).",
            success_badge("OK", mode),
            resp.bot_id,
            accent(archive, mode),
        )
    } else {
        muted(
            &format!("Bot '{}' had no live todo list to clear.", resp.bot_id),
            mode,
        )
    }
}

fn format_archive_row(rec: &TodoArchiveRecord) -> Vec<String> {
    let progress = rec.progress();
    let goal = rec
        .goal
        .as_deref()
        .map_or_else(|| "-".to_owned(), |g| truncate_single_line(g, 40));
    vec![
        rec.archive_id.clone(),
        rec.bot_id.as_str().to_owned(),
        rec.reason.to_string(),
        format!("r{}", rec.revision),
        format!("{}/{}", progress.finished(), progress.total),
        goal,
        format_utc_rfc3339(rec.archived_at_ms),
    ]
}

fn format_list_state(state: TodoListState, mode: ColorMode) -> String {
    match state {
        TodoListState::Active => accent("active", mode),
        TodoListState::Paused => warning_badge("paused", mode),
        TodoListState::Completed => success_badge("completed", mode),
    }
}

fn append_item_display(out: &mut String, item: &TodoItem, mode: ColorMode) {
    let glyph = match item.status {
        TodoItemStatus::Pending | TodoItemStatus::Skipped => muted(item.status.glyph(), mode),
        TodoItemStatus::InProgress => accent(item.status.glyph(), mode),
        TodoItemStatus::Blocked => error_badge(item.status.glyph(), mode),
        TodoItemStatus::Done => success_badge(item.status.glyph(), mode),
    };
    let _ = writeln!(out, "{glyph} #{} {}", item.id, item.title);
    if let Some(ref note) = item.note {
        let _ = writeln!(out, "    {}", muted(&format!("note: {note}"), mode));
    }
    if !item.refs.is_empty() {
        let _ = writeln!(
            out,
            "    {}",
            muted(&format!("refs: {}", item.refs.join(", ")), mode)
        );
    }
}
