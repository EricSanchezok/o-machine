// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal cards and tables for live runtime telemetry, specialist bots, static slots,
//! models, live config, usage billing, event timelines, and binary blobs.

use std::fmt::Write as _;

use gateway::{BlobSweepReport, StatusSnapshot};
use host::theme::{ColorMode, muted, render_header, render_kv_table, render_table, success_badge};
use kernel::oracle::ModelSpec;
use kernel::runtime::{RuntimeConfigView, StaticSlot};
use kernel::store::{BlobMeta, BotRecord, BotSummary};
use kernel::telemetry::{UsageRecord, UsageSummary};
use mcp::{
    McpPinPolicy, McpPinStatus, McpServerDetail, McpServerState, McpServerSummary, McpTransportSpec,
};
use proto::capability::CapabilityExposure;
use proto::event::{Event, EventKind};
use proto::{
    ExtensionDetail, ExtensionManifest, ExtensionPermissions, ExtensionSummary, SyscallAccess,
    UpcallAccess,
};

use crate::cli::ui::{format_bot_status, format_bytes, format_parts_text, truncate_single_line};
use crate::env::detect_color_mode;

/// Prints the `om status` summary card.
pub fn print_status_card(machine_label: &str, endpoint: &str, snapshot: &StatusSnapshot) {
    let mode = detect_color_mode();
    println!(
        "{}",
        render_status_string(machine_label, endpoint, snapshot, mode)
    );
}

/// Renders a formatted status card string (shared by `om status` and REPL `/status`).
#[must_use]
pub fn render_status_string(
    machine_label: &str,
    endpoint: &str,
    snapshot: &StatusSnapshot,
    mode: ColorMode,
) -> String {
    let m = &snapshot.metrics;
    let context_str = if m.foreground_context_limit > 0 {
        format!(
            "{} / {} tokens",
            m.foreground_context_tokens, m.foreground_context_limit
        )
    } else {
        format!("{} tokens", m.foreground_context_tokens)
    };
    let state_str = if m.foreground_busy {
        format!("busy (inbox: {})", m.foreground_inbox_depth)
    } else {
        format!("idle (inbox: {})", m.foreground_inbox_depth)
    };
    let rows = vec![
        ("Machine", machine_label.to_owned()),
        ("Endpoint", endpoint.to_owned()),
        ("Foreground", state_str),
        ("Context", context_str),
        (
            "Sessions",
            format!(
                "{} data · {} extensions",
                m.active_data_sessions, m.active_extension_sessions
            ),
        ),
        (
            "Bots",
            format!(
                "{} running · {} in roster · {} completed",
                m.active_bots,
                snapshot.bots.len(),
                m.completed_bot_runs_total
            ),
        ),
        (
            "Capabilities",
            format!(
                "{} tools · {} bot groups · {} active leases",
                snapshot.capabilities.len(),
                snapshot.bot_claims.len(),
                m.active_leases
            ),
        ),
        ("Models", format!("{} available", snapshot.models.len())),
        (
            "Inference",
            format!(
                "{} calls ({} errors) · {} in / {} cached / {} out",
                m.infer_calls_total,
                m.infer_errors_total,
                m.input_tokens_total,
                m.cached_read_tokens_total,
                m.output_tokens_total
            ),
        ),
    ];
    format!(
        "{}\n{}",
        render_header("Status", mode),
        render_kv_table(&rows, mode)
    )
}

/// Renders a specialist Bot roster table string (shared by `om bot list` and REPL `/bots`).
#[must_use]
pub fn render_bots_table_string(bots: &[BotSummary], mode: ColorMode) -> String {
    if bots.is_empty() {
        return muted("No specialist bots found.", mode);
    }
    let rows: Vec<Vec<String>> = bots
        .iter()
        .map(|b| {
            vec![
                b.id.to_string(),
                b.name.clone(),
                format_bot_status(b.status).to_owned(),
                truncate_single_line(b.status_note.as_deref().unwrap_or(&b.role), 80),
            ]
        })
        .collect();
    render_table(
        &["Bot ID", "Name", "Status", "Role / Note"],
        &rows,
        &[2, 0, 1],
        mode,
    )
}

/// Prints a detailed specialist Bot record and optional trailing events.
pub fn print_bot_inspect(bot: &BotRecord, events: &[Event]) {
    let mode = detect_color_mode();
    let rows = vec![
        ("Bot ID", bot.id.to_string()),
        ("Name", bot.name.clone()),
        ("Status", format_bot_status(bot.status).to_owned()),
        ("Role", bot.role.clone()),
        (
            "Status Note",
            bot.status_note
                .clone()
                .unwrap_or_else(|| "<none>".to_owned()),
        ),
        (
            "Usage",
            format!(
                "{} calls · {} in / {} out · ${:.4}",
                bot.total_usage.calls,
                bot.total_usage.input_tokens,
                bot.total_usage.output_tokens,
                bot.total_usage.cost_usd
            ),
        ),
    ];
    println!("{}", render_header("Bot Details", mode));
    println!("{}", render_kv_table(&rows, mode));
    if !events.is_empty() {
        println!("\n{}", render_header("Recent Bot Events", mode));
        print_events_list(events);
    }
}

/// Prints static prompt slots (`Zone 0C`).
pub fn print_slots_table(slots: &[StaticSlot]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Static Prompt Slots", mode));
    if slots.is_empty() {
        println!("{}", muted("No static slots configured.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = slots
        .iter()
        .map(|s| {
            vec![
                s.slot_id.clone(),
                format!("{} B", s.content.len()),
                truncate_single_line(&s.content, 80),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(&["Slot ID", "Size", "Preview"], &rows, &[1, 0], mode)
    );
}

/// Prints configured models exposed by the server's `Oracle`.
pub fn print_models_table(models: &[ModelSpec]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Available Models", mode));
    if models.is_empty() {
        println!("{}", muted("No models reported by server.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = models
        .iter()
        .map(|m| {
            vec![
                m.id.clone(),
                m.vendor.clone(),
                format!("{}k", m.max_context_tokens / 1000),
                format!("{}k", m.max_output_tokens / 1000),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Model ID", "Vendor", "Context", "Max Out"],
            &rows,
            &[2, 3, 1],
            mode
        )
    );
}

/// Prints the server's live hot-reloadable [`RuntimeConfigView`].
pub fn print_runtime_config_card(cfg: &RuntimeConfigView) {
    let mode = detect_color_mode();
    let rows = vec![
        ("Default Model", cfg.default_model.clone()),
        (
            "Bot Model",
            cfg.bot_model
                .clone()
                .unwrap_or_else(|| "<default_model>".to_owned()),
        ),
        (
            "Utility Model",
            cfg.utility_model
                .clone()
                .unwrap_or_else(|| "<default_model>".to_owned()),
        ),
        ("Static Slots", cfg.static_slots.len().to_string()),
        (
            "Capability Idle Timeout",
            format!("{} ms", cfg.capability_idle_timeout_ms),
        ),
        (
            "Stuck Thresholds",
            format!(
                "warn={} · abort={}",
                cfg.stuck_warn_threshold, cfg.stuck_abort_threshold
            ),
        ),
        (
            "Compaction Watermark",
            format!(
                "foreground={}% · bot={}%",
                cfg.foreground_compaction_watermark_pct, cfg.bot_compaction_watermark_pct
            ),
        ),
        ("Bot Max Hops", cfg.bot_max_hops.to_string()),
        (
            "Ephemeral Blob TTL",
            format!("{} ms", cfg.ephemeral_blob_ttl_ms),
        ),
    ];
    println!("{}", render_header("Live Runtime Config", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Renders a usage summary string (shared by `om usage` and REPL `/usage`).
#[must_use]
pub fn render_usage_summary_string(summary: &UsageSummary, mode: ColorMode) -> String {
    let rows = vec![
        ("Calls", summary.calls.to_string()),
        ("Input Tokens", summary.input_tokens.to_string()),
        ("Cached Read", summary.cached_read_tokens.to_string()),
        ("Cached Write", summary.cached_write_tokens.to_string()),
        ("Output Tokens", summary.output_tokens.to_string()),
        ("Reasoning Tokens", summary.reasoning_tokens.to_string()),
        ("Estimated Cost", format!("${:.4}", summary.cost_usd)),
    ];
    format!(
        "{}\n{}",
        render_header("Usage Summary", mode),
        render_kv_table(&rows, mode)
    )
}

/// Prints per-call usage records table.
pub fn print_usage_records_table(records: &[UsageRecord]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Usage Records", mode));
    if records.is_empty() {
        println!("{}", muted("No usage records found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = records
        .iter()
        .map(|r| {
            vec![
                r.caller.clone(),
                format!("{}/{}", r.usage.vendor, r.usage.model),
                format!(
                    "{}/{} (+{} cached)",
                    r.usage.input_tokens, r.usage.output_tokens, r.usage.cached_read_tokens
                ),
                format!("{} ms", r.usage.latency_ms),
                format!("${:.4}", r.usage.sanitized_cost_usd()),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Caller", "Model", "Tokens (in/out)", "Latency", "Cost"],
            &rows,
            &[3, 4, 0],
            mode
        )
    );
}

/// Prints a chronological list of persisted [`Event`] records.
pub fn print_events_list(events: &[Event]) {
    let mode = detect_color_mode();
    if events.is_empty() {
        println!("{}", muted("No events found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = events
        .iter()
        .map(|ev| {
            let (kind_label, preview) = match &ev.kind {
                EventKind::User { parts } => ("user".to_owned(), format_parts_text(parts)),
                EventKind::Assistant(turn) => {
                    let mut buf = format_parts_text(&turn.parts);
                    if !turn.calls.is_empty() {
                        let names: Vec<&str> = turn.calls.iter().map(|c| c.name.as_str()).collect();
                        if !buf.is_empty() {
                            buf.push(' ');
                        }
                        let _ = write!(buf, "[calls: {}]", names.join(", "));
                    }
                    ("assistant".to_owned(), buf)
                }
                EventKind::CapabilityResult {
                    call_id,
                    parts,
                    is_error,
                } => {
                    let tag = if *is_error { "tool_err" } else { "tool_ok" };
                    (format!("{tag}:{call_id}"), format_parts_text(parts))
                }
            };
            vec![
                format!("#{}", ev.id),
                kind_label,
                ev.source
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), |s| s.id.to_string()),
                truncate_single_line(&preview, 96),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["ID", "Kind", "Source", "Content"],
            &rows,
            &[0, 1, 2],
            mode
        )
    );
}

/// Prints metadata for a binary blob (`om blob head`).
pub fn print_blob_meta_card(meta: &BlobMeta) {
    let mode = detect_color_mode();
    let rows = vec![
        ("Blob ID", meta.id.to_string()),
        ("MIME Type", meta.mime.clone()),
        (
            "Filename",
            meta.name.clone().unwrap_or_else(|| "<unnamed>".to_owned()),
        ),
        ("Size", format_bytes(meta.size_bytes)),
        ("Pinned", if meta.pinned { "yes" } else { "no" }.to_owned()),
    ];
    println!("{}", render_header("Blob Metadata", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints a blob sweep report (`om blob sweep`).
pub fn print_blob_sweep_report(report: BlobSweepReport) {
    let mode = detect_color_mode();
    println!(
        "{}",
        success_badge(
            &format!("Swept {} expired ephemeral blob(s).", report.removed),
            mode
        )
    );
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
                "Name", "Type", "State", "Tier", "Tools", "Pin", "OAuth", "Target"
            ],
            &rows,
            &[0, 1, 2, 3, 4, 6],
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

/// Prints the `om ext list` summary table.
pub fn print_extensions_table(extensions: &[ExtensionSummary]) {
    let mode = detect_color_mode();
    if extensions.is_empty() {
        println!("{}", muted("No extensions installed.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = extensions
        .iter()
        .map(|e| {
            vec![
                e.id.clone(),
                e.version.clone(),
                e.state.as_str().to_owned(),
                format_upcalls_brief(e.permissions.upcalls),
                format_syscalls_brief(e.permissions.syscalls),
                e.pid.map_or_else(|| "-".to_owned(), |p| p.to_string()),
                e.restarts.to_string(),
            ]
        })
        .collect();
    println!(
        "{}",
        render_header(&format!("Extensions ({})", extensions.len()), mode)
    );
    println!(
        "{}",
        render_table(
            &[
                "ID", "Version", "State", "Upcalls", "Syscalls", "PID", "Restarts"
            ],
            &rows,
            &[0, 1, 2, 5, 6],
            mode,
        )
    );
}

/// Prints the `om ext inspect <id>` diagnostic card and recent `stderr` tail.
pub fn print_extension_detail(detail: &ExtensionDetail) {
    let mode = detect_color_mode();
    let s = &detail.summary;
    let m = &detail.manifest;
    let mut rows = vec![
        ("ID", s.id.clone()),
        ("Version", s.version.clone()),
        (
            "Name",
            m.extension
                .name
                .clone()
                .unwrap_or_else(|| "<unnamed>".to_owned()),
        ),
        ("State", s.state.as_str().to_owned()),
        ("Enabled", s.enabled.to_string()),
        (
            "Connected",
            if s.connected { "yes" } else { "no" }.to_owned(),
        ),
        (
            "PID",
            s.pid.map_or_else(|| "-".to_owned(), |p| p.to_string()),
        ),
        (
            "Session Epoch",
            s.epoch.map_or_else(|| "-".to_owned(), |e| e.to_string()),
        ),
        ("Restarts", s.restarts.to_string()),
        (
            "Command",
            format_command_line(&m.runtime.command, &m.runtime.args),
        ),
    ];
    if let Some(desc) = &m.extension.description {
        rows.push(("Description", desc.clone()));
    }
    if let Some(cli_cmd) = &m.runtime.cli_command {
        rows.push(("Companion CLI", format!("om-{} ({cli_cmd})", s.id)));
    }
    append_permission_rows(&mut rows, &s.permissions, &m.runtime.pass_env);
    if let Some(err) = &s.last_error {
        rows.push(("Last Error", err.clone()));
    }

    println!("{}", render_header(&format!("Extension · {}", s.id), mode));
    println!("{}", render_kv_table(&rows, mode));

    if !detail.stderr_tail.is_empty() {
        println!("\n{}", render_header("Recent stderr", mode));
        for line in &detail.stderr_tail {
            println!("  {}", muted(line, mode));
        }
    }
}

/// Prints a least-privilege permission audit card for an extension manifest prior to install.
pub fn print_extension_permissions_card(manifest: &ExtensionManifest) {
    let mode = detect_color_mode();
    let perms = manifest.to_permissions();
    let mut rows = vec![
        ("Extension ID", manifest.extension.id.clone()),
        ("Version", manifest.extension.version.clone()),
        ("Protocol", manifest.extension.protocol.clone()),
        (
            "Command",
            format_command_line(&manifest.runtime.command, &manifest.runtime.args),
        ),
    ];
    if let Some(name) = &manifest.extension.name {
        rows.push(("Name", name.clone()));
    }
    if let Some(desc) = &manifest.extension.description {
        rows.push(("Description", desc.clone()));
    }
    rows.push((
        "Companion CLI",
        manifest.runtime.cli_command.as_ref().map_or_else(
            || "none".to_owned(),
            |rel| format!("om-{} ({rel})", manifest.extension.id),
        ),
    ));
    append_permission_rows(&mut rows, &perms, &manifest.runtime.pass_env);

    println!("{}", render_header("Extension Permission Audit", mode));
    println!("{}", render_kv_table(&rows, mode));
}

fn append_permission_rows(
    rows: &mut Vec<(&'static str, String)>,
    perms: &ExtensionPermissions,
    pass_env: &[String],
) {
    rows.push(("Upcalls", format_upcalls_brief(perms.upcalls)));
    if !perms.hook_points.is_empty() {
        let hooks: Vec<&str> = perms.hook_points.iter().map(|hp| hp.as_str()).collect();
        rows.push(("Hook Points", hooks.join(", ")));
    }
    if !perms.control_namespaces.is_empty() {
        rows.push(("Control Namespaces", perms.control_namespaces.join(", ")));
    }
    rows.push(("Syscalls", format_syscalls_brief(perms.syscalls)));
    if !pass_env.is_empty() {
        rows.push(("Pass Env", pass_env.join(", ")));
    }
}

fn format_command_line(command: &str, args: &[String]) -> String {
    if args.is_empty() {
        command.to_owned()
    } else {
        format!("{command} {}", args.join(" "))
    }
}

fn format_upcalls_brief(up: UpcallAccess) -> String {
    let mut labels = Vec::new();
    if up.capability {
        labels.push("capability");
    }
    if up.hook {
        labels.push("hook");
    }
    if up.observe {
        labels.push("observe");
    }
    if up.control {
        labels.push("control");
    }
    if labels.is_empty() {
        "-".to_owned()
    } else {
        labels.join(",")
    }
}

fn format_syscalls_brief(sys: SyscallAccess) -> String {
    let mut labels = Vec::new();
    if sys.storage {
        labels.push("storage");
    }
    if sys.timeline {
        labels.push("timeline");
    }
    if sys.prompt {
        labels.push("prompt");
    }
    if sys.inference {
        labels.push("inference");
    }
    if sys.secrets {
        labels.push("secrets");
    }
    if labels.is_empty() {
        "-".to_owned()
    } else {
        labels.join(",")
    }
}
