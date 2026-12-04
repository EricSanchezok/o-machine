// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Presentation formatters for `o-machine` subcommands, delegating visual palette, rounded UTF-8
//! tables, and adaptive 1:1 inline PNG QR codes to [`host::theme`] and [`host::qr`].

use std::fmt::Write as _;

use gateway::{BlobSweepReport, CreatedPairingTicket, StatusSnapshot};
use host::qr::render_pairing_qr_block;
use host::theme::{
    ColorMode, is_stdout_tty, muted, render_header, render_kv_table, render_table, success_badge,
};
use kernel::gateway::{TokenPolicy, TokenSummary};
use kernel::oracle::ModelSpec;
use kernel::runtime::{RuntimeConfigView, StaticSlot};
use kernel::store::{BlobMeta, BotRecord, BotStatus, BotSummary};
use kernel::telemetry::{UsageRecord, UsageSummary};
use proto::event::{Event, EventKind, Part};
use proto::identity::{IdentityLog, PairingTicketSummary, SignedIdentityProfile};

use crate::env::{detect_color_mode, detect_terminal_graphics};
use crate::error::{CliError, Result};
use crate::store::{MachineProfile, MachinesConfig};

/// Prints `val` as pretty-printed JSON to `stdout`.
pub fn print_json<T: serde::Serialize>(val: &T) -> Result<()> {
    let rendered = serde_json::to_string_pretty(val)
        .map_err(|err| CliError::Config(format!("failed to render JSON output: {err}")))?;
    println!("{rendered}");
    Ok(())
}

/// Formats granted plane flags into a compact label (e.g. `"data,control,cap"`).
#[must_use]
pub fn format_planes(allow_data: bool, allow_control: bool, allow_capability: bool) -> String {
    let mut parts = Vec::with_capacity(3);
    if allow_data {
        parts.push("data");
    }
    if allow_control {
        parts.push("control");
    }
    if allow_capability {
        parts.push("capability");
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(",")
    }
}

/// Formats a [`TokenPolicy`]'s granted planes compactly.
#[must_use]
pub fn format_policy_planes(policy: &TokenPolicy) -> String {
    format_planes(
        policy.allow_data,
        policy.allow_control,
        policy.allow_capability,
    )
}

/// Formats a [`BotStatus`] into a concise lowercase label.
#[must_use]
pub const fn format_bot_status(status: BotStatus) -> &'static str {
    match status {
        BotStatus::Idle => "idle",
        BotStatus::Running => "running",
        BotStatus::Failed => "failed",
        BotStatus::Cancelled => "cancelled",
        BotStatus::Closed => "closed",
    }
}

/// Formats a byte count into a concise human-readable unit (`512 B`, `12.4 KiB`, `3.2 MiB`).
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

/// Summarizes [`Part`] entries into clean human-readable lines for terminal display.
#[must_use]
pub fn format_parts_text(parts: &[Part]) -> String {
    let mut blocks = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } => {
                if !text.is_empty() {
                    blocks.push(text.clone());
                }
            }
            Part::Blob { id, mime, name } => {
                let label = name.as_deref().unwrap_or("unnamed");
                blocks.push(format!("[attachment: {label} · {mime} · {id}]"));
            }
            Part::Data { kind, payload } => {
                blocks.push(format!(
                    "[data:{kind}] {}",
                    truncate_single_line(&payload.to_string(), 120)
                ));
            }
        }
    }
    blocks.join("\n")
}

/// Truncates a string to at most `max_chars` characters on a single line for compact tables.
#[must_use]
pub fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Prints the `o-machine status` summary card.
pub fn print_status_card(target_label: &str, endpoint: &str, snapshot: &StatusSnapshot) {
    let mode = detect_color_mode();
    println!(
        "{}",
        render_status_string(target_label, endpoint, snapshot, mode)
    );
}

/// Renders a formatted status card string (shared by `o-machine status` and REPL `/status`).
#[must_use]
pub fn render_status_string(
    target_label: &str,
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
        ("Machine", target_label.to_owned()),
        ("Endpoint", endpoint.to_owned()),
        ("Foreground", state_str),
        ("Context", context_str),
        (
            "Sessions",
            format!(
                "{} data · {} capability nodes",
                m.active_data_sessions, m.active_capability_sessions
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

/// Prints the saved machine profile confirmation card after `o-machine pair join`.
pub fn print_paired_card(alias: &str, profile: &MachineProfile) {
    let mode = detect_color_mode();
    let rows = vec![
        ("Alias", alias.to_owned()),
        ("MachineId", profile.machine_id.to_string()),
        (
            "Server Name",
            profile
                .display_name
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
        (
            "Device Label",
            profile
                .device_label
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
        ("SourceId", profile.source_id.to_string()),
        ("Token ID", profile.token_id.clone()),
        (
            "Planes",
            format_planes(
                profile.allow_data,
                profile.allow_control,
                profile.allow_capability,
            ),
        ),
        ("Endpoints", profile.endpoints.join(", ")),
    ];
    println!(
        "{}",
        success_badge(&format!("Paired and activated machine '{alias}'."), mode)
    );
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints a newly minted single-use peer pairing ticket with adaptive 1:1 inline PNG QR.
pub fn print_created_pairing_ticket(created: &CreatedPairingTicket) {
    let mode = detect_color_mode();
    let graphics = detect_terminal_graphics(is_stdout_tty());
    let ttl_ms = created
        .summary
        .expires_at
        .saturating_sub(created.summary.created_at);
    let source_display = created
        .summary
        .source_id
        .as_ref()
        .map_or_else(|| "<auto>".to_owned(), ToString::to_string);
    let rows = vec![
        ("Ticket ID", created.summary.ticket_id.clone()),
        ("SourceId", source_display),
        (
            "Planes",
            format_planes(
                created.summary.allow_data,
                created.summary.allow_control,
                created.summary.allow_capability,
            ),
        ),
        (
            "Label",
            created
                .summary
                .label
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
    ];
    println!("{}", render_header("Pairing Ticket Created", mode));
    println!("{}", render_kv_table(&rows, mode));
    println!(
        "{}",
        render_pairing_qr_block("Pair a device", ttl_ms, &created.uri, mode, graphics)
    );
}

/// Prints active unredeemed pairing tickets.
pub fn print_pairing_tickets_table(tickets: &[PairingTicketSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Active Pairing Tickets", mode));
    if tickets.is_empty() {
        println!("{}", muted("No active unredeemed pairing tickets.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = tickets
        .iter()
        .map(|t| {
            vec![
                t.ticket_id.clone(),
                t.source_id
                    .as_ref()
                    .map_or_else(|| "<auto>".to_owned(), ToString::to_string),
                format_planes(t.allow_data, t.allow_control, t.allow_capability),
                t.label.clone().unwrap_or_else(|| "-".to_owned()),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Ticket ID", "Source", "Planes", "Label"],
            &rows,
            &[0, 1, 2],
            mode
        )
    );
}

/// Prints all paired local machines from `machines.toml`.
pub fn print_machines_table(cfg: &MachinesConfig) {
    let mode = detect_color_mode();
    println!("{}", render_header("Paired Machines", mode));
    if cfg.machines.is_empty() {
        println!(
            "{}",
            muted(
                "No paired machines yet. Run `o-machine pair join <uri>` to connect.",
                mode
            )
        );
        return;
    }
    let rows: Vec<Vec<String>> = cfg
        .machines
        .iter()
        .map(|(name, p)| {
            let marker = if cfg.active_machine.as_deref() == Some(name.as_str()) {
                format!("* {name}")
            } else {
                format!("  {name}")
            };
            vec![
                marker,
                p.display_name
                    .clone()
                    .or_else(|| p.handle.clone())
                    .unwrap_or_else(|| "-".to_owned()),
                p.endpoints
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "-".to_owned()),
                format_planes(p.allow_data, p.allow_control, p.allow_capability),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Alias", "Name", "Primary Endpoint", "Planes"],
            &rows,
            &[0, 3],
            mode
        )
    );
}

/// Renders a specialist Bot roster table string (shared by `o-machine bot list` and REPL `/bots`).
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
        &[0, 1, 2],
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
        render_table(&["Slot ID", "Size", "Preview"], &rows, &[0, 1], mode)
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
            &[1, 2, 3],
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

/// Prints verified remote identity (`o-machine identity show` / `update`).
pub fn print_identity_card(log: &IdentityLog, signed: &SignedIdentityProfile) {
    let mode = detect_color_mode();
    let seq = log.events.last().map_or(0, |e| e.seq);
    let endpoints = if signed.profile.endpoints.is_empty() {
        "<unset>".to_owned()
    } else {
        signed.profile.endpoints.join(", ")
    };
    let rows = vec![
        ("MachineId", log.machine_id.to_string()),
        ("Key Rotation Seq", seq.to_string()),
        ("Profile Version", signed.profile.version.to_string()),
        (
            "Display Name",
            signed
                .profile
                .display_name
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
        (
            "Handle",
            signed
                .profile
                .handle
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
        ("Endpoints", endpoints),
    ];
    println!("{}", render_header("Verified Identity", mode));
    println!("{}", render_kv_table(&rows, mode));
}

/// Prints active bearer token summaries.
pub fn print_tokens_table(tokens: &[TokenSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Active Bearer Tokens", mode));
    if tokens.is_empty() {
        println!("{}", muted("No active bearer tokens.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = tokens
        .iter()
        .map(|t| {
            vec![
                t.id.clone(),
                t.policy.source_id.to_string(),
                t.policy.label.as_deref().unwrap_or("-").to_owned(),
                format_policy_planes(&t.policy),
                if t.persisted { "persisted" } else { "memory" }.to_owned(),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Token ID", "Source", "Label", "Planes", "Kind"],
            &rows,
            &[0, 1, 3, 4],
            mode
        )
    );
}

/// Renders a usage summary string (shared by `o-machine usage` and REPL `/usage`).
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
            &[0, 3, 4],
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

/// Prints metadata for a binary blob (`o-machine blob head`).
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

/// Prints a blob sweep report (`o-machine blob sweep`).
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
