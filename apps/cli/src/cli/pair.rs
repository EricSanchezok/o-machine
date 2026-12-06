// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetrical peer pairing subcommands: `om pair { join | create | list | revoke }`.

use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand, ValueEnum};
use host::theme::{success_badge, warning_badge};
use proto::SourceId;
use sdk::{CreatePairingRequest, OMachineClient, PairOptions};
use serde_json::json;

use crate::cli::ui::{
    print_created_pairing_ticket, print_json, print_paired_card, print_pairing_tickets_table,
};
use crate::env::{default_device_label, detect_color_mode};
use crate::error::Result;
use crate::store::MachineProfile;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om pair`.
#[derive(Debug, Subcommand)]
pub enum PairCommand {
    /// Redeem a single-use `om://p/...` pairing URI, verify `MachineId`, and store its `0600` bearer token.
    Join(PairJoinArgs),
    /// Mint a new single-use peer pairing ticket & adaptive 1:1 QR code on the connected server.
    Create(PairCreateArgs),
    /// List active unredeemed pairing tickets on the connected server.
    List,
    /// Revoke an unredeemed pairing ticket by `ticket_id`.
    Revoke(PairRevokeArgs),
}

/// CLI arguments for `om pair join`.
#[derive(Debug, Args)]
pub struct PairJoinArgs {
    /// Compact `om://p/<base64url>` pairing URI displayed by `oms` or `om pair create`.
    pub uri: String,
    /// Optional local alias for this server in `machines.toml` (defaults to handle/name or `"default"`).
    #[arg(long)]
    pub name: Option<String>,
    /// Human-readable label for this workstation stored on the server (defaults to local hostname).
    #[arg(long)]
    pub label: Option<String>,
    /// Optional explicit `SourceId` requested when joining an open peer ticket (e.g. `"cli:work"`).
    #[arg(long)]
    pub source: Option<String>,
}

/// Plane permission preset for `om pair create`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PlanePreset {
    /// Full three-plane peer access (Data + Control + Extension; default for personal devices).
    #[default]
    Full,
    /// Conversational Data Plane only (ideal for restricted IM bridges or chat-only surfaces).
    Data,
    /// Administrative Control Plane only (scripts, monitoring dashboards).
    Control,
    /// Extension Plane only (remote extensions, `omn`, hardware peripherals).
    Extension,
}

/// CLI arguments for `om pair create`.
#[derive(Debug, Args)]
pub struct PairCreateArgs {
    /// Optional pinned `SourceId` (`None` = open peer ticket where the joining device identifies itself).
    #[arg(long)]
    pub source: Option<String>,
    /// Plane permission preset (`full`, `data`, `control`, or `extension`; defaults to `full`).
    #[arg(long, value_enum, default_value_t = PlanePreset::Full)]
    pub planes: PlanePreset,
    /// Ticket time-to-live in seconds (`10..=86400`; server default `300`).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
    /// Optional fallback human-readable label recorded on the ticket.
    #[arg(long)]
    pub label: Option<String>,
    /// Optional explicit advertised endpoint override(s) embedded in the QR ticket (repeatable).
    #[arg(long = "advertise-endpoint")]
    pub advertised_endpoints: Vec<String>,
}

/// CLI arguments for `om pair revoke`.
#[derive(Debug, Args)]
pub struct PairRevokeArgs {
    /// Identifier of the pairing ticket to revoke.
    pub ticket_id: String,
}

/// Executes a `pair` subcommand.
pub async fn run_pair(target_opts: &TargetOptions, cmd: PairCommand, json_out: bool) -> Result<()> {
    match cmd {
        PairCommand::Join(args) => run_join(target_opts, &args, json_out).await,
        PairCommand::Create(args) => run_create(target_opts, &args, json_out).await,
        PairCommand::List => run_list(target_opts, json_out).await,
        PairCommand::Revoke(args) => run_revoke(target_opts, &args, json_out).await,
    }
}

/// Redeems `uri`, verifies `MachineId`, and saves the paired machine profile + `0600` token.
pub async fn execute_pair_join(
    target_opts: &TargetOptions,
    uri: &str,
    name: Option<&str>,
    label: Option<String>,
    requested_source: Option<&str>,
) -> Result<(String, MachineProfile)> {
    let store = ConnectionTarget::store_for(target_opts);
    let saved_label = store.load_config().ok().and_then(|c| c.device_label);
    let resolved_label = label
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or(saved_label)
        .unwrap_or_else(default_device_label);
    let source_id = requested_source
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(SourceId::new)
        .transpose()?;

    let paired = OMachineClient::pair_from_uri(
        uri.trim(),
        PairOptions {
            device_label: Some(resolved_label),
            device_kind: Some("cli".to_owned()),
            source_id,
            allow_insecure_http: target_opts.allow_insecure_http,
        },
    )
    .await?;
    store.save_paired_machine(
        &paired,
        name,
        target_opts.allow_insecure_http,
        now_unix_ms(),
    )
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

async fn run_join(target_opts: &TargetOptions, args: &PairJoinArgs, json_out: bool) -> Result<()> {
    let (alias, profile) = execute_pair_join(
        target_opts,
        &args.uri,
        args.name.as_deref(),
        args.label.clone(),
        args.source.as_deref(),
    )
    .await?;
    if json_out {
        print_json(&json!({ "alias": alias, "profile": profile }))?;
    } else {
        print_paired_card(&alias, &profile);
    }
    Ok(())
}

async fn run_create(
    target_opts: &TargetOptions,
    args: &PairCreateArgs,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let source_id = args
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(SourceId::new)
        .transpose()?;
    let mut req = match args.planes {
        PlanePreset::Full => CreatePairingRequest::full(source_id),
        PlanePreset::Data => CreatePairingRequest::data_only(source_id),
        PlanePreset::Control => CreatePairingRequest::control_only(source_id),
        PlanePreset::Extension => CreatePairingRequest::extension_only(source_id),
    };
    req.ttl_secs = args.ttl_secs;
    req.label.clone_from(&args.label);
    if !args.advertised_endpoints.is_empty() {
        req.endpoints = Some(args.advertised_endpoints.clone());
    }

    let created = target.client.pairing().create(&req).await?;
    if json_out {
        print_json(&created)?;
    } else {
        print_created_pairing_ticket(&created);
    }
    Ok(())
}

async fn run_list(target_opts: &TargetOptions, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let tickets = target.client.pairing().list().await?;
    if json_out {
        print_json(&json!({ "tickets": tickets }))?;
    } else {
        print_pairing_tickets_table(&tickets);
    }
    Ok(())
}

async fn run_revoke(
    target_opts: &TargetOptions,
    args: &PairRevokeArgs,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let revoked = target.client.pairing().revoke(&args.ticket_id).await?;
    if json_out {
        print_json(&json!({ "ticket_id": args.ticket_id, "revoked": revoked }))?;
    } else {
        let mode = detect_color_mode();
        if revoked {
            println!(
                "{}",
                success_badge(
                    &format!("Revoked pairing ticket '{}'.", args.ticket_id),
                    mode
                )
            );
        } else {
            println!(
                "{}",
                warning_badge(
                    &format!(
                        "Pairing ticket '{}' was not found or already redeemed.",
                        args.ticket_id
                    ),
                    mode
                )
            );
        }
    }
    Ok(())
}
