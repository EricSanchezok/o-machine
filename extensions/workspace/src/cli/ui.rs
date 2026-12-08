// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure terminal cards, responsive tables, and status formatters for `om-workspace`, aligned 1:1
//! with core `om` and `om-mcp` via [`host::theme`].

use std::fmt::Write as _;

use host::theme::{
    ColorMode, muted, render_header, render_kv_table_for_width, render_table_for_width,
    success_badge, truncate_single_line, warning_badge,
};
use proto::Actor;

use crate::contract::{ProcessState, ProcessSummary, WorkspaceKillReport, WorkspaceStatusReport};

const MAX_COMMAND_PREVIEW_CHARS: usize = 60;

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

/// Renders the `om workspace status` summary card and mounted workspaces table.
#[must_use]
pub fn render_workspace_status(
    report: &WorkspaceStatusReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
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
    let sandbox_summary = format!(
        "{} (landlock: {landlock_flag} · oom_score_adj: {oom_flag})",
        report.sandbox.effective_level
    );

    let mut rows = vec![
        (
            "Host",
            format!("{}/{}", report.sandbox.os, report.sandbox.arch),
        ),
        ("Sandbox", sandbox_summary),
        ("Sandbox Note", report.sandbox.note.clone()),
        ("Mirror Profile", report.mirror_profile.to_string()),
        ("Spool Dir", report.spool_dir.clone()),
    ];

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

    if !report.mounts.is_empty() {
        let mount_rows: Vec<Vec<String>> = report
            .mounts
            .iter()
            .map(|m| {
                vec![
                    m.group.clone(),
                    m.root.clone(),
                    m.running_procs.to_string(),
                    m.exited_procs.to_string(),
                ]
            })
            .collect();
        let _ = write!(
            out,
            "\n\n{}\n{}",
            render_header(
                &format!("Mounted Workspaces ({})", report.mounts.len()),
                mode
            ),
            render_table_for_width(
                &["Group", "Root", "Running", "Exited"],
                &mount_rows,
                &[0, 2, 3],
                mode,
                max_width,
            )
        );
    }

    out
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
                p.group.clone(),
                p.proc_id.clone(),
                format_actor_owner(&p.owner),
                format_process_state(p.state, p.oom_killed).to_owned(),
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
                "Group", "Proc", "Owner", "State", "Exit", "Elapsed", "Command"
            ],
            &rows,
            &[1, 3, 4, 5, 0],
            mode,
            max_width,
        )
    )
}

/// Renders the `om workspace kill` outcome line using canonical `host::theme` status badges.
#[must_use]
pub fn render_workspace_kill(report: &WorkspaceKillReport, mode: ColorMode) -> String {
    if report.killed.is_empty() {
        warning_badge("No matching running processes found.", mode)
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
