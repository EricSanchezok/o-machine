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
    TodoArchiveRecord, TodoChangeKind, TodoClearResponse, TodoHistoryListResponse, TodoItem,
    TodoItemStatus, TodoList, TodoListArchivedSignal, TodoListChangedSignal, TodoListResponse,
    TodoListState, TodoProgress, TodoSetResponse, TodoStatusReport, TodoUpdateResponse,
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

/// Renders `om todo list` (including optional inline checklists when `--items` was passed).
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
            let blocked_suffix = if entry.progress.has_blocked() {
                format!(", {} blocked", entry.progress.blocked)
            } else {
                String::new()
            };
            let progress = format!(
                "{}/{} ({} done{blocked_suffix})",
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
                format_list_state(entry.state, mode),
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

    for entry in &resp.lists {
        if let Some(ref items) = entry.items {
            let _ = writeln!(out, "\n{}", accent(entry.bot_id.as_str(), mode));
            for item in items {
                append_item_display(&mut out, item, mode);
            }
        }
    }

    if let Some(ref cursor) = resp.next_cursor {
        let _ = write!(out, "\n{}", muted(&format!("Next cursor: {cursor}"), mode));
    }
    out
}

/// Renders `om todo show <bot_id>`, falling back cleanly to `last_archive` when no live list exists.
#[must_use]
pub fn render_show(
    bot_id: &str,
    list: Option<&TodoList>,
    last_archive: Option<&TodoArchiveRecord>,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Bot Todo: {bot_id}"), mode);
    out.push('\n');

    if let Some(list) = list {
        append_live_details(&mut out, list, mode, max_width);
        return out;
    }

    if let Some(archive) = last_archive {
        out.push_str(&muted(
            "No live todo list — showing most recent archived run:",
            mode,
        ));
        out.push('\n');
        append_archive_details(&mut out, archive, mode, max_width);
        return out;
    }

    out.push_str(&muted("No live or archived todo list for this Bot.", mode));
    out
}

/// Renders `om todo set` response.
#[must_use]
pub fn render_set_result(
    bot_id: &str,
    resp: &TodoSetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    if resp.cleared {
        return match resp.archived_previous_id.as_deref() {
            Some(archive_id) => format!(
                "{} Cleared live todo list for bot '{bot_id}' (archived as {}).",
                success_badge("OK", mode),
                accent(archive_id, mode),
            ),
            None => muted(&format!("Bot '{bot_id}' had no live todo list."), mode),
        };
    }

    let mut out = render_header(&format!("Updated Bot Todo: {bot_id}"), mode);
    out.push('\n');
    if let Some(ref archive_id) = resp.archived_previous_id {
        let _ = writeln!(
            out,
            "{}",
            muted(&format!("Previous list archived as {archive_id}."), mode)
        );
    }
    if let Some(ref list) = resp.list {
        append_live_details(&mut out, list, mode, max_width);
    }
    out
}

/// Renders `om todo add` and `om todo mark` responses.
#[must_use]
pub fn render_update_result(
    resp: &TodoUpdateResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Updated Bot Todo: {}", resp.list.bot_id), mode);
    out.push('\n');
    append_live_details(&mut out, &resp.list, mode, max_width);
    out
}

/// Renders `om todo history list`.
#[must_use]
pub fn render_history_list(
    resp: &TodoHistoryListResponse,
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

/// Renders `om todo history show <archive_id>`.
#[must_use]
pub fn render_history_show(
    archive_id: &str,
    archive: Option<&TodoArchiveRecord>,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header(&format!("Archived Todo: {archive_id}"), mode);
    out.push('\n');
    let Some(archive) = archive else {
        out.push_str(&muted("Archived todo snapshot not found.", mode));
        return out;
    };
    append_archive_details(&mut out, archive, mode, max_width);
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

/// Renders a single live `todo.list.changed` signal line for `om todo watch`.
#[must_use]
pub fn render_watch_changed(sig: &TodoListChangedSignal, ts_ms: i64, mode: ColorMode) -> String {
    let ts = muted(&format_utc_rfc3339(ts_ms), mode);
    let kind_badge = match sig.change_kind {
        TodoChangeKind::Created | TodoChangeKind::Replaced | TodoChangeKind::Updated => {
            accent(sig.change_kind.as_str(), mode)
        }
        TodoChangeKind::Paused => warning_badge(sig.change_kind.as_str(), mode),
        TodoChangeKind::Completed => success_badge(sig.change_kind.as_str(), mode),
    };
    let blocked_part = if sig.has_blocked {
        format!(
            " {}",
            error_badge(&format!("{} blocked", sig.blocked_count), mode)
        )
    } else {
        String::new()
    };
    let focus = sig
        .current_item
        .as_deref()
        .or(sig.goal.as_deref())
        .map_or_else(String::new, |s| {
            format!(" · {}", truncate_single_line(s, 64))
        });
    format!(
        "{ts} {} {} r{} ({}/{}{blocked_part}) by {}{focus}",
        sig.bot_id,
        kind_badge,
        sig.revision,
        sig.finished_count,
        sig.total_count,
        muted(&sig.updated_by, mode),
    )
}

/// Renders a single live `todo.list.archived` signal line for `om todo watch`.
#[must_use]
pub fn render_watch_archived(sig: &TodoListArchivedSignal, ts_ms: i64, mode: ColorMode) -> String {
    let ts = muted(&format_utc_rfc3339(ts_ms), mode);
    let badge = success_badge(&format!("archived:{}", sig.reason), mode);
    let goal = sig.goal.as_deref().map_or_else(String::new, |g| {
        format!(" · {}", truncate_single_line(g, 64))
    });
    format!(
        "{ts} {} {} {} r{} ({}/{}) by {}{goal}",
        sig.bot_id,
        badge,
        accent(&sig.archive_id, mode),
        sig.revision,
        sig.finished_count,
        sig.total_count,
        muted(&sig.updated_by, mode),
    )
}

fn append_live_details(out: &mut String, list: &TodoList, mode: ColorMode, max_width: Option<u16>) {
    let mut meta = vec![
        ("State", format_list_state(list.state, mode)),
        ("Revision", format!("rev {}", list.revision)),
        ("Updated By", list.updated_by.clone()),
        ("Progress", format_progress_summary(list.progress())),
        ("Updated", format_utc_rfc3339(list.updated_at_ms)),
    ];
    if let Some(ref goal) = list.goal {
        meta.insert(0, ("Goal", goal.clone()));
    }
    out.push_str(&render_kv_table_for_width(&meta, mode, max_width));
    out.push('\n');
    for item in &list.items {
        append_item_display(out, item, mode);
    }
}

fn append_archive_details(
    out: &mut String,
    archive: &TodoArchiveRecord,
    mode: ColorMode,
    max_width: Option<u16>,
) {
    let mut meta = vec![
        ("Archive ID", archive.archive_id.clone()),
        ("Bot", archive.bot_id.as_str().to_owned()),
        ("Reason", archive.reason.to_string()),
        ("Revision", format!("rev {}", archive.revision)),
        ("Updated By", archive.updated_by.clone()),
        ("Progress", format_progress_summary(archive.progress())),
        ("Archived", format_utc_rfc3339(archive.archived_at_ms)),
    ];
    if let Some(ref goal) = archive.goal {
        meta.insert(0, ("Goal", goal.clone()));
    }
    out.push_str(&render_kv_table_for_width(&meta, mode, max_width));
    out.push('\n');
    for item in &archive.items {
        append_item_display(out, item, mode);
    }
}

fn format_progress_summary(progress: TodoProgress) -> String {
    format!(
        "{}/{} finished ({} done, {} skipped, {} in_progress, {} blocked, {} pending)",
        progress.finished(),
        progress.total,
        progress.done,
        progress.skipped,
        progress.in_progress,
        progress.blocked,
        progress.pending,
    )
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
