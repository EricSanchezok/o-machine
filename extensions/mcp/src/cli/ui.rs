// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure width-injectable terminal cards, tables, and JSON emitters for `om-mcp`.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, accent, muted, render_header, render_kv_table_for_width, render_table_for_width,
    success_badge, terminal_width, truncate_single_line, warning_badge,
};
use proto::capability::AgentExposure;
use serde_json::Value;

use crate::contract::{
    McpError, McpPinPolicy, McpPinStatus, McpServerDetail, McpServerState, McpServerSummary,
    McpSkillMountStatus, McpStatusReport, McpToolSummary, McpTransportSpec, Result,
};
use crate::env::detect_color_mode;

/// Prints `val` as pretty-printed JSON to `stdout`.
pub fn print_json<T: serde::Serialize>(val: &T) -> Result<()> {
    host::theme::print_json(val).map_err(|err| McpError::InvalidArgument(err.to_string()))
}

/// Formats an [`McpServerState`] as a concise lowercase status label.
#[must_use]
pub const fn format_mcp_state(state: McpServerState) -> &'static str {
    match state {
        McpServerState::Disabled => "disabled",
        McpServerState::Connecting => "connecting",
        McpServerState::Ready => "ready",
        McpServerState::NeedsAuth => "needs_auth",
        McpServerState::PinMismatch => "pin_mismatch",
        McpServerState::Degraded => "degraded",
        McpServerState::CircuitOpen => "circuit_open",
    }
}

/// Formats an [`McpServerState`] with a semantic status glyph (`●`, `◐`, `▲`, `✗`, `○`).
#[must_use]
pub fn format_mcp_state_badge(state: McpServerState, mode: ColorMode) -> String {
    let label = format_mcp_state(state);
    match mode {
        ColorMode::Plain => label.to_owned(),
        ColorMode::Enabled => {
            let glyph = match state {
                McpServerState::Ready => "●",
                McpServerState::Connecting => "◐",
                McpServerState::Degraded
                | McpServerState::NeedsAuth
                | McpServerState::PinMismatch => "▲",
                McpServerState::CircuitOpen => "✗",
                McpServerState::Disabled => "○",
            };
            format!("{glyph} {label}")
        }
    }
}

/// Formats an [`McpPinStatus`] as a concise label.
#[must_use]
pub const fn format_mcp_pin_status(status: McpPinStatus) -> &'static str {
    match status {
        McpPinStatus::Unpinned => "unpinned",
        McpPinStatus::Pinned => "pinned",
        McpPinStatus::DriftWarned => "drift_warned",
        McpPinStatus::DriftBlocked => "drift_blocked",
    }
}

/// Formats an [`McpPinPolicy`] as a concise label.
#[must_use]
pub const fn format_mcp_pin_policy(policy: McpPinPolicy) -> &'static str {
    match policy {
        McpPinPolicy::Warn => "warn",
        McpPinPolicy::Strict => "strict",
        McpPinPolicy::Off => "off",
    }
}

const fn format_exposure(exposure: AgentExposure) -> &'static str {
    match exposure {
        AgentExposure::Foreground => "foreground",
        AgentExposure::Bot => "bot",
        AgentExposure::Both => "both",
    }
}

/// Formats a concise mutation receipt for `om mcp {add,update,enable,disable,reconnect,auth,pin-accept}`.
///
/// When a Streamable HTTP server with OAuth configuration enters `Ready` without stored OAuth
/// tokens (deferred-401 servers that allow unauthenticated discovery), appends a next-step hint.
#[must_use]
pub fn render_server_mutation(
    verb: &str,
    server: &McpServerSummary,
    oauth_configured: bool,
    mode: ColorMode,
) -> String {
    let state = format_mcp_state(server.state);
    match server.state {
        McpServerState::Ready => {
            let mut out = success_badge(
                &format!(
                    "{verb} MCP server '{}' (state={state}, tools={}).",
                    server.name, server.tools_count
                ),
                mode,
            );
            if oauth_configured && server.transport_kind == "http" && !server.has_oauth_tokens {
                let _ = write!(
                    out,
                    "\n{}",
                    muted(
                        &format!(
                            "Run `om mcp auth {}` to authorize OAuth tools.",
                            server.name
                        ),
                        mode
                    )
                );
            }
            out
        }
        McpServerState::NeedsAuth => warning_badge(
            &format!(
                "{verb} MCP server '{}' (state=needs_auth). Run: om mcp auth {}",
                server.name, server.name
            ),
            mode,
        ),
        McpServerState::PinMismatch => warning_badge(
            &format!(
                "{verb} MCP server '{}' (state=pin_mismatch). Review tools and run: om mcp pin-accept {}",
                server.name, server.name
            ),
            mode,
        ),
        _ => {
            let err_suffix = server
                .last_error
                .as_deref()
                .map_or_else(String::new, |e| format!(" — {e}"));
            accent(
                &format!(
                    "{verb} MCP server '{}' (state={state}){err_suffix}.",
                    server.name
                ),
                mode,
            )
        }
    }
}

/// Pure renderer for `om mcp status` (fleet health card, runtime defaults, and attention alerts).
#[must_use]
pub fn render_mcp_status(
    report: &McpStatusReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let c = &report.counts;
    let d = &report.defaults;
    let mut out = String::new();
    let _ = writeln!(out, "{}", render_header("MCP Adapter Status", mode));

    let state_breakdown = format!(
        "{} ready · {} connecting · {} degraded · {} needs_auth · {} pin_mismatch · {} circuit_open · {} disabled",
        c.ready, c.connecting, c.degraded, c.needs_auth, c.pin_mismatch, c.circuit_open, c.disabled
    );
    let tools_summary = if report.total_filtered_tools > 0 {
        format!(
            "{} mounted ({} filtered)",
            report.total_tools, report.total_filtered_tools
        )
    } else {
        format!("{} mounted", report.total_tools)
    };
    let timeout_label = d
        .default_request_timeout_secs
        .map_or_else(|| "heartbeat only".to_owned(), |s| format!("{s}s"));
    let defaults_summary = format!(
        "pin={}, skills={}, timeout={}, handshake={}s, circuit={}, stderr={}",
        format_mcp_pin_policy(d.default_pin_policy),
        if d.default_mount_skills { "on" } else { "off" },
        timeout_label,
        d.handshake_timeout_secs,
        d.circuit_breaker_threshold,
        d.max_stderr_lines,
    );

    let rows = vec![
        (
            "Servers",
            format!(
                "{} total ({} enabled, {} disabled)",
                c.total, c.enabled, c.disabled
            ),
        ),
        ("States", state_breakdown),
        ("Tools", tools_summary),
        ("Skills", format!("{} mounted", report.total_skills)),
        ("Config Rev", report.config_revision.to_string()),
        ("Defaults", defaults_summary),
    ];
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));

    if !report.attention.is_empty() {
        let _ = writeln!(
            out,
            "\n{}",
            render_header(
                &format!("Needs Attention ({})", report.attention.len()),
                mode
            )
        );
        let alert_rows: Vec<Vec<String>> = report
            .attention
            .iter()
            .map(|item| {
                vec![
                    item.server.clone(),
                    format_mcp_state_badge(item.state, mode),
                    truncate_single_line(&item.reason, 56),
                    item.suggested_action.clone(),
                ]
            })
            .collect();
        out.push_str(&render_table_for_width(
            &["Server", "State", "Reason", "Next Step"],
            &alert_rows,
            &[0, 1],
            mode,
            max_width,
        ));
    } else if c.total == 0 {
        let _ = write!(
            out,
            "\n{}",
            muted(
                "No MCP servers configured yet. Add one with `om mcp add <name> --command ...` or `om mcp import <file>`.",
                mode
            )
        );
    }

    out
}

/// Prints the `om mcp status` card.
pub fn print_mcp_status(report: &McpStatusReport) {
    println!(
        "{}",
        render_mcp_status(report, detect_color_mode(), terminal_width())
    );
}

/// Pure renderer for `om mcp list`.
#[must_use]
pub fn render_mcp_servers_table(
    servers: &[McpServerSummary],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    if servers.is_empty() {
        return format!(
            "{}\n{}",
            render_header("MCP Servers (0)", mode),
            muted(
                "No MCP servers configured. Run `om mcp add <name> --command <bin>` or `om mcp add <name> --url <https://...>` to get started.",
                mode
            )
        );
    }

    let rows: Vec<Vec<String>> = servers
        .iter()
        .map(|s| {
            let tools_cell = if s.filtered_tools_count > 0 {
                format!("{} (+{} filtered)", s.tools_count, s.filtered_tools_count)
            } else {
                s.tools_count.to_string()
            };
            vec![
                s.name.clone(),
                s.transport_kind.clone(),
                format_mcp_state_badge(s.state, mode),
                format_exposure(s.exposure).to_owned(),
                tools_cell,
                s.skills_count.to_string(),
                format!(
                    "{} ({})",
                    format_mcp_pin_status(s.pin_status),
                    format_mcp_pin_policy(s.pin_policy)
                ),
                if s.has_oauth_tokens { "yes" } else { "-" }.to_owned(),
                truncate_single_line(&s.target, 42),
            ]
        })
        .collect();

    format!(
        "{}\n{}",
        render_header(&format!("MCP Servers ({})", servers.len()), mode),
        render_table_for_width(
            &[
                "Name", "Type", "State", "Tier", "Tools", "Skills", "Pin", "OAuth", "Target"
            ],
            &rows,
            &[0, 1, 2, 3, 4, 5, 7],
            mode,
            max_width,
        )
    )
}

/// Prints the `om mcp list` table.
pub fn print_mcp_servers_table(servers: &[McpServerSummary]) {
    println!(
        "{}",
        render_mcp_servers_table(servers, detect_color_mode(), terminal_width())
    );
}

/// Pure renderer for `om mcp inspect <name>` (detail card, tools with schema params + filtered
/// badges, SEP-2640 skills, recent `stderr`, and upstream `notifications/message` logs).
#[must_use]
pub fn render_mcp_server_detail(
    detail: &McpServerDetail,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let s = &detail.summary;
    let rows = build_mcp_detail_rows(detail, mode);

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        render_header(&format!("MCP Server · {}", s.name), mode)
    );
    out.push_str(&render_kv_table_for_width(&rows, mode, max_width));

    if !detail.tools.is_empty() {
        append_tools_section(&mut out, detail, mode, max_width);
    }
    if !detail.skills.is_empty() {
        append_skills_section(&mut out, detail, mode, max_width);
    }
    if !detail.recent_logs.is_empty() {
        let _ = writeln!(
            out,
            "\n{}",
            render_header(
                &format!("Recent Server Logs ({})", detail.recent_logs.len()),
                mode
            )
        );
        for entry in &detail.recent_logs {
            let logger_prefix = entry
                .logger
                .as_deref()
                .map_or_else(String::new, |l| format!("[{l}] "));
            let line = format!(
                "{} {}{}",
                entry.level.to_ascii_uppercase(),
                logger_prefix,
                entry.message
            );
            let _ = writeln!(out, "  {}", muted(&line, mode));
        }
    }
    if !detail.stderr_tail.is_empty() {
        let _ = writeln!(out, "\n{}", render_header("Recent stderr", mode));
        for line in &detail.stderr_tail {
            let _ = writeln!(out, "  {}", muted(line, mode));
        }
    }
    if matches!(
        s.state,
        McpServerState::NeedsAuth | McpServerState::PinMismatch | McpServerState::CircuitOpen
    ) {
        let hint = match s.state {
            McpServerState::NeedsAuth => format!("Run `om mcp auth {}` to authorize.", s.name),
            McpServerState::PinMismatch => {
                format!(
                    "Review tools above, then run `om mcp pin-accept {}`.",
                    s.name
                )
            }
            McpServerState::CircuitOpen => {
                format!(
                    "Fix the upstream issue, then run `om mcp reconnect {}`.",
                    s.name
                )
            }
            _ => String::new(),
        };
        if !hint.is_empty() {
            let _ = write!(out, "\n{}", warning_badge(&hint, mode));
        }
    }

    out.trim_end_matches('\n').to_owned()
}

/// Prints the `om mcp inspect <name>` detail card, tools, skills, logs, and `stderr` tail.
pub fn print_mcp_server_detail(detail: &McpServerDetail) {
    println!(
        "{}",
        render_mcp_server_detail(detail, detect_color_mode(), terminal_width())
    );
}

fn append_tools_section(
    out: &mut String,
    detail: &McpServerDetail,
    mode: ColorMode,
    max_width: Option<u16>,
) {
    let s = &detail.summary;
    let tool_rows: Vec<Vec<String>> = detail
        .tools
        .iter()
        .map(|t| {
            let status_cell = if t.mounted {
                if t.encoded_name.is_empty() {
                    "mounted".to_owned()
                } else {
                    t.encoded_name.clone()
                }
            } else {
                t.filter_reason
                    .as_deref()
                    .map_or_else(|| "[filtered]".to_owned(), |r| format!("[filtered: {r}]"))
            };
            vec![
                t.raw_name.clone(),
                status_cell,
                t.effect.kind_name().to_owned(),
                summarize_tool_params(t),
                truncate_single_line(&t.description, 52),
            ]
        })
        .collect();
    let tools_heading = match s.state {
        McpServerState::PinMismatch => "Discovered Tools (Blocked by Pin)",
        McpServerState::Degraded => "Retained Tools (Reconnecting)",
        _ => "Tools",
    };
    let count_label = if s.filtered_tools_count > 0 {
        format!(
            "{} mounted, {} filtered",
            s.tools_count, s.filtered_tools_count
        )
    } else {
        detail.tools.len().to_string()
    };
    let _ = writeln!(
        out,
        "\n{}",
        render_header(&format!("{tools_heading} ({count_label})"), mode)
    );
    out.push_str(&render_table_for_width(
        &[
            "Raw MCP Tool",
            "Capability / Filter",
            "Effect",
            "Params",
            "Description",
        ],
        &tool_rows,
        &[0, 1, 2, 3],
        mode,
        max_width,
    ));
}

fn append_skills_section(
    out: &mut String,
    detail: &McpServerDetail,
    mode: ColorMode,
    max_width: Option<u16>,
) {
    let s = &detail.summary;
    let skill_rows: Vec<Vec<String>> = detail
        .skills
        .iter()
        .map(|sk| {
            let status_label = match sk.status {
                McpSkillMountStatus::Mounted => "mounted".to_owned(),
                McpSkillMountStatus::BlockedByPin => "blocked_by_pin".to_owned(),
                McpSkillMountStatus::Skipped => sk.skip_reason.as_deref().map_or_else(
                    || "skipped".to_owned(),
                    |reason| format!("skipped: {}", truncate_single_line(reason, 40)),
                ),
            };
            vec![
                sk.mounted_name.clone(),
                sk.file_count.to_string(),
                status_label,
                truncate_single_line(&sk.description, 52),
            ]
        })
        .collect();
    let skills_heading = match s.state {
        McpServerState::PinMismatch => "Discovered Skills (Blocked by Pin)",
        McpServerState::Degraded => "Retained Skills (Reconnecting)",
        _ => "MCP Skills",
    };
    let _ = writeln!(
        out,
        "\n{}",
        render_header(&format!("{skills_heading} ({})", detail.skills.len()), mode)
    );
    out.push_str(&render_table_for_width(
        &["Skill", "Files", "Status", "Description"],
        &skill_rows,
        &[0, 1, 2],
        mode,
        max_width,
    ));
}

fn summarize_tool_params(tool: &McpToolSummary) -> String {
    let Some(schema) = tool.input_schema.as_ref() else {
        return "-".to_owned();
    };
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return "-".to_owned();
    };
    if props.is_empty() {
        return "-".to_owned();
    }
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map_or_default(|arr| arr.iter().filter_map(Value::as_str).collect());
    let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let preview: Vec<String> = keys
        .iter()
        .take(4)
        .map(|k| {
            if required.contains(k) {
                format!("{k}*")
            } else {
                (*k).to_owned()
            }
        })
        .collect();
    if keys.len() > 4 {
        format!("{}, +{}", preview.join(", "), keys.len() - 4)
    } else {
        preview.join(", ")
    }
}

fn build_mcp_detail_rows(detail: &McpServerDetail, mode: ColorMode) -> Vec<(&'static str, String)> {
    let s = &detail.summary;
    let mut rows = vec![
        ("Name", s.name.clone()),
        ("State", format_mcp_state_badge(s.state, mode)),
        ("Enabled", s.enabled.to_string()),
        ("Mount Skills", detail.spec.mount_skills.to_string()),
        ("Transport", format!("{} ({})", s.transport_kind, s.target)),
        ("Exposure", format_exposure(s.exposure).to_owned()),
        (
            "Pin",
            format!(
                "{} (policy: {})",
                format_mcp_pin_status(s.pin_status),
                format_mcp_pin_policy(s.pin_policy)
            ),
        ),
        (
            "OAuth Tokens",
            if s.has_oauth_tokens {
                "stored (0600)".to_owned()
            } else {
                "none".to_owned()
            },
        ),
    ];
    if let Some(secs) = detail.spec.request_timeout_secs {
        rows.push(("Request Timeout", format!("{secs}s")));
    }
    if !detail.spec.tool_effects.is_empty() {
        let preview: Vec<String> = detail
            .spec
            .tool_effects
            .iter()
            .map(|(k, v)| format!("{k}={}", v.kind_name()))
            .collect();
        rows.push(("Tool Effects", preview.join(", ")));
    }
    if let Some(since) = s.connected_since_ms {
        rows.push(("Connected Since", format!("{since} ms")));
    }
    if s.consecutive_failures > 0 {
        rows.push(("Failures", s.consecutive_failures.to_string()));
    }
    if let Some(next_retry) = s.next_retry_at_ms {
        rows.push(("Next Retry", format!("{next_retry} ms")));
    }
    if let Some(info) = &detail.server_info {
        rows.push(("Server Info", info.clone()));
    }
    if let Some(pinned) = &detail.pinned_manifest_sha256 {
        rows.push(("Pinned SHA-256", pinned.clone()));
    }
    if let Some(cur) = &detail.current_manifest_sha256 {
        rows.push(("Current SHA-256", cur.clone()));
    }
    append_transport_detail_rows(&mut rows, detail);
    if !detail.secret_env_keys.is_empty() {
        rows.push(("Secret Env Keys", detail.secret_env_keys.join(", ")));
    }
    if !detail.secret_header_keys.is_empty() {
        rows.push(("Secret Header Keys", detail.secret_header_keys.join(", ")));
    }
    if detail.has_oauth_client_secret {
        rows.push(("OAuth Client Secret", "[REDACTED 0600]".to_owned()));
    }
    if let Some(err) = &s.last_error {
        rows.push(("Last Error", err.clone()));
    }
    rows
}

fn append_transport_detail_rows(rows: &mut Vec<(&'static str, String)>, detail: &McpServerDetail) {
    match &detail.spec.transport {
        McpTransportSpec::Stdio { args, cwd, env, .. } => {
            if !args.is_empty() {
                rows.push(("Args", args.join(" ")));
            }
            if let Some(dir) = cwd {
                rows.push(("Working Dir", dir.clone()));
            }
            if !env.is_empty() {
                let keys: Vec<&str> = env.keys().map(String::as_str).collect();
                rows.push(("Env Keys", keys.join(", ")));
            }
        }
        McpTransportSpec::Http { headers, oauth, .. } => {
            if !headers.is_empty() {
                let keys: Vec<&str> = headers.keys().map(String::as_str).collect();
                rows.push(("Header Keys", keys.join(", ")));
            }
            if let Some(o) = oauth
                && let Some(cid) = &o.client_id
            {
                rows.push(("OAuth Client ID", cid.clone()));
            }
        }
    }
}
