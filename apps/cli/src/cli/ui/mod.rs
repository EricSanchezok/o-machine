// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Presentation formatters for `om` subcommands, delegating visual palette, rounded UTF-8
//! tables, and adaptive 1:1 inline PNG QR codes to [`host::theme`] and [`host::qr`].

mod diagnostics;
mod identity;
mod runtime;
mod timeline;

pub use host::theme::truncate_single_line;
use proto::event::Part;
use proto::store::BotStatus;

use crate::error::{CliError, Result};

pub use diagnostics::{
    print_doctor_report_card, print_hooks_table, print_state_scan_table, print_traces_table,
};
pub use identity::{
    print_created_pairing_ticket, print_created_token_card, print_identity_card,
    print_machines_table, print_paired_card, print_pairing_tickets_table, print_rotated_token_card,
    print_token_whoami_card, print_tokens_table,
};
pub use runtime::{
    print_blob_meta_card, print_blob_presign_card, print_blob_sweep_report, print_bot_inspect,
    print_capability_groups_table, print_catalog_models_table, print_catalog_providers_table,
    print_control_service_detail, print_control_services_table, print_events_list,
    print_extension_config_test_result, print_extension_config_view, print_extension_detail,
    print_extension_graph, print_extension_permissions_card, print_extensions_table,
    print_models_table, print_permission_diff_card, print_probe_report, print_provider_detail,
    print_providers_table, print_registry_permissions_card, print_registry_search_table,
    print_routes_table, print_runtime_config_card, print_signal_specs_table, print_skill_inspect,
    print_skills_table, print_slots_table, print_status_card, print_trust_store,
    print_usage_records_table, render_bots_table_string, render_extension_permissions_card,
    render_status_string, render_usage_summary_string,
};
pub use timeline::{
    print_channels_table, print_timeline_compact_card, print_timeline_context_card,
    print_timeline_surface_card, render_timeline_compact_string, render_timeline_context_string,
    render_timeline_surface_string,
};

/// Prints `val` as pretty-printed JSON to `stdout`.
pub fn print_json<T: serde::Serialize>(val: &T) -> Result<()> {
    host::theme::print_json(val).map_err(CliError::Host)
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
