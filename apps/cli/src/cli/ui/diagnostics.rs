// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal cards and tables for operator diagnostics and runtime state inspection:
//! `host.doctor`, `state.scan`, `trace.list`, and `hook.list`.

use host::theme::{
    error_badge, muted, render_header, render_table, success_badge, truncate_single_line,
    warning_badge,
};
use proto::hook::HookSummary;
use proto::telemetry::TraceRecord;
use proto::time::format_utc_rfc3339;
use sdk::{DoctorReport, DoctorStatus, StateScanPage};

use crate::env::detect_color_mode;

/// Prints a remote host diagnostic report (`om host doctor`).
pub fn print_doctor_report_card(report: &DoctorReport) {
    let mode = detect_color_mode();
    println!("{}", render_header("Host Diagnostics (host.doctor)", mode));
    let rows: Vec<Vec<String>> = report
        .checks
        .iter()
        .map(|check| {
            let badge = match check.status {
                DoctorStatus::Pass => success_badge("PASS", mode),
                DoctorStatus::Warn => warning_badge("WARN", mode),
                DoctorStatus::Fail => error_badge("FAIL", mode),
            };
            let summary = match &check.details {
                Some(details) if !details.trim().is_empty() => {
                    format!("{} ({})", check.summary, truncate_single_line(details, 64))
                }
                _ => check.summary.clone(),
            };
            vec![badge, check.name.clone(), summary]
        })
        .collect();
    println!(
        "{}",
        render_table(&["Status", "Check", "Summary"], &rows, &[2], mode)
    );
    println!(
        "{}",
        muted(
            &format!(
                "Summary: {} passed · {} warnings · {} failed (data_dir={})",
                report.passed, report.warned, report.failed, report.data_dir
            ),
            mode,
        )
    );
}

/// Prints a `StateStore` scan page table (`om state scan`).
pub fn print_state_scan_table(page: &StateScanPage) {
    let mode = detect_color_mode();
    println!("{}", render_header("State Store Entries", mode));
    if page.entries.is_empty() {
        println!("{}", muted("No matching state keys found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = page
        .entries
        .iter()
        .map(|e| {
            vec![
                e.key.clone(),
                truncate_single_line(&e.value.to_string(), 72),
            ]
        })
        .collect();
    println!("{}", render_table(&["Key", "Value"], &rows, &[0, 0], mode));
    if page.has_more
        && let Some(cursor) = &page.next_cursor
    {
        println!(
            "{}",
            muted(
                &format!("More entries available: pass --after {cursor}"),
                mode
            )
        );
    }
}

/// Prints diagnostic trace records (`om trace list`).
pub fn print_traces_table(traces: &[TraceRecord]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Diagnostic Traces", mode));
    if traces.is_empty() {
        println!("{}", muted("No trace records found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = traces
        .iter()
        .map(|tr| {
            vec![
                format_utc_rfc3339(tr.created_at),
                tr.kind.clone(),
                truncate_single_line(&tr.payload.to_string(), 64),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(&["Time (UTC)", "Kind", "Payload"], &rows, &[0, 0, 0], mode)
    );
}

/// Prints mounted boundary hooks (`om hook list`).
pub fn print_hooks_table(hooks: &[HookSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Boundary Hooks", mode));
    if hooks.is_empty() {
        println!("{}", muted("No boundary hooks registered.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = hooks
        .iter()
        .map(|h| {
            vec![
                h.meta.point.as_str().to_owned(),
                h.meta.priority.to_string(),
                h.owner.clone(),
                h.meta.hook_id.clone(),
                format!("{:?}", h.meta.on_error).to_ascii_lowercase(),
                format!("{}ms", h.meta.timeout_ms),
                if h.meta.allow_heartbeat { "yes" } else { "no" }.to_owned(),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &[
                "Point",
                "Priority",
                "Owner",
                "Hook ID",
                "Policy",
                "Timeout",
                "Heartbeat"
            ],
            &rows,
            &[0, 0, 0, 0, 0, 0, 0],
            mode,
        )
    );
}
