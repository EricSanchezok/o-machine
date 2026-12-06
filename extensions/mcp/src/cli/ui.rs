// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal cards, tables, and JSON emitters for `om-mcp`.

use host::theme::{muted, render_header, render_kv_table, render_table, truncate_single_line};
use proto::capability::CapabilityExposure;

use crate::contract::{
    McpError, McpPinPolicy, McpPinStatus, McpServerDetail, McpServerState, McpServerSummary,
    McpSkillMountStatus, McpTransportSpec, Result,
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

const fn format_exposure(exposure: CapabilityExposure) -> &'static str {
    match exposure {
        CapabilityExposure::Foreground => "foreground",
        CapabilityExposure::Bot => "bot",
        CapabilityExposure::Both => "both",
    }
}

/// Prints the `om mcp list` table.
pub fn print_mcp_servers_table(servers: &[McpServerSummary]) {
    let mode = detect_color_mode();
    if servers.is_empty() {
        println!("{}", muted("No MCP servers configured.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = servers
        .iter()
        .map(|s| {
            vec![
                s.name.clone(),
                s.transport_kind.clone(),
                format_mcp_state(s.state).to_owned(),
                format_exposure(s.exposure).to_owned(),
                s.tools_count.to_string(),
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
    println!(
        "{}",
        render_header(&format!("MCP Servers ({})", servers.len()), mode)
    );
    println!(
        "{}",
        render_table(
            &[
                "Name", "Type", "State", "Tier", "Tools", "Skills", "Pin", "OAuth", "Target"
            ],
            &rows,
            &[0, 1, 2, 3, 4, 5, 7],
            mode,
        )
    );
}

/// Prints the `om mcp inspect <name>` detail card, mounted tools table, and recent `stderr` tail.
pub fn print_mcp_server_detail(detail: &McpServerDetail) {
    let mode = detect_color_mode();
    let s = &detail.summary;
    let rows = build_mcp_detail_rows(detail);

    println!(
        "{}",
        render_header(&format!("MCP Server · {}", s.name), mode)
    );
    println!("{}", render_kv_table(&rows, mode));

    if !detail.tools.is_empty() {
        let tool_rows: Vec<Vec<String>> = detail
            .tools
            .iter()
            .map(|t| {
                vec![
                    t.encoded_name.clone(),
                    t.raw_name.clone(),
                    truncate_single_line(&t.description, 60),
                ]
            })
            .collect();
        let tools_heading = match s.state {
            McpServerState::PinMismatch => "Discovered Tools (Blocked by Pin)",
            McpServerState::Degraded => "Retained Tools (Reconnecting)",
            _ => "Mounted Tools",
        };
        println!(
            "\n{}",
            render_header(&format!("{tools_heading} ({})", detail.tools.len()), mode)
        );
        println!(
            "{}",
            render_table(
                &["Capability", "Raw MCP Tool", "Description"],
                &tool_rows,
                &[0, 1],
                mode,
            )
        );
    }

    if !detail.skills.is_empty() {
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
        println!(
            "\n{}",
            render_header(&format!("{skills_heading} ({})", detail.skills.len()), mode)
        );
        println!(
            "{}",
            render_table(
                &["Skill", "Files", "Status", "Description"],
                &skill_rows,
                &[0, 1, 2],
                mode,
            )
        );
    }

    if !detail.stderr_tail.is_empty() {
        println!("\n{}", render_header("Recent stderr", mode));
        for line in &detail.stderr_tail {
            println!("  {}", muted(line, mode));
        }
    }
}

fn build_mcp_detail_rows(detail: &McpServerDetail) -> Vec<(&'static str, String)> {
    let s = &detail.summary;
    let mut rows = vec![
        ("Name", s.name.clone()),
        ("State", format_mcp_state(s.state).to_owned()),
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
    if let Some(info) = &detail.server_info {
        rows.push(("Server Info", info.clone()));
    }
    if let Some(pinned) = &detail.pinned_manifest_sha256 {
        rows.push(("Pinned SHA-256", pinned.clone()));
    }
    if let Some(cur) = &detail.current_manifest_sha256 {
        rows.push(("Current SHA-256", cur.clone()));
    }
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
