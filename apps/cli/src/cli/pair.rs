// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetrical peer pairing subcommands: `o-machine pair { join | create | list | revoke }`.

use clap::{Args, Subcommand, ValueEnum};
use gateway::{CreatePairingRequest, OMachineClient, PairOptions};
use host::theme::{success_badge, warning_badge};
use kernel::SystemClock;
use proto::SourceId;
use serde_json::json;

use crate::cli::ui::{
    print_created_pairing_ticket, print_json, print_paired_card, print_pairing_tickets_table,
};
use crate::env::{default_device_label, detect_color_mode};
use crate::error::Result;
use crate::store::MachineProfile;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `o-machine pair`.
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

/// CLI arguments for `o-machine pair join`.
#[derive(Debug, Args)]
pub struct PairJoinArgs {
    /// Compact `om://p/<base64url>` pairing URI displayed by `o-machine-server` or `o-machine pair create`.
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

/// Plane permission preset for `o-machine pair create`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PlanePreset {
    /// Full three-plane peer access (Data + Control + Capability; default for personal devices).
    #[default]
    Full,
    /// Conversational Data Plane only (ideal for restricted IM bridges or chat-only surfaces).
    Data,
    /// Administrative Control Plane only (scripts, monitoring dashboards).
    Control,
    /// Outbound remote Capability Plane only (`o-machine-node`, hardware peripherals).
    Capability,
}

/// CLI arguments for `o-machine pair create`.
#[derive(Debug, Args)]
pub struct PairCreateArgs {
    /// Optional pinned `SourceId` (`None` = open peer ticket where the joining device identifies itself).
    #[arg(long)]
    pub source: Option<String>,
    /// Plane permission preset (`full`, `data`, `control`, or `capability`; defaults to `full`).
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

/// CLI arguments for `o-machine pair revoke`.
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

    let paired = OMachineClient::pair_from_uri_with(
        uri.trim(),
        PairOptions {
            device_label: Some(resolved_label),
            device_kind: Some("cli".to_owned()),
            source_id,
        },
    )
    .await?;
    store.save_paired_machine(&paired, name, SystemClock::new().now_ms())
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
        PlanePreset::Control => CreatePairingRequest {
            source_id,
            allow_data: false,
            allow_control: true,
            allow_capability: false,
            ttl_secs: None,
            label: None,
            endpoints: None,
        },
        PlanePreset::Capability => CreatePairingRequest::capability_only(source_id),
    };
    req.ttl_secs = args.ttl_secs;
    req.label.clone_from(&args.label);
    if !args.advertised_endpoints.is_empty() {
        req.endpoints = Some(args.advertised_endpoints.clone());
    }

    let created = target.client.create_pairing_ticket(&req).await?;
    if json_out {
        print_json(&created)?;
    } else {
        print_created_pairing_ticket(&created);
    }
    Ok(())
}

async fn run_list(target_opts: &TargetOptions, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let tickets = target.client.list_pairing_tickets().await?;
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
    let revoked = target.client.revoke_pairing_ticket(&args.ticket_id).await?;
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
