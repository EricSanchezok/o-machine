// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal cards and tables for paired machines, single-use peer pairing tickets,
//! cryptographic identity profiles, and active bearer tokens.

use gateway::CreatedPairingTicket;
use host::qr::render_pairing_qr_block;
use host::theme::{
    is_stdout_tty, muted, render_header, render_kv_table, render_table, success_badge,
};
use proto::identity::{IdentityLog, SignedIdentityProfile};
use proto::pairing::PairingTicketSummary;
use proto::permissions::TokenSummary;

use crate::env::{detect_color_mode, detect_terminal_graphics};
use crate::store::{MachineProfile, MachinesConfig};

/// Prints the saved machine profile confirmation card after `om pair join`.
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
        ("Planes", profile.planes.to_string()),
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
        ("Planes", created.summary.planes.to_string()),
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
                t.planes.to_string(),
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
                "No paired machines yet. Run `om pair join <uri>` to connect.",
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
                p.planes.to_string(),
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

/// Prints verified remote identity (`om identity show` / `update`).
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
                t.policy.planes.to_string(),
                if t.persisted { "persisted" } else { "memory" }.to_owned(),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &["Token ID", "Source", "Label", "Planes", "Kind"],
            &rows,
            &[4, 0, 1, 3],
            mode
        )
    );
}
