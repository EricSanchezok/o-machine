// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-realtime`) automatically dispatched by `om realtime ...`.

pub mod ui;

use std::collections::BTreeMap;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use host::theme::{ColorMode, print_json, terminal_width};
use proto::{SourceId, Value};
use sdk::cli::ExtensionCliTarget;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;

use crate::client::RealtimeControlClient as _;
use crate::contract::{
    RealtimeAgentDispatchSpec, RealtimeDataDelivery, RealtimeDispatchCreateRequest,
    RealtimeDispatchDeleteRequest, RealtimeDispatchListRequest, RealtimeError,
    RealtimeFloorAcquireRequest, RealtimeFloorReleaseRequest, RealtimeFloorRenewRequest,
    RealtimeFloorState, RealtimeIfExistsPolicy, RealtimeJoinRole, RealtimeParticipantKickRequest,
    RealtimePublishSource, RealtimeSessionCloseRequest, RealtimeSessionGetRequest,
    RealtimeSessionJoinRequest, RealtimeSessionKind, RealtimeSessionListRequest,
    RealtimeSessionOpenRequest, RealtimeSessionRefreshTokenRequest, RealtimeSessionSendDataRequest,
    RealtimeSessionStatus, RealtimeSessionUpdateRequest, RealtimeTrackMuteRequest, Result,
    TOPIC_CONTROL_RELIABLE, TOPIC_REALTIME_LOSSY,
};
use crate::env::{detect_cli_color_mode, is_json_env_set};

/// Top-level `om-realtime` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-realtime",
    version,
    about = "Operate, inspect, and diagnose O-Machine real-time WebRTC SFU sessions and Floor Control"
)]
pub struct RealtimeCli {
    /// Server connection & output flags injected by `om realtime ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Realtime operation to execute.
    #[command(subcommand)]
    pub command: RealtimeCommand,
}

/// Supported subcommands under `om realtime`.
#[derive(Debug, Subcommand)]
pub enum RealtimeCommand {
    /// Show SFU provider health, config revision, active/draining session counts, and reconciler status.
    Status,
    /// Probe SFU connectivity, check host-to-SFU clock skew, and print self-hosted deployment checklist.
    Doctor,
    /// Open a short-lived demo room, mint a `JoinOffer`, and print clickable `LiveKit` Meet & Connection Test URLs.
    Demo(DemoArgs),
    /// Poll active realtime sessions in a live terminal view (Ctrl-C to exit).
    Watch(WatchArgs),
    /// Inspect one session record together with live SFU participants and tracks (`session get --live`).
    Inspect(InspectArgs),
    /// Manage real-time SFU sessions (`open`, `join`, `refresh-token`, `list`, `get`, `update`, `close`, `send-data`).
    Session {
        /// Session operation to execute.
        #[command(subcommand)]
        action: SessionCommand,
    },
    /// Manage mutual-exclusion Floor Control (`acquire`, `renew`, `release`).
    Floor {
        /// Floor Control operation to execute.
        #[command(subcommand)]
        action: FloorCommand,
    },
    /// Moderate room participants (`kick`).
    Participant {
        /// Participant operation to execute.
        #[command(subcommand)]
        action: ParticipantCommand,
    },
    /// Moderate published media tracks (`mute`).
    Track {
        /// Track operation to execute.
        #[command(subcommand)]
        action: TrackCommand,
    },
    /// Manage explicit `livekit-agents` worker dispatches (`create`, `list`, `delete`).
    Dispatch {
        /// Agent dispatch operation to execute.
        #[command(subcommand)]
        action: DispatchCommand,
    },
}

/// Arguments for `om realtime demo`.
#[derive(Debug, Args)]
pub struct DemoArgs {
    /// Optional human-readable demo room title.
    #[arg(long, default_value = "O-Machine Realtime Demo")]
    pub title: String,
    /// Maximum demo session duration in seconds (`60..=3600`).
    #[arg(long, default_value_t = 300)]
    pub duration_secs: u64,
    /// Display name for the demo participant join offer.
    #[arg(long, default_value = "O-Machine Operator")]
    pub display_name: String,
    /// Print raw JWT and tokenized `LiveKit` Meet URL in human terminal output.
    #[arg(long, default_value_t = false)]
    pub show_token: bool,
}

/// Arguments for `om realtime watch`.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Polling cadence in seconds (minimum `1`).
    #[arg(long, default_value_t = 2)]
    pub interval_secs: u64,
    /// Optional finite refresh count (runs until Ctrl-C when omitted).
    #[arg(long)]
    pub iterations: Option<usize>,
    /// Include closed historical sessions in the table.
    #[arg(long, default_value_t = false)]
    pub include_closed: bool,
}

/// Arguments for `om realtime inspect`.
#[derive(Debug, Args)]
pub struct InspectArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Query live SFU participants and published media tracks (defaults to `true`).
    #[arg(long, default_value_t = true)]
    pub live: bool,
}

/// Subcommands under `om realtime session`.
#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Explicitly create (or idempotently reuse via `--resource-key`) a real-time SFU session.
    Open(SessionOpenArgs),
    /// Join an active session with a unique multi-window composite identity.
    Join(SessionJoinArgs),
    /// Re-mint a short-lived JWT in place for an existing `participant_identity`.
    RefreshToken(SessionRefreshTokenArgs),
    /// List real-time sessions matching optional filters.
    List(SessionListArgs),
    /// Inspect one session record with optional `--live` SFU snapshot.
    Get(SessionGetArgs),
    /// Update low-frequency session title or application metadata.
    Update(SessionUpdateArgs),
    /// Close a session and delete its SFU room idempotently.
    Close(SessionCloseArgs),
    /// Inject a server-authoritative `DataChannel` message without opening a WebRTC connection.
    SendData(SessionSendDataArgs),
}

/// Arguments for `om realtime session open`.
#[derive(Debug, Args)]
pub struct SessionOpenArgs {
    /// Session kind (`voice`, `browser`, `device`, `robot`, `custom`).
    #[arg(long, default_value = "custom")]
    pub kind: String,
    /// Optional human-readable session title.
    #[arg(long)]
    pub title: Option<String>,
    /// Optional caller-scoped idempotency binding key (e.g. `tab:42`).
    #[arg(long)]
    pub resource_key: Option<String>,
    /// Conflict policy when `resource_key` already exists (`reuse` or `error`).
    #[arg(long, default_value = "reuse")]
    pub if_exists: String,
    /// Initial Floor Control state (`released` or `agent_owned`).
    #[arg(long)]
    pub initial_floor: Option<String>,
    /// Optional SFU `empty_timeout` in seconds.
    #[arg(long)]
    pub empty_timeout_secs: Option<u32>,
    /// Optional SFU `departure_timeout` in seconds.
    #[arg(long)]
    pub departure_timeout_secs: Option<u32>,
    /// Optional hard maximum session duration in seconds.
    #[arg(long)]
    pub max_duration_secs: Option<u64>,
    /// Optional maximum concurrent participants permitted by the SFU.
    #[arg(long)]
    pub max_participants: Option<u32>,
    /// Close automatically when the owning producer leaves the SFU.
    #[arg(long, default_value_t = false)]
    pub close_when_owner_leaves: bool,
    /// Optional `livekit-agents` worker name(s) to dispatch immediately (repeatable).
    #[arg(long = "agent")]
    pub agents: Vec<String>,
    /// Skip minting an initial `JoinOffer` on open.
    #[arg(long, default_value_t = false)]
    pub no_join: bool,
    /// Optional role override for the initial join (`viewer`, `controller`, `publisher`, `participant`, `agent`).
    #[arg(long)]
    pub role: Option<String>,
    /// Optional display name for the initial join.
    #[arg(long)]
    pub display_name: Option<String>,
    /// Optional JSON application metadata (`om.app_meta`).
    #[arg(long)]
    pub metadata: Option<String>,
    /// Print raw JWT in human terminal output.
    #[arg(long, default_value_t = false)]
    pub show_token: bool,
}

/// Arguments for `om realtime session join`.
#[derive(Debug, Args)]
pub struct SessionJoinArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Desired participant role (`viewer`, `controller`, `publisher`, `participant`, `agent`).
    #[arg(long, default_value = "viewer")]
    pub role: String,
    /// Optional display name.
    #[arg(long)]
    pub display_name: Option<String>,
    /// Optional media publish source allowlist (repeatable: `camera`, `microphone`, `screen_share`, `screen_share_audio`).
    #[arg(long = "allow-source")]
    pub allowed_sources: Vec<String>,
    /// Optional JWT TTL override (`30..=600` seconds).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
    /// Custom non-reserved participant attributes in `key=value` format (repeatable).
    #[arg(long = "attr")]
    pub attributes: Vec<String>,
    /// Join as a hidden observer.
    #[arg(long, default_value_t = false)]
    pub hidden: bool,
    /// Print raw JWT in human terminal output.
    #[arg(long, default_value_t = false)]
    pub show_token: bool,
}

/// Arguments for `om realtime session refresh-token`.
#[derive(Debug, Args)]
pub struct SessionRefreshTokenArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Existing composite participant identity (`<source_id>#<join_id>`).
    pub participant_identity: String,
    /// Optional JWT TTL override (`30..=600` seconds).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
    /// Print raw JWT in human terminal output.
    #[arg(long, default_value_t = false)]
    pub show_token: bool,
}

/// Arguments for `om realtime session list`.
#[derive(Debug, Args)]
pub struct SessionListArgs {
    /// Optional session kind filter (`voice`, `browser`, `device`, `robot`, `custom`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Optional owner `SourceId` filter.
    #[arg(long)]
    pub owner: Option<String>,
    /// Optional `resource_key` filter.
    #[arg(long)]
    pub resource_key: Option<String>,
    /// Optional status filter (`active`, `draining`, `closed`).
    #[arg(long)]
    pub status: Option<String>,
    /// Include closed historical sessions when `--status` is omitted.
    #[arg(long, default_value_t = false)]
    pub include_closed: bool,
}

/// Arguments for `om realtime session get`.
#[derive(Debug, Args)]
pub struct SessionGetArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Query live SFU participants and published media tracks.
    #[arg(long, default_value_t = false)]
    pub live: bool,
}

/// Arguments for `om realtime session update`.
#[derive(Debug, Args)]
pub struct SessionUpdateArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Optional updated title.
    #[arg(long)]
    pub title: Option<String>,
    /// Optional updated JSON application metadata (`om.app_meta`).
    #[arg(long)]
    pub metadata: Option<String>,
}

/// Arguments for `om realtime session close`.
#[derive(Debug, Args)]
pub struct SessionCloseArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Optional human-readable close note.
    #[arg(long)]
    pub reason: Option<String>,
}

/// Arguments for `om realtime session send-data`.
#[derive(Debug, Args)]
pub struct SessionSendDataArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Delivery channel (`reliable` <= 15 KiB or `lossy` <= 1300 B).
    #[arg(long, default_value = "reliable")]
    pub delivery: String,
    /// `DataChannel` topic (defaults to `om.ctrl.reliable` or `om.rt.lossy`).
    #[arg(long)]
    pub topic: Option<String>,
    /// JSON payload string to transmit.
    #[arg(long)]
    pub payload: String,
    /// Optional target participant identity(ies); omits to broadcast room-wide.
    #[arg(long = "to")]
    pub destinations: Vec<String>,
}

/// Subcommands under `om realtime floor`.
#[derive(Debug, Subcommand)]
pub enum FloorCommand {
    /// Acquire exclusive Floor Control for a participant identity.
    Acquire {
        /// Target session identifier.
        session_id: String,
        /// Composite `participant_identity` acquiring the floor.
        participant_identity: String,
        /// Optional lease TTL in seconds (`10..=3600`).
        #[arg(long)]
        lease_secs: Option<u64>,
        /// Operator-only override to preempt an existing unexpired human holder.
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Extend an active Floor Control lease matching `--epoch`.
    Renew {
        /// Target session identifier.
        session_id: String,
        /// Expected current `lease_epoch`.
        #[arg(long)]
        epoch: u64,
        /// Optional new TTL in seconds (`10..=3600`).
        #[arg(long)]
        lease_secs: Option<u64>,
    },
    /// Release Floor Control back to the session default state.
    Release {
        /// Target session identifier.
        session_id: String,
        /// Optional expected `lease_epoch` for compare-and-release safety.
        #[arg(long)]
        epoch: Option<u64>,
    },
}

/// Subcommands under `om realtime participant`.
#[derive(Debug, Subcommand)]
pub enum ParticipantCommand {
    /// Evict a participant or all joins of a `SourceId` with `revoke_token_ts`.
    Kick {
        /// Target session identifier.
        session_id: String,
        /// Specific composite `participant_identity` to evict.
        #[arg(long)]
        identity: Option<String>,
        /// Evict all joins belonging to this `SourceId` in the session.
        #[arg(long)]
        source: Option<String>,
        /// Optional human-readable kick reason.
        #[arg(long)]
        reason: Option<String>,
    },
}

/// Subcommands under `om realtime track`.
#[derive(Debug, Subcommand)]
pub enum TrackCommand {
    /// Mute or unmute a participant's published media track without kicking them.
    Mute {
        /// Target session identifier.
        session_id: String,
        /// Target composite `participant_identity`.
        participant_identity: String,
        /// SFU track SID (from `om realtime inspect <session_id> --live`).
        track_sid: String,
        /// Unmute instead of muting (requires `room.enable_remote_unmute: true` on the SFU).
        #[arg(long, default_value_t = false)]
        unmute: bool,
    },
}

/// Subcommands under `om realtime dispatch`.
#[derive(Debug, Subcommand)]
pub enum DispatchCommand {
    /// Dispatch a `livekit-agents` worker into the session room.
    Create {
        /// Target session identifier.
        session_id: String,
        /// Registered `livekit-agents` worker name.
        agent_name: String,
        /// Optional initialization metadata passed to the agent worker.
        #[arg(long)]
        metadata: Option<String>,
    },
    /// List active `livekit-agents` dispatches on the session room.
    List {
        /// Target session identifier.
        session_id: String,
    },
    /// Delete an active `livekit-agents` dispatch from the session room.
    Delete {
        /// Target session identifier.
        session_id: String,
        /// Dispatch identifier to remove.
        dispatch_id: String,
    },
}

/// Executes a parsed [`RealtimeCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: RealtimeCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_cli_color_mode();
    let client = cli
        .target
        .build_client()
        .map_err(RealtimeError::Transport)?;

    match cli.command {
        RealtimeCommand::Status => run_status(&client, json_mode, color).await,
        RealtimeCommand::Doctor => run_doctor(&client, json_mode, color).await,
        RealtimeCommand::Demo(args) => run_demo(&client, &args, json_mode, color).await,
        RealtimeCommand::Watch(args) => run_watch(&client, &args, json_mode, color).await,
        RealtimeCommand::Inspect(args) => {
            run_session_get(
                &client,
                &SessionGetArgs {
                    session_id: args.session_id,
                    live: args.live,
                },
                json_mode,
                color,
            )
            .await
        }
        RealtimeCommand::Session { action } => run_session(&client, action, json_mode, color).await,
        RealtimeCommand::Floor { action } => run_floor(&client, action, json_mode, color).await,
        RealtimeCommand::Participant { action } => {
            run_participant(&client, action, json_mode, color).await
        }
        RealtimeCommand::Track { action } => run_track(&client, action, json_mode, color).await,
        RealtimeCommand::Dispatch { action } => {
            run_dispatch(&client, action, json_mode, color).await
        }
    }
}

async fn run_status(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client.realtime_status().await.map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&report);
    }
    println!("{}", ui::render_status(&report, color, terminal_width()));
    Ok(())
}

async fn run_doctor(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client
        .realtime_test_config()
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        emit_json(&report)?;
    } else {
        println!("{}", ui::render_doctor(&report, color, terminal_width()));
    }
    if !report.ok {
        return Err(RealtimeError::Provider(report.message));
    }
    Ok(())
}

async fn run_demo(
    client: &OMachineClient,
    args: &DemoArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let req = RealtimeSessionOpenRequest {
        kind: RealtimeSessionKind::Custom,
        title: Some(args.title.clone()),
        max_duration_secs: Some(args.duration_secs),
        join: true,
        join_role: Some(RealtimeJoinRole::Participant),
        display_name: Some(args.display_name.clone()),
        ..Default::default()
    };
    let resp = client
        .realtime_session_open(&req)
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_demo(&resp, args.show_token, color, terminal_width())
    );
    Ok(())
}

async fn run_watch(
    client: &OMachineClient,
    args: &WatchArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let interval = Duration::from_secs(args.interval_secs.max(1));
    let mut step = 0usize;
    loop {
        let status = client.realtime_status().await.map_err(map_gateway_err)?;
        let sessions = client
            .realtime_session_list(&RealtimeSessionListRequest {
                include_closed: args.include_closed,
                ..Default::default()
            })
            .await
            .map_err(map_gateway_err)?;

        if json_mode {
            emit_json(&serde_json::json!({
                "status": status,
                "sessions": sessions.sessions,
            }))?;
        } else {
            if step > 0 {
                println!();
            }
            println!(
                "{}",
                ui::render_watch_snapshot(&status, &sessions, color, terminal_width())
            );
        }

        step += 1;
        if let Some(limit) = args.iterations
            && step >= limit
        {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    Ok(())
}

async fn run_session(
    client: &OMachineClient,
    action: SessionCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        SessionCommand::Open(args) => run_session_open(client, args, json_mode, color).await,
        SessionCommand::Join(args) => run_session_join(client, args, json_mode, color).await,
        SessionCommand::RefreshToken(args) => {
            run_session_refresh_token(client, args, json_mode, color).await
        }
        SessionCommand::List(args) => run_session_list(client, args, json_mode, color).await,
        SessionCommand::Get(args) => run_session_get(client, &args, json_mode, color).await,
        SessionCommand::Update(args) => run_session_update(client, args, json_mode, color).await,
        SessionCommand::Close(args) => run_session_close(client, args, json_mode, color).await,
        SessionCommand::SendData(args) => {
            run_session_send_data(client, args, json_mode, color).await
        }
    }
}

async fn run_session_open(
    client: &OMachineClient,
    args: SessionOpenArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let kind = RealtimeSessionKind::parse(&args.kind)?;
    let if_exists = parse_if_exists(&args.if_exists)?;
    let initial_floor = args
        .initial_floor
        .as_deref()
        .map(parse_initial_floor)
        .transpose()?;
    let join_role = args
        .role
        .as_deref()
        .map(RealtimeJoinRole::parse)
        .transpose()?;
    let metadata = args.metadata.as_deref().map(parse_json_value).transpose()?;
    let agents = args
        .agents
        .into_iter()
        .map(|agent_name| RealtimeAgentDispatchSpec {
            agent_name,
            metadata: None,
        })
        .collect();

    let req = RealtimeSessionOpenRequest {
        kind,
        title: args.title,
        resource_key: args.resource_key,
        if_exists,
        tracks: Vec::new(),
        metadata,
        initial_floor,
        empty_timeout_secs: args.empty_timeout_secs,
        departure_timeout_secs: args.departure_timeout_secs,
        max_duration_secs: args.max_duration_secs,
        max_participants: args.max_participants,
        min_playout_delay_ms: None,
        max_playout_delay_ms: None,
        close_when_owner_leaves: args.close_when_owner_leaves,
        agents,
        join: !args.no_join,
        join_role,
        display_name: args.display_name,
        allowed_sources: Vec::new(),
        attributes: BTreeMap::new(),
    };
    let resp = client
        .realtime_session_open(&req)
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_session_open(&resp, args.show_token, color, terminal_width())
    );
    Ok(())
}

async fn run_session_join(
    client: &OMachineClient,
    args: SessionJoinArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let role = RealtimeJoinRole::parse(&args.role)?;
    let allowed_sources = args
        .allowed_sources
        .iter()
        .map(|s| RealtimePublishSource::parse(s))
        .collect::<Result<Vec<_>>>()?;
    let attributes = parse_kv_pairs(&args.attributes)?;
    let offer = client
        .realtime_session_join(&RealtimeSessionJoinRequest {
            session_id: args.session_id,
            role,
            display_name: args.display_name,
            allowed_sources,
            ttl_secs: args.ttl_secs,
            attributes,
            hidden: args.hidden,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&offer);
    }
    println!(
        "{}",
        ui::render_join_offer(&offer, args.show_token, color, terminal_width())
    );
    Ok(())
}

async fn run_session_refresh_token(
    client: &OMachineClient,
    args: SessionRefreshTokenArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let offer = client
        .realtime_session_refresh_token(&RealtimeSessionRefreshTokenRequest {
            session_id: args.session_id,
            participant_identity: args.participant_identity,
            ttl_secs: args.ttl_secs,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&offer);
    }
    println!(
        "{}",
        ui::render_join_offer(&offer, args.show_token, color, terminal_width())
    );
    Ok(())
}

async fn run_session_list(
    client: &OMachineClient,
    args: SessionListArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let kind = args
        .kind
        .as_deref()
        .map(RealtimeSessionKind::parse)
        .transpose()?;
    let owner = args
        .owner
        .as_deref()
        .map(|s| {
            SourceId::new(s).map_err(|err| {
                RealtimeError::InvalidArgument(format!("invalid owner source_id '{s}': {err}"))
            })
        })
        .transpose()?;
    let status = args
        .status
        .as_deref()
        .map(parse_session_status)
        .transpose()?;
    let resp = client
        .realtime_session_list(&RealtimeSessionListRequest {
            kind,
            owner,
            resource_key: args.resource_key,
            status,
            include_closed: args.include_closed,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_session_list(&resp, color, terminal_width())
    );
    Ok(())
}

async fn run_session_update(
    client: &OMachineClient,
    args: SessionUpdateArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let metadata = args.metadata.as_deref().map(parse_json_value).transpose()?;
    let resp = client
        .realtime_session_update(&RealtimeSessionUpdateRequest {
            session_id: args.session_id,
            title: args.title,
            tracks: None,
            metadata,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_session_update(&resp, color, terminal_width())
    );
    Ok(())
}

async fn run_session_close(
    client: &OMachineClient,
    args: SessionCloseArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = client
        .realtime_session_close(&RealtimeSessionCloseRequest {
            session_id: args.session_id,
            reason: args.reason,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_session_close(&resp, color, terminal_width())
    );
    Ok(())
}

async fn run_session_send_data(
    client: &OMachineClient,
    args: SessionSendDataArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let delivery = parse_delivery(&args.delivery)?;
    let topic = args.topic.unwrap_or_else(|| match delivery {
        RealtimeDataDelivery::Reliable => TOPIC_CONTROL_RELIABLE.to_owned(),
        RealtimeDataDelivery::Lossy => TOPIC_REALTIME_LOSSY.to_owned(),
    });
    let payload = parse_json_value(&args.payload)?;
    let resp = client
        .realtime_session_send_data(&RealtimeSessionSendDataRequest {
            session_id: args.session_id,
            delivery,
            topic,
            payload,
            destination_identities: args.destinations,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_send_data(&resp, color, terminal_width()));
    Ok(())
}

async fn run_session_get(
    client: &OMachineClient,
    args: &SessionGetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = client
        .realtime_session_get(&RealtimeSessionGetRequest {
            session_id: args.session_id.clone(),
            include_live: args.live,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!("{}", ui::render_session_get(&resp, color, terminal_width()));
    Ok(())
}

async fn run_floor(
    client: &OMachineClient,
    action: FloorCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        FloorCommand::Acquire {
            session_id,
            participant_identity,
            lease_secs,
            force,
        } => {
            let resp = client
                .realtime_floor_acquire(&RealtimeFloorAcquireRequest {
                    session_id,
                    participant_identity,
                    lease_secs,
                    force,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "{}",
                ui::render_floor("Floor Acquired", &resp, color, terminal_width())
            );
            Ok(())
        }
        FloorCommand::Renew {
            session_id,
            epoch,
            lease_secs,
        } => {
            let resp = client
                .realtime_floor_renew(&RealtimeFloorRenewRequest {
                    session_id,
                    lease_epoch: epoch,
                    lease_secs,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "{}",
                ui::render_floor("Floor Renewed", &resp, color, terminal_width())
            );
            Ok(())
        }
        FloorCommand::Release { session_id, epoch } => {
            let resp = client
                .realtime_floor_release(&RealtimeFloorReleaseRequest {
                    session_id,
                    lease_epoch: epoch,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "{}",
                ui::render_floor("Floor Released", &resp, color, terminal_width())
            );
            Ok(())
        }
    }
}

async fn run_participant(
    client: &OMachineClient,
    action: ParticipantCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        ParticipantCommand::Kick {
            session_id,
            identity,
            source,
            reason,
        } => {
            let source_id = source
                .as_deref()
                .map(|s| {
                    SourceId::new(s).map_err(|err| {
                        RealtimeError::InvalidArgument(format!("invalid source_id '{s}': {err}"))
                    })
                })
                .transpose()?;
            let resp = client
                .realtime_participant_kick(&RealtimeParticipantKickRequest {
                    session_id,
                    participant_identity: identity,
                    source_id,
                    reason,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!("{}", ui::render_kick(&resp, color, terminal_width()));
            Ok(())
        }
    }
}

async fn run_track(
    client: &OMachineClient,
    action: TrackCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        TrackCommand::Mute {
            session_id,
            participant_identity,
            track_sid,
            unmute,
        } => {
            let resp = client
                .realtime_track_mute(&RealtimeTrackMuteRequest {
                    session_id,
                    participant_identity,
                    track_sid,
                    muted: !unmute,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!("{}", ui::render_track_mute(&resp, color, terminal_width()));
            Ok(())
        }
    }
}

async fn run_dispatch(
    client: &OMachineClient,
    action: DispatchCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        DispatchCommand::Create {
            session_id,
            agent_name,
            metadata,
        } => {
            let resp = client
                .realtime_dispatch_create(&RealtimeDispatchCreateRequest {
                    session_id,
                    agent_name,
                    metadata,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "{}",
                ui::render_dispatch_create(&resp, color, terminal_width())
            );
            Ok(())
        }
        DispatchCommand::List { session_id } => {
            let resp = client
                .realtime_dispatch_list(&RealtimeDispatchListRequest { session_id })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "{}",
                ui::render_dispatch_list(&resp, color, terminal_width())
            );
            Ok(())
        }
        DispatchCommand::Delete {
            session_id,
            dispatch_id,
        } => {
            let resp = client
                .realtime_dispatch_delete(&RealtimeDispatchDeleteRequest {
                    session_id,
                    dispatch_id,
                })
                .await
                .map_err(map_gateway_err)?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "{}",
                ui::render_dispatch_delete(&resp, color, terminal_width())
            );
            Ok(())
        }
    }
}

fn parse_if_exists(raw: &str) -> Result<RealtimeIfExistsPolicy> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "reuse" => Ok(RealtimeIfExistsPolicy::Reuse),
        "error" => Ok(RealtimeIfExistsPolicy::Error),
        other => Err(RealtimeError::InvalidArgument(format!(
            "invalid if_exists policy '{other}' (expected reuse or error)"
        ))),
    }
}

fn parse_initial_floor(raw: &str) -> Result<RealtimeFloorState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "released" => Ok(RealtimeFloorState::Released),
        "agent_owned" => Ok(RealtimeFloorState::AgentOwned),
        other => Err(RealtimeError::InvalidArgument(format!(
            "invalid initial_floor '{other}' (expected released or agent_owned)"
        ))),
    }
}

fn parse_session_status(raw: &str) -> Result<RealtimeSessionStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active" => Ok(RealtimeSessionStatus::Active),
        "draining" => Ok(RealtimeSessionStatus::Draining),
        "closed" => Ok(RealtimeSessionStatus::Closed),
        other => Err(RealtimeError::InvalidArgument(format!(
            "invalid session status '{other}' (expected active, draining, or closed)"
        ))),
    }
}

fn parse_delivery(raw: &str) -> Result<RealtimeDataDelivery> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "reliable" => Ok(RealtimeDataDelivery::Reliable),
        "lossy" => Ok(RealtimeDataDelivery::Lossy),
        other => Err(RealtimeError::InvalidArgument(format!(
            "invalid delivery '{other}' (expected reliable or lossy)"
        ))),
    }
}

fn parse_json_value(raw: &str) -> Result<Value> {
    serde_json::from_str(raw)
        .map_err(|err| RealtimeError::InvalidArgument(format!("invalid JSON argument: {err}")))
}

fn parse_kv_pairs(pairs: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for pair in pairs {
        let Some((k, v)) = pair.split_once('=') else {
            return Err(RealtimeError::InvalidArgument(format!(
                "invalid attribute '{pair}' (expected key=value)"
            )));
        };
        map.insert(k.trim().to_owned(), v.to_owned());
    }
    Ok(map)
}

fn map_gateway_err(err: GatewayError) -> RealtimeError {
    match err {
        GatewayError::Control { code, message, .. } => match code.as_str() {
            "invalid_argument" => RealtimeError::InvalidArgument(message),
            "not_configured" => RealtimeError::NotConfigured(message),
            "unauthorized" => RealtimeError::Unauthorized(message),
            "not_found" => RealtimeError::NotFound(message),
            "conflict" => RealtimeError::Conflict(message),
            "provider_error" => RealtimeError::Provider(message),
            "cancelled" => RealtimeError::Cancelled(message),
            _ => RealtimeError::Transport(format!("{message} ({code})")),
        },
        GatewayError::Unauthorized(msg) | GatewayError::Forbidden(msg) => {
            RealtimeError::Unauthorized(msg)
        }
        GatewayError::InvalidArgument(msg) => RealtimeError::InvalidArgument(msg),
        GatewayError::NotFound(msg) => RealtimeError::NotFound(msg),
        other => RealtimeError::Transport(other.to_string()),
    }
}

fn emit_json<T: Serialize>(value: &T) -> Result<()> {
    print_json(value).map_err(|err| RealtimeError::Transport(format!("write JSON output: {err}")))
}
