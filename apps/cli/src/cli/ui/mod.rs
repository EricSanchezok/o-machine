// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Presentation formatters for `om` subcommands, delegating visual palette, rounded UTF-8
//! tables, and adaptive 1:1 inline PNG QR codes to [`host::theme`] and [`host::qr`].

mod identity;
mod runtime;

use kernel::store::BotStatus;
use proto::event::Part;

use crate::error::{CliError, Result};

pub use identity::{
    print_created_pairing_ticket, print_identity_card, print_machines_table, print_paired_card,
    print_pairing_tickets_table, print_tokens_table,
};
pub use runtime::{
    format_mcp_pin_policy, format_mcp_pin_status, format_mcp_state, print_blob_meta_card,
    print_blob_sweep_report, print_bot_inspect, print_events_list, print_extension_detail,
    print_extension_permissions_card, print_extensions_table, print_mcp_server_detail,
    print_mcp_servers_table, print_models_table, print_runtime_config_card, print_slots_table,
    print_status_card, print_usage_records_table, render_bots_table_string, render_status_string,
    render_usage_summary_string,
};

/// Prints `val` as pretty-printed JSON to `stdout`.
pub fn print_json<T: serde::Serialize>(val: &T) -> Result<()> {
    let rendered = serde_json::to_string_pretty(val)
        .map_err(|err| CliError::Config(format!("failed to render JSON output: {err}")))?;
    println!("{rendered}");
    Ok(())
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
