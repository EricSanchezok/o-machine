// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Terminal cards and tables for paired machines, single-use peer pairing tickets,
//! cryptographic identity profiles, and active bearer tokens.

use host::qr::render_pairing_qr_block;
use host::theme::{
    accent, is_stdout_tty, muted, render_header, render_kv_table, render_table, success_badge,
    warning_badge,
};
use proto::identity::{IdentityLog, SignedIdentityProfile};
use proto::pairing::PairingTicketSummary;
use proto::permissions::{ExtensionPermissions, TokenSummary};
use sdk::{CreatedPairingTicket, CreatedToken, RotatedToken};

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
    let mut rows = vec![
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
    if let Some(perms) = &created.summary.extension {
        rows.push(("Extension Scope", format_extension_scope(perms)));
    }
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
            let planes_display = t.extension.as_ref().map_or_else(
                || t.planes.to_string(),
                |perms| format!("{} [{}]", t.planes, perms.extension_id),
            );
            vec![
                t.ticket_id.clone(),
                t.source_id
                    .as_ref()
                    .map_or_else(|| "<auto>".to_owned(), ToString::to_string),
                planes_display,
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

/// Prints active bearer token summaries including lifecycle timestamps.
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
            let planes_display = t.policy.extension.as_ref().map_or_else(
                || t.policy.planes.to_string(),
                |perms| format!("{} [{}]", t.policy.planes, perms.extension_id),
            );
            vec![
                t.id.clone(),
                t.policy.source_id.to_string(),
                t.policy.label.as_deref().unwrap_or("-").to_owned(),
                planes_display,
                format_optional_utc_ms(t.created_at, "-"),
                format_optional_utc_ms(t.last_used_at, "never"),
                format_optional_utc_ms(t.expires_at, "never"),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &[
                "Token ID",
                "Source",
                "Label",
                "Planes",
                "Created",
                "Last Used",
                "Expires",
            ],
            &rows,
            &[4, 5, 6, 0, 1, 3],
            mode
        )
    );
}

/// Prints a newly minted bearer token card after `om token create`.
pub fn print_created_token_card(created: &CreatedToken) {
    let mode = detect_color_mode();
    let mut rows = vec![
        ("Token ID", created.summary.id.clone()),
        ("SourceId", created.summary.policy.source_id.to_string()),
        (
            "Label",
            created
                .summary
                .policy
                .label
                .clone()
                .unwrap_or_else(|| "<unset>".to_owned()),
        ),
        ("Planes", created.summary.policy.planes.to_string()),
        (
            "Expires",
            format_optional_utc_ms(created.summary.expires_at, "never"),
        ),
    ];
    if let Some(perms) = &created.summary.policy.extension {
        rows.push(("Extension Scope", format_extension_scope(perms)));
    }
    println!("{}", success_badge("Created new bearer token.", mode));
    println!("{}", render_kv_table(&rows, mode));
    println!(
        "\n{}",
        warning_badge("Save this bearer token now (shown ONCE):", mode)
    );
    println!("  {}", accent(&created.token, mode));
}

/// Prints the confirmation card after `om token rotate`.
///
/// When `local_profile_updated` is `Some(alias)`, the new secret has already been written atomically
/// to the local `0600` token store, so the raw secret is intentionally NOT echoed to stdout.
pub fn print_rotated_token_card(rotated: &RotatedToken, local_profile_updated: Option<&str>) {
    let mode = detect_color_mode();
    let mut rows = vec![
        ("New Token ID", rotated.summary.id.clone()),
        ("Previous ID", rotated.previous_id.clone()),
        ("SourceId", rotated.summary.policy.source_id.to_string()),
        ("Planes", rotated.summary.policy.planes.to_string()),
        (
            "Expires",
            format_optional_utc_ms(rotated.summary.expires_at, "never"),
        ),
        (
            "Previous Valid Until",
            format_optional_utc_ms(rotated.previous_expires_at, "revoked immediately"),
        ),
    ];
    if let Some(alias) = local_profile_updated {
        rows.push((
            "Local Profile",
            format!("updated 0600 token store for '{alias}'"),
        ));
    }
    println!("{}", success_badge("Rotated bearer token.", mode));
    println!("{}", render_kv_table(&rows, mode));
    if local_profile_updated.is_none() {
        println!(
            "\n{}",
            warning_badge("Save this replacement bearer token now (shown ONCE):", mode)
        );
        println!("  {}", accent(&rotated.token, mode));
    }
}

fn format_extension_scope(perms: &ExtensionPermissions) -> String {
    let mut parts = Vec::new();
    if !perms.upcalls.is_empty() {
        let vals: Vec<&str> = perms.upcalls.iter().map(|u| u.as_str()).collect();
        parts.push(format!("upcalls={}", vals.join(",")));
    }
    if !perms.syscalls.is_empty() {
        let vals: Vec<&str> = perms.syscalls.iter().map(|s| s.as_str()).collect();
        parts.push(format!("syscalls={}", vals.join(",")));
    }
    if !perms.control_call.is_empty() {
        let vals: Vec<&str> = perms.control_call.iter().map(String::as_str).collect();
        parts.push(format!("control_call={}", vals.join(",")));
    }
    if !perms.signal_emit.is_empty() {
        let vals: Vec<&str> = perms.signal_emit.iter().map(String::as_str).collect();
        parts.push(format!("signal_emit={}", vals.join(",")));
    }
    if parts.is_empty() {
        format!("ext:{} (minimal)", perms.extension_id)
    } else {
        format!("ext:{} ({})", perms.extension_id, parts.join("; "))
    }
}

fn format_optional_utc_ms(ts_ms: Option<i64>, empty_label: &str) -> String {
    let Some(ms) = ts_ms else {
        return empty_label.to_owned();
    };
    let secs = ms.div_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400);
    let hour = sec_of_day / 3_600;
    let minute = (sec_of_day % 3_600) / 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}Z")
}

// Source: Howard Hinnant's proleptic Gregorian civil_from_days algorithm (public domain).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097).cast_unsigned();
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe.cast_signed() + era * 400;
    let doy = u32::try_from(doe - (365 * yoe + yoe / 4 - yoe / 100)).unwrap_or(0);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m, d)
}
