// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal cards and tables for timeline context occupancy, manual compaction, static
//! `TurnSurface` inspection, and merged persisted + online channel ledgers.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, muted, render_header, render_kv_table, render_table, success_badge,
    truncate_single_line, warning_badge,
};
use proto::time::format_utc_rfc3339;
use sdk::{
    ChannelLedgerSummary, TimelineCompactReceipt, TimelineContextSnapshot, TimelineSurfaceSnapshot,
};

use super::format_bytes;
use crate::env::detect_color_mode;

/// Renders a read-only [`TimelineContextSnapshot`] for terminal output (`om timeline context` & `/context`).
#[must_use]
pub fn render_timeline_context_string(snap: &TimelineContextSnapshot, mode: ColorMode) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        render_header(&format!("Timeline Context · {}", snap.timeline), mode)
    );
    let occupancy = match (snap.max_context_tokens, snap.usage_pct) {
        (Some(max), Some(pct)) => format!("{} / {} tokens ({pct}%)", snap.estimated_tokens, max),
        (Some(max), None) => format!("{} / {} tokens", snap.estimated_tokens, max),
        (None, _) => format!("{} tokens (window unknown)", snap.estimated_tokens),
    };
    let rows = vec![
        ("Timeline", snap.timeline.clone()),
        ("Model", snap.model.clone()),
        (
            "Reasoning",
            snap.reasoning_effort
                .map_or_else(|| "default".to_owned(), |e| e.as_str().to_owned()),
        ),
        ("Context Usage", occupancy),
        ("Uncompacted Events", snap.uncompacted_events.to_string()),
        (
            "Compacted Through",
            format!("#{}", snap.compacted_through_id),
        ),
        (
            "Summary Size",
            format_bytes(u64::try_from(snap.compacted_summary_bytes).unwrap_or(u64::MAX)),
        ),
    ];
    out.push_str(&render_kv_table(&rows, mode));
    if let Some(summary) = &snap.compacted_summary {
        let _ = write!(
            out,
            "\n\n{}\n{summary}",
            render_header("Rolling Summary", mode)
        );
    }
    out
}

/// Prints a [`TimelineContextSnapshot`] card to stdout.
pub fn print_timeline_context_card(snap: &TimelineContextSnapshot) {
    println!(
        "{}",
        render_timeline_context_string(snap, detect_color_mode())
    );
}

/// Renders a [`TimelineCompactReceipt`] for terminal output (`om timeline compact` & `/compact`).
#[must_use]
pub fn render_timeline_compact_string(receipt: &TimelineCompactReceipt, mode: ColorMode) -> String {
    let mut out = String::new();
    let badge = if receipt.compacted {
        success_badge(
            &format!(
                "Compacted {} ({} -> {} est. tokens, through #{}).",
                receipt.timeline,
                receipt.before_tokens,
                receipt.after_tokens,
                receipt.compacted_through_id
            ),
            mode,
        )
    } else {
        warning_badge(
            &format!(
                "No older events eligible for compaction on {} ({} est. tokens).",
                receipt.timeline, receipt.before_tokens
            ),
            mode,
        )
    };
    let _ = writeln!(out, "{badge}");
    let rows = vec![
        ("Timeline", receipt.timeline.clone()),
        ("Compacted", receipt.compacted.to_string()),
        ("Tokens Before", receipt.before_tokens.to_string()),
        ("Tokens After", receipt.after_tokens.to_string()),
        (
            "Compacted Through",
            format!("#{}", receipt.compacted_through_id),
        ),
        (
            "Summary Size",
            format_bytes(u64::try_from(receipt.summary_bytes).unwrap_or(u64::MAX)),
        ),
    ];
    out.push_str(&render_kv_table(&rows, mode));
    out
}

/// Prints a [`TimelineCompactReceipt`] card to stdout.
pub fn print_timeline_compact_card(receipt: &TimelineCompactReceipt) {
    println!(
        "{}",
        render_timeline_compact_string(receipt, detect_color_mode())
    );
}

/// Renders a [`TimelineSurfaceSnapshot`] for terminal output (`om timeline surface` & `/surface`).
#[must_use]
pub fn render_timeline_surface_string(snap: &TimelineSurfaceSnapshot, mode: ColorMode) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        render_header(&format!("Turn Surface · {}", snap.timeline), mode)
    );
    let rows = vec![
        ("Timeline", snap.timeline.clone()),
        ("Actor", snap.actor.label()),
        ("Model", snap.model.clone()),
        (
            "Reasoning",
            snap.reasoning_effort
                .map_or_else(|| "default".to_owned(), |e| e.as_str().to_owned()),
        ),
        ("Capabilities", snap.capabilities.len().to_string()),
        ("CLI Capabilities", snap.cli_capabilities.len().to_string()),
        (
            "Group Instructions",
            snap.group_instructions_count.to_string(),
        ),
        ("Bot Claims", snap.bot_claims.len().to_string()),
        ("Skills", snap.skills.len().to_string()),
        ("Hooks", snap.hooks.len().to_string()),
        ("Static Slots", snap.static_slots.len().to_string()),
        (
            "Model Routes",
            if snap.model_routes.is_empty() {
                "-".to_owned()
            } else {
                snap.model_routes.join(", ")
            },
        ),
        (
            "Static Prompt",
            format!(
                "{} (~{} tokens)",
                format_bytes(u64::try_from(snap.static_prompt_bytes).unwrap_or(u64::MAX)),
                snap.estimated_static_tokens
            ),
        ),
    ];
    out.push_str(&render_kv_table(&rows, mode));
    if !snap.capabilities.is_empty() {
        let cap_names: Vec<&str> = snap.capabilities.iter().map(|c| c.name.as_str()).collect();
        let _ = write!(
            out,
            "\n{}",
            muted(
                &format!(
                    "Tools: {}",
                    truncate_single_line(&cap_names.join(", "), 120)
                ),
                mode
            )
        );
    }
    if !snap.cli_capabilities.is_empty() {
        let cli_names: Vec<&str> = snap
            .cli_capabilities
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        let _ = write!(
            out,
            "\n{}",
            muted(
                &format!(
                    "CLI Tools (om-call): {}",
                    truncate_single_line(&cli_names.join(", "), 120)
                ),
                mode
            )
        );
    }
    if let Some(prompt) = &snap.static_prompt {
        let _ = write!(
            out,
            "\n\n{}\n{prompt}",
            render_header("Static System Prompt", mode)
        );
    }
    out
}

/// Prints a [`TimelineSurfaceSnapshot`] card to stdout.
pub fn print_timeline_surface_card(snap: &TimelineSurfaceSnapshot) {
    println!(
        "{}",
        render_timeline_surface_string(snap, detect_color_mode())
    );
}

/// Prints the merged persisted + online channel ledger table (`om timeline channels`).
pub fn print_channels_table(channels: &[ChannelLedgerSummary]) {
    let mode = detect_color_mode();
    println!("{}", render_header("Channel Ledgers", mode));
    if channels.is_empty() {
        println!("{}", muted("No channels found.", mode));
        return;
    }
    let rows: Vec<Vec<String>> = channels
        .iter()
        .map(|ch| {
            let status = if ch.online {
                success_badge("online", mode)
            } else {
                muted("offline", mode)
            };
            let last_id = ch
                .last_event_id
                .map_or_else(|| "-".to_owned(), |id| format!("#{id}"));
            let last_at = ch
                .last_event_at_ms
                .map_or_else(|| "-".to_owned(), format_utc_rfc3339);
            vec![
                ch.source_id.to_string(),
                status,
                ch.event_count.to_string(),
                last_id,
                last_at,
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Source ID", "State", "Events", "Last ID", "Last Activity"],
            &rows,
            &[0, 0, 0, 0, 0],
            mode,
        )
    );
}
