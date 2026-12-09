// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure terminal cards, responsive tables, and status formatters for `om-workspace`, aligned 1:1
//! with core `om` and first-party companion CLIs via [`host::theme`].

use std::fmt::Write as _;

use host::theme::{
    ColorMode, muted, render_header, render_kv_table_for_width, render_table_for_width,
    success_badge, truncate_single_line, warning_badge,
};
use proto::Actor;

use crate::contract::{
    DEFAULT_WORKSPACE_ID, ProcessState, ProcessSummary, WorkspaceFsEntryKind,
    WorkspaceFsExportBlobResponse, WorkspaceFsListResponse, WorkspaceFsReadResponse,
    WorkspaceHealth, WorkspaceKillReport, WorkspaceProbeSummary, WorkspaceProcDetail,
    WorkspaceProcInputResponse, WorkspaceRemoveResponse, WorkspaceStatus, WorkspaceStatusReport,
    WorkspaceUpsertResponse,
};

const MAX_COMMAND_PREVIEW_CHARS: usize = 60;
const MAX_TOOLS_PREVIEW_COUNT: usize = 10;

/// Formats a byte count into concise IEC units (`0 B`, `512 B`, `14.2 KiB`, `1.25 MiB`).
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

/// Formats an elapsed duration in milliseconds into a compact human-readable label
/// (`45ms`, `2.0s`, `41.1s`, `2m 5s`, `1h 12m`).
#[must_use]
pub fn format_duration_ms(ms: u64) -> String {
    const MS_PER_SEC: u64 = 1_000;
    const MS_PER_MIN: u64 = 60 * MS_PER_SEC;
    const MS_PER_HOUR: u64 = 60 * MS_PER_MIN;

    if ms < MS_PER_SEC {
        format!("{ms}ms")
    } else if ms < MS_PER_MIN {
        let secs = ms / MS_PER_SEC;
        let tenths = (ms % MS_PER_SEC) / 100;
        format!("{secs}.{tenths}s")
    } else if ms < MS_PER_HOUR {
        let total_secs = ms / MS_PER_SEC;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        }
    } else {
        let total_mins = ms / MS_PER_MIN;
        let hours = total_mins / 60;
        let mins = total_mins % 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

/// Formats a tracked process lifecycle state with explicit OOM attribution when detected.
#[must_use]
pub const fn format_process_state(state: ProcessState, oom_killed: bool) -> &'static str {
    match (state, oom_killed) {
        (ProcessState::Running, _) => "running",
        (ProcessState::Exited, true) => "exited (oom)",
        (ProcessState::Exited, false) => "exited",
        (ProcessState::Killed, true) => "killed (oom)",
        (ProcessState::Killed, false) => "killed",
    }
}

/// Formats a tracked process state with clean Unicode glyphs when color output is enabled.
#[must_use]
pub const fn format_process_state_badge(
    state: ProcessState,
    oom_killed: bool,
    mode: ColorMode,
) -> &'static str {
    match (state, oom_killed, mode) {
        (ProcessState::Running, _, ColorMode::Enabled) => "● running",
        (ProcessState::Exited, true, ColorMode::Enabled) => "▲ exited (oom)",
        (ProcessState::Exited, false, ColorMode::Enabled) => "○ exited",
        (ProcessState::Killed, true, ColorMode::Enabled) => "▲ killed (oom)",
        (ProcessState::Killed, false, ColorMode::Enabled) => "✗ killed",
        _ => format_process_state(state, oom_killed),
    }
}

/// Formats a logical workspace health state with clean glyphs when color output is enabled.
#[must_use]
pub fn format_workspace_health(health: &WorkspaceHealth, mode: ColorMode) -> String {
    match (health, mode) {
        (WorkspaceHealth::Ready, ColorMode::Enabled) => "● ready".to_owned(),
        (WorkspaceHealth::Ready, _) => "ready".to_owned(),
        (WorkspaceHealth::Unavailable { .. }, ColorMode::Enabled) => "▲ unavailable".to_owned(),
        (WorkspaceHealth::Unavailable { .. }, _) => "unavailable".to_owned(),
    }
}

/// Formats normalized process termination metadata (`0`, `1`, `OOM`, `sig 15`, or `-`).
#[must_use]
pub fn format_process_exit(
    exit_code: Option<i32>,
    signal: Option<i32>,
    oom_killed: bool,
) -> String {
    if oom_killed {
        "OOM".to_owned()
    } else if let Some(code) = exit_code {
        code.to_string()
    } else if let Some(sig) = signal {
        format!("sig {sig}")
    } else {
        "-".to_owned()
    }
}

/// Formats an owning [`Actor`] for human readability while retaining the copy-pasteable `BotId`
/// needed for `om workspace kill --bot <id>`.
#[must_use]
pub fn format_actor_owner(owner: &Actor) -> String {
    match owner {
        Actor::Bot { id, name, .. } if !name.trim().is_empty() => {
            format!("{} ({id})", name.trim())
        }
        _ => owner.label(),
    }
}

fn format_probe_summary(probe: Option<&WorkspaceProbeSummary>) -> String {
    let Some(p) = probe else {
        return "-".to_owned();
    };
    let mut parts = Vec::new();
    if !p.shell.is_empty() {
        parts.push(p.shell.clone());
    }
    if !p.project_tags.is_empty() {
        parts.push(format!("[{}]", p.project_tags.join(",")));
    }
    if !p.available_tools.is_empty() {
        let shown: Vec<&str> = p
            .available_tools
            .iter()
            .take(MAX_TOOLS_PREVIEW_COUNT)
            .map(String::as_str)
            .collect();
        let extra = p.available_tools.len().saturating_sub(shown.len());
        if extra > 0 {
            parts.push(format!("{} (+{extra})", shown.join(" ")));
        } else {
            parts.push(shown.join(" "));
        }
    }
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn format_workspace_root_cell(ws: &WorkspaceStatus) -> String {
    if ws.extra_dirs.is_empty() {
        ws.root.clone()
    } else {
        format!("{} (+{} extra)", ws.root, ws.extra_dirs.len())
    }
}

fn render_workspaces_table(
    workspaces: &[WorkspaceStatus],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows: Vec<Vec<String>> = workspaces
        .iter()
        .map(|w| {
            let id_label = if w.is_default {
                format!("{}*", w.workspace_id)
            } else {
                w.workspace_id.clone()
            };
            let env_cell = match &w.health {
                WorkspaceHealth::Ready => format_probe_summary(w.probe.as_ref()),
                WorkspaceHealth::Unavailable { reason } => {
                    truncate_single_line(reason, MAX_COMMAND_PREVIEW_CHARS)
                }
            };
            vec![
                id_label,
                w.name.as_deref().unwrap_or("-").to_owned(),
                format_workspace_health(&w.health, mode),
                format_workspace_root_cell(w),
                format!("{} / {}", w.running_procs, w.exited_procs),
                env_cell,
            ]
        })
        .collect();
    render_table_for_width(
        &[
            "Workspace",
            "Name",
            "Health",
            "Root",
            "Run/Exit",
            "Environment",
        ],
        &rows,
        &[0, 2, 4],
        mode,
        max_width,
    )
}

fn format_sandbox_status(report: &WorkspaceStatusReport) -> String {
    match report.sandbox.os.as_str() {
        "linux" => {
            let landlock_flag = if report.sandbox.landlock_active {
                "on"
            } else {
                "off"
            };
            let oom_flag = if report.sandbox.oom_score_adj_active {
                "+1000"
            } else {
                "off"
            };
            format!(
                "{} (landlock: {landlock_flag} · oom_score_adj: {oom_flag})",
                report.sandbox.effective_level
            )
        }
        "macos" => {
            let seatbelt_flag = if report.sandbox.seatbelt_active {
                "on"
            } else {
                "off"
            };
            format!(
                "{} (seatbelt: {seatbelt_flag})",
                report.sandbox.effective_level
            )
        }
        _ => report.sandbox.effective_level.to_string(),
    }
}

fn build_workspace_status_rows(report: &WorkspaceStatusReport) -> Vec<(&'static str, String)> {
    let sandbox_summary = format_sandbox_status(report);

    let max_procs_label = if report.limits.max_concurrent_procs == 0 {
        "unlimited".to_owned()
    } else {
        report.limits.max_concurrent_procs.to_string()
    };
    let lifetime_label = report
        .limits
        .max_proc_lifetime_secs
        .map_or_else(|| "unlimited".to_owned(), |s| format!("{s}s"));
    let limits_summary = format!(
        "yield {} · concurrency {max_procs_label} · lifetime {lifetime_label} · reap_on_close {}",
        format_duration_ms(report.limits.default_yield_ms),
        if report.reap_on_bot_close {
            "on"
        } else {
            "off"
        }
    );

    let mut rows = Vec::new();
    if !report.node_id.is_empty() {
        rows.push(("Node", report.node_id.clone()));
    }
    rows.extend([
        (
            "Host",
            format!("{}/{}", report.sandbox.os, report.sandbox.arch),
        ),
        ("Sandbox", sandbox_summary),
        ("Sandbox Note", report.sandbox.note.clone()),
        ("Mirror Profile", report.mirror_profile.to_string()),
        ("Limits", limits_summary),
        ("Config Rev", report.config_revision.to_string()),
        ("Spool Dir", report.spool_dir.clone()),
    ]);

    let write_flag = if report.allow_skill_write {
        "on"
    } else {
        "off"
    };
    if let Some(skills_dir) = &report.skills_dir {
        rows.push(("Skills Dir", skills_dir.clone()));
        let root_short = report
            .synced_root_sha256
            .as_deref()
            .map_or("unsynced", |d| d.get(..19).unwrap_or(d));
        rows.push((
            "Skills",
            format!(
                "{} synced ({root_short}) · write: {write_flag}",
                report.synced_skills
            ),
        ));
    } else {
        rows.push(("Skill Write", write_flag.to_owned()));
    }

    rows.push((
        "Processes",
        format!(
            "{} running · {} exited retained",
            report.running_procs, report.exited_procs
        ),
    ));
    rows
}

/// Renders the `om workspace status` summary card and logical workspaces table.
#[must_use]
pub fn render_workspace_status(
    report: &WorkspaceStatusReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows = build_workspace_status_rows(report);
    let mut out = format!(
        "{}\n{}",
        render_header("Workspace Status", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    );

    if let Some(err) = &report.last_skill_sync_error {
        let _ = write!(
            out,
            "\n{}",
            warning_badge(&format!("Skill sync error: {err}"), mode)
        );
    }

    if !report.workspaces.is_empty() {
        let _ = write!(
            out,
            "\n\n{}\n{}",
            render_header(&format!("Workspaces ({})", report.workspaces.len()), mode),
            render_workspaces_table(&report.workspaces, mode, max_width)
        );
    }

    out
}

/// Renders the `om workspace list` table (or muted empty state).
#[must_use]
pub fn render_workspace_list(
    workspaces: &[WorkspaceStatus],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    if workspaces.is_empty() {
        return format!(
            "{}\n{}",
            render_header("Workspaces", mode),
            muted("No logical workspaces registered.", mode)
        );
    }
    format!(
        "{}\n{}",
        render_header(&format!("Workspaces ({})", workspaces.len()), mode),
        render_workspaces_table(workspaces, mode, max_width)
    )
}

/// Renders the `om workspace add` result card.
#[must_use]
pub fn render_workspace_upsert(
    res: &WorkspaceUpsertResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let ws = &res.workspace;
    let verb = if res.created { "Registered" } else { "Updated" };
    let badge = success_badge(&format!("{verb} workspace '{}'", ws.workspace_id), mode);
    let mut rows = vec![
        ("Workspace", ws.workspace_id.clone()),
        ("Health", format_workspace_health(&ws.health, mode)),
        ("Root", ws.root.clone()),
    ];
    if let Some(ref name) = ws.name {
        rows.insert(1, ("Name", name.clone()));
    }
    if !ws.extra_dirs.is_empty() {
        rows.push(("Extra Dirs", ws.extra_dirs.join(", ")));
    }
    if let Some(ref probe) = ws.probe {
        rows.push(("Environment", format_probe_summary(Some(probe))));
    }
    format!(
        "{badge}\n{}",
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders the `om workspace remove` status badge.
#[must_use]
pub fn render_workspace_remove(res: &WorkspaceRemoveResponse, mode: ColorMode) -> String {
    if !res.removed {
        return warning_badge(
            &format!("Workspace '{}' was not found.", res.workspace_id),
            mode,
        );
    }
    if res.killed_procs.is_empty() {
        success_badge(&format!("Removed workspace '{}'", res.workspace_id), mode)
    } else {
        success_badge(
            &format!(
                "Removed workspace '{}' (terminated {} process(es): {})",
                res.workspace_id,
                res.killed_procs.len(),
                res.killed_procs.join(", ")
            ),
            mode,
        )
    }
}

/// Renders the `om workspace procs` header and responsive process table (or muted empty state).
#[must_use]
pub fn render_workspace_procs(
    procs: &[ProcessSummary],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    if procs.is_empty() {
        return format!(
            "{}\n{}",
            render_header("Workspace Processes", mode),
            muted("No active or retained workspace processes.", mode)
        );
    }

    let rows: Vec<Vec<String>> = procs
        .iter()
        .map(|p| {
            vec![
                p.workspace_id.clone(),
                p.proc_id.clone(),
                format_actor_owner(&p.owner),
                format_process_state_badge(p.state, p.oom_killed, mode).to_owned(),
                format_process_exit(p.exit_code, p.signal, p.oom_killed),
                format_duration_ms(p.elapsed_ms),
                truncate_single_line(&p.command, MAX_COMMAND_PREVIEW_CHARS),
            ]
        })
        .collect();

    format!(
        "{}\n{}",
        render_header(&format!("Workspace Processes ({})", procs.len()), mode),
        render_table_for_width(
            &[
                "Workspace",
                "Proc",
                "Owner",
                "State",
                "Exit",
                "Elapsed",
                "Command",
            ],
            &rows,
            &[1, 3, 4, 5, 0],
            mode,
            max_width,
        )
    )
}

/// Renders the `om workspace proc <proc_id>` detail card and inline tail preview.
#[must_use]
pub fn render_workspace_proc_detail(
    detail: &WorkspaceProcDetail,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let p = &detail.summary;
    let mut rows = vec![
        (
            "Process",
            format!("{} (workspace: {})", p.proc_id, p.workspace_id),
        ),
        (
            "State",
            format_process_state_badge(p.state, p.oom_killed, mode).to_owned(),
        ),
        ("Owner", format_actor_owner(&p.owner)),
        ("Cwd", p.cwd.clone()),
        (
            "Exit",
            format_process_exit(p.exit_code, p.signal, p.oom_killed),
        ),
        (
            "Elapsed",
            format!(
                "{} · silent {}",
                format_duration_ms(p.elapsed_ms),
                format_duration_ms(p.silent_for_ms)
            ),
        ),
        (
            "Output",
            if p.dropped_bytes > 0 {
                format!(
                    "{} captured ({} dropped from spool)",
                    format_bytes(p.total_output_bytes),
                    format_bytes(p.dropped_bytes)
                )
            } else {
                format!("{} captured", format_bytes(p.total_output_bytes))
            },
        ),
        (
            "Stdin",
            if p.stdin_open {
                "open".to_owned()
            } else {
                "closed".to_owned()
            },
        ),
        ("Command", detail.full_command.clone()),
    ];
    if let Some(pid) = p.pid {
        rows.insert(3, ("PID", pid.to_string()));
    }
    if let Some(spool) = &p.spool_path {
        rows.push(("Spool Path", spool.clone()));
    }

    let mut out = format!(
        "{}\n{}",
        render_header(&format!("Workspace Process · {}", p.proc_id), mode),
        render_kv_table_for_width(&rows, mode, max_width)
    );

    if !detail.tail_preview.is_empty() {
        let heading = if detail.tail_truncated_before > 0 {
            format!(
                "Recent Output (offset {} · {} earlier)",
                detail.tail_start_offset,
                format_bytes(detail.tail_truncated_before)
            )
        } else {
            "Recent Output".to_owned()
        };
        let _ = write!(
            out,
            "\n\n{}\n{}",
            render_header(&heading, mode),
            detail.tail_preview.trim_end_matches('\n')
        );
    } else if p.total_output_bytes == 0 {
        let _ = write!(out, "\n\n{}", muted("No output captured yet.", mode));
    }

    out
}

/// Renders the `om workspace input` receipt badge.
#[must_use]
pub fn render_workspace_proc_input(
    receipt: &WorkspaceProcInputResponse,
    mode: ColorMode,
) -> String {
    let eof_note = if receipt.stdin_closed {
        " · stdin closed"
    } else {
        ""
    };
    success_badge(
        &format!(
            "Wrote {} to '{}' ({}){eof_note}",
            format_bytes(u64::try_from(receipt.bytes_written).unwrap_or(u64::MAX)),
            receipt.proc.proc_id,
            receipt.proc.workspace_id
        ),
        mode,
    )
}

/// Renders the `om workspace ls` directory table.
#[must_use]
pub fn render_workspace_fs_list(
    report: &WorkspaceFsListResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let title = format!("Workspace Files · {}:{}", report.workspace_id, report.path);
    if report.entries.is_empty() {
        return format!(
            "{}\n{}",
            render_header(&title, mode),
            muted("Directory is empty.", mode)
        );
    }

    let rows: Vec<Vec<String>> = report
        .entries
        .iter()
        .map(|entry| {
            let kind_label = match entry.kind {
                WorkspaceFsEntryKind::Dir => "dir",
                WorkspaceFsEntryKind::File if entry.executable => "file*",
                WorkspaceFsEntryKind::File => "file",
                WorkspaceFsEntryKind::Symlink => "symlink",
                WorkspaceFsEntryKind::Other => "other",
            };
            let size_label = match entry.kind {
                WorkspaceFsEntryKind::File => format_bytes(entry.size_bytes),
                _ => "-".to_owned(),
            };
            let path_label = match entry.kind {
                WorkspaceFsEntryKind::Dir => format!("{}/", entry.path),
                _ => entry.path.clone(),
            };
            vec![kind_label.to_owned(), size_label, path_label]
        })
        .collect();

    let mut out = format!(
        "{}\n{}",
        render_header(&format!("{title} ({})", report.entries.len()), mode),
        render_table_for_width(&["Kind", "Size", "Path"], &rows, &[0, 1], mode, max_width)
    );
    if report.truncated {
        let _ = write!(
            out,
            "\n{}",
            warning_badge(
                "Listing truncated at limit; pass --limit or narrow the path.",
                mode
            )
        );
    }
    out
}

/// Renders the `om workspace read` bounded preview view.
#[must_use]
pub fn render_workspace_fs_read(report: &WorkspaceFsReadResponse, mode: ColorMode) -> String {
    let title = format!("Workspace File · {}:{}", report.workspace_id, report.path);
    let ws_flag = if report.workspace_id == DEFAULT_WORKSPACE_ID {
        String::new()
    } else {
        format!(" --workspace {}", report.workspace_id)
    };
    let meta_line = format!(
        "{} · {} total · offset {} · read {}",
        report.mime,
        format_bytes(report.size_bytes),
        report.offset_bytes,
        format_bytes(u64::try_from(report.bytes_read).unwrap_or(u64::MAX)),
    );
    let mut out = format!(
        "{}\n{}",
        render_header(&title, mode),
        muted(&meta_line, mode)
    );

    if report.is_binary {
        let _ = write!(
            out,
            "\n{}",
            warning_badge(
                &format!(
                    "Binary file detected ({}). Export via: om workspace export {}{ws_flag}",
                    report.mime, report.path
                ),
                mode
            )
        );
        return out;
    }

    if let Some(content) = &report.content {
        if content.is_empty() {
            let _ = write!(out, "\n{}", muted("(empty)", mode));
        } else {
            let _ = write!(out, "\n\n{}", content.trim_end_matches('\n'));
        }
    }

    if report.truncated {
        let next_offset = report
            .offset_bytes
            .saturating_add(u64::try_from(report.bytes_read).unwrap_or(0));
        let _ = write!(
            out,
            "\n\n{}",
            muted(
                &format!(
                    "Truncated at {} bytes — continue with: om workspace read {}{ws_flag} --offset {next_offset}",
                    report.bytes_read, report.path
                ),
                mode
            )
        );
    }
    out
}

/// Renders the `om workspace export` receipt badge.
#[must_use]
pub fn render_workspace_fs_export(
    receipt: &WorkspaceFsExportBlobResponse,
    saved_to: Option<&str>,
    mode: ColorMode,
) -> String {
    let base = format!(
        "Exported {}:{} -> {} ({}, {})",
        receipt.workspace_id,
        receipt.path,
        receipt.blob_id,
        receipt.mime,
        format_bytes(receipt.size_bytes)
    );
    match saved_to {
        Some(dest) => success_badge(&format!("{base} · saved to {dest}"), mode),
        None => success_badge(&base, mode),
    }
}

/// Renders the `om workspace kill` status badge.
#[must_use]
pub fn render_workspace_kill(report: &WorkspaceKillReport, mode: ColorMode) -> String {
    if report.killed.is_empty() {
        warning_badge("No matching running processes to terminate.", mode)
    } else {
        success_badge(
            &format!(
                "Terminated {} process(es): {}",
                report.killed.len(),
                report.killed.join(", ")
            ),
            mode,
        )
    }
}
