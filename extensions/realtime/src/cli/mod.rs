// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Companion CLI (`om-realtime`) automatically dispatched by `om realtime ...`.

pub mod ui;

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use host::theme::{ColorMode, muted, print_json, terminal_width, warning_badge};
use proto::signal::{Signal, SignalFilter};
use proto::wire::SignalServerFrame;
use proto::{SourceId, Value};
use sdk::cli::ExtensionCliTarget;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;

use crate::client::RealtimeControlHandle;
use crate::contract::{
    REALTIME_CONTROL_NAMESPACE, RealtimeAgentDispatchSpec, RealtimeDataDelivery,
    RealtimeDispatchCreateRequest, RealtimeDispatchDeleteRequest, RealtimeDispatchListRequest,
    RealtimeError, RealtimeFloorAcquireRequest, RealtimeFloorReleaseRequest,
    RealtimeFloorRenewRequest, RealtimeFloorState, RealtimeIfExistsPolicy, RealtimeJoinRole,
    RealtimeParticipantKickRequest, RealtimePublishSource, RealtimeSessionCloseRequest,
    RealtimeSessionGetRequest, RealtimeSessionJoinRequest, RealtimeSessionKind,
    RealtimeSessionLeaveRequest, RealtimeSessionListRequest, RealtimeSessionOpenRequest,
    RealtimeSessionRefreshTokenRequest, RealtimeSessionSendDataRequest, RealtimeSessionStatus,
    RealtimeSessionUpdateRequest, RealtimeTrackMuteRequest, RealtimeTrackPriority,
    RealtimeTrackSpec, Result, TOPIC_CONTROL_RELIABLE, TOPIC_REALTIME_LOSSY,
};
use crate::env::{detect_cli_color_mode, is_json_env_set};

const MAX_WATCH_RECENT_EVENTS: usize = 5;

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
    /// Target realtime Control Plane namespace (defaults to injected `OMACHINE_EXT_ID` or `"realtime"`).
    #[arg(long, global = true)]
    pub namespace: Option<String>,
    /// Realtime operation to execute.
    #[command(subcommand)]
    pub command: RealtimeCommand,
}

/// Supported top-level commands under `om realtime`.
#[derive(Debug, Subcommand)]
pub enum RealtimeCommand {
    /// Show SFU provider health, config revision, active/draining session counts, and reconciler status.
    Status,
    /// Probe SFU connectivity, check host-to-SFU clock skew, and print self-hosted deployment checklist.
    Doctor,
    /// Open a short-lived demo room, mint a `JoinOffer`, and print clickable `LiveKit` Meet & Connection Test URLs.
    Demo(DemoArgs),
    /// Watch active realtime sessions with live `WS /v1/signal` event triggers and periodic fallback refresh.
    Watch(WatchArgs),
    /// Stream live `realtime.*` custom signals over `WS /v1/signal` (NDJSON under `--json`).
    Events(EventsArgs),
    /// Inspect one session record together with live SFU participants, tracks, and active agent dispatches.
    Inspect(InspectArgs),
    /// Manage real-time SFU sessions (`open`, `join`, `leave`, `refresh-token`, `list`, `get`, `update`, `close`, `send-data`).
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
    /// Stream live events for the demo session until Ctrl-C, then automatically close the room.
    #[arg(long, default_value_t = false)]
    pub wait: bool,
}

/// Arguments for `om realtime watch`.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Fallback refresh cadence in seconds (minimum `1`).
    #[arg(long, default_value_t = 2)]
    pub interval_secs: u64,
    /// Optional finite refresh count (runs until Ctrl-C when omitted).
    #[arg(long)]
    pub iterations: Option<usize>,
    /// Optional session kind filter (`voice`, `browser`, `device`, `robot`, `custom`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Optional owner `SourceId` filter.
    #[arg(long)]
    pub owner: Option<String>,
    /// Optional `resource_key` filter.
    #[arg(long)]
    pub resource_key: Option<String>,
    /// Include closed historical sessions in the table.
    #[arg(long, default_value_t = false)]
    pub include_closed: bool,
    /// Maximum sessions displayed per refresh (`1..=200`).
    #[arg(long)]
    pub limit: Option<usize>,
    /// Disable `WS /v1/signal` event-driven refreshes and use timer polling only.
    #[arg(long, default_value_t = false)]
    pub poll_only: bool,
}

/// Arguments for `om realtime events`.
#[derive(Debug, Args)]
pub struct EventsArgs {
    /// Restrict output to events targeting one `session_id`.
    #[arg(long)]
    pub session: Option<String>,
    /// Restrict output to one session kind (`voice`, `browser`, `device`, `robot`, `custom`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Exit cleanly after receiving at most `N` matching events (useful for scripts/CI).
    #[arg(long)]
    pub limit: Option<usize>,
}

/// Arguments for `om realtime inspect`.
#[derive(Debug, Args)]
pub struct InspectArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Skip querying live SFU participants, tracks, and agent dispatches (inspect stored record only).
    #[arg(long = "no-live", default_value_t = false)]
    pub no_live: bool,
}

/// Subcommands under `om realtime session`.
#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Explicitly create (or idempotently reuse via `--resource-key`) a real-time SFU session.
    Open(Box<SessionOpenArgs>),
    /// Join an active session with a unique multi-window composite identity.
    Join(SessionJoinArgs),
    /// Gracefully leave a session, releasing any held Floor Control lease automatically.
    Leave(SessionLeaveArgs),
    /// Re-mint a short-lived JWT in place for an existing `participant_identity`.
    RefreshToken(SessionRefreshTokenArgs),
    /// List real-time sessions matching optional filters with cursor pagination.
    List(SessionListArgs),
    /// Inspect one session record with optional `--live` SFU snapshot.
    Get(SessionGetArgs),
    /// Update low-frequency session title, track declarations, or application metadata.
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
    /// Optional caller-scoped idempotency binding key (e.g. `tab:42`, `body:arm_01`).
    #[arg(long)]
    pub resource_key: Option<String>,
    /// Conflict policy when `resource_key` already exists (`reuse` or `error`).
    #[arg(long, default_value = "reuse")]
    pub if_exists: String,
    /// Declared track descriptor(s) (`<role>[:<priority>[:<codec_hint>]]`, repeatable).
    #[arg(long = "track")]
    pub tracks: Vec<String>,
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
    /// Optional minimum subscriber playout delay in milliseconds.
    #[arg(long)]
    pub min_playout_delay_ms: Option<u32>,
    /// Optional maximum subscriber playout delay in milliseconds.
    #[arg(long)]
    pub max_playout_delay_ms: Option<u32>,
    /// Close automatically when the owning producer leaves the SFU.
    #[arg(long, default_value_t = false)]
    pub close_when_owner_leaves: bool,
    /// Optional `livekit-agents` worker spec (`<agent_name>` or `<agent_name>=<metadata>`, repeatable).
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
    /// Optional publish source allowlist for the initial join (repeatable).
    #[arg(long = "allow-source")]
    pub allowed_sources: Vec<String>,
    /// Custom non-reserved participant attributes in `key=value` format for the initial join (repeatable).
    #[arg(long = "attr")]
    pub attributes: Vec<String>,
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

/// Arguments for `om realtime session leave`.
#[derive(Debug, Args)]
pub struct SessionLeaveArgs {
    /// Target session identifier.
    pub session_id: String,
    /// Composite participant identity (`<source_id>#<join_id>`) leaving the session.
    pub participant_identity: String,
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
    /// Maximum sessions to return per page (`1..=200`, default `50`).
    #[arg(long)]
    pub limit: Option<usize>,
    /// Opaque keyset pagination cursor returned by a previous `session list` call.
    #[arg(long)]
    pub cursor: Option<String>,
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
    /// Replacement declared track descriptor(s) (`<role>[:<priority>[:<codec_hint>]]`, repeatable).
    #[arg(long = "track", conflicts_with = "clear_tracks")]
    pub tracks: Vec<String>,
    /// Explicitly clear all declared tracks on the session.
    #[arg(long, default_value_t = false, conflicts_with = "tracks")]
    pub clear_tracks: bool,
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
    /// Mute (or `--unmute`) a participant's published SFU track without kicking.
    Mute {
        /// Target session identifier.
        session_id: String,
        /// Composite `participant_identity`.
        participant_identity: String,
        /// SFU track SID (from `om realtime inspect <session_id>`).
        track_sid: String,
        /// Unmute instead of muting.
        #[arg(long, default_value_t = false)]
        unmute: bool,
    },
}

/// Subcommands under `om realtime dispatch`.
#[derive(Debug, Subcommand)]
pub enum DispatchCommand {
    /// Dispatch an external `livekit-agents` worker into a session room.
    Create {
        /// Target session identifier.
        session_id: String,
        /// Registered `livekit-agents` worker name.
        agent_name: String,
        /// Optional initialization metadata string passed to the agent worker.
        #[arg(long)]
        metadata: Option<String>,
    },
    /// List active `livekit-agents` dispatches on a session room.
    List {
        /// Target session identifier.
        session_id: String,
    },
    /// Delete an active `livekit-agents` dispatch from a session room.
    Delete {
        /// Target session identifier.
        session_id: String,
        /// Dispatch ID returned by `dispatch create` / `list`.
        dispatch_id: String,
    },
}

/// Executes a parsed [`RealtimeCli`] invocation.
pub async fn dispatch(cli: RealtimeCli) -> Result<()> {
    let json_mode = cli.target.json || is_json_env_set();
    let color = if json_mode {
        ColorMode::Plain
    } else {
        detect_cli_color_mode()
    };
    let client = cli
        .target
        .build_client()
        .map_err(RealtimeError::Transport)?;
    let namespace = cli
        .target
        .resolve_control_namespace(cli.namespace.as_deref(), REALTIME_CONTROL_NAMESPACE);
    let handle = RealtimeControlHandle::new(&client, namespace).map_err(map_gateway_err)?;

    match cli.command {
        RealtimeCommand::Status => run_status(&handle, json_mode, color).await,
        RealtimeCommand::Doctor => run_doctor(&handle, json_mode, color).await,
        RealtimeCommand::Demo(args) => run_demo(&client, &handle, &args, json_mode, color).await,
        RealtimeCommand::Watch(args) => run_watch(&client, &handle, &args, json_mode, color).await,
        RealtimeCommand::Events(args) => {
            run_events(&client, handle.namespace(), &args, json_mode, color).await
        }
        RealtimeCommand::Inspect(args) => run_inspect(&handle, &args, json_mode, color).await,
        RealtimeCommand::Session { action } => run_session(&handle, action, json_mode, color).await,
        RealtimeCommand::Floor { action } => run_floor(&handle, action, json_mode, color).await,
        RealtimeCommand::Participant { action } => {
            run_participant(&handle, action, json_mode, color).await
        }
        RealtimeCommand::Track { action } => run_track(&handle, action, json_mode, color).await,
        RealtimeCommand::Dispatch { action } => {
            run_dispatch(&handle, action, json_mode, color).await
        }
    }
}

async fn run_status(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let report = handle.status().await.map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&report);
    }
    println!("{}", ui::render_status(&report, color, terminal_width()));
    Ok(())
}

async fn run_doctor(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let report = handle.test_config().await.map_err(map_gateway_err)?;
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
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
    let resp = handle.session_open(&req).await.map_err(map_gateway_err)?;
    if json_mode {
        if args.wait {
            emit_json_line(&resp)?;
        } else {
            emit_json(&resp)?;
        }
    } else {
        println!(
            "{}",
            ui::render_demo(&resp, args.show_token, color, terminal_width())
        );
    }
    if !args.wait {
        return Ok(());
    }

    let session_id = resp.session.session_id.clone();
    if !json_mode {
        println!(
            "\n{}",
            muted(
                "Watching live events for demo session (press Ctrl-C to close room and exit)...",
                color,
            )
        );
    }

    if watch_demo_signals(client, handle.namespace(), &session_id, json_mode, color).await? {
        return Ok(());
    }

    let close_resp = handle
        .session_close(&RealtimeSessionCloseRequest {
            session_id,
            reason: Some("demo ended via Ctrl-C".to_owned()),
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        emit_json_line(&close_resp)?;
    } else {
        println!(
            "\n{}",
            ui::render_session_close(&close_resp, color, terminal_width())
        );
    }
    Ok(())
}

/// Streams demo session signals until either the session closes remotely (returns `Ok(true)`) or
/// the operator presses Ctrl-C (returns `Ok(false)`).
async fn watch_demo_signals(
    client: &OMachineClient,
    namespace: &str,
    session_id: &str,
    json_mode: bool,
    color: ColorMode,
) -> Result<bool> {
    let filter = SignalFilter::custom([format!("{namespace}.*")]);
    let Ok(mut stream) = client.connect_signals(filter).await else {
        let _ = tokio::signal::ctrl_c().await;
        return Ok(false);
    };

    let mut stream_dropped = false;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                stream.close().await;
                break;
            }
            maybe_frame = stream.recv() => {
                match maybe_frame {
                    Some(Ok(SignalServerFrame::Signal { signal: Signal::Custom(custom) })) => {
                        if custom.payload.get("session_id").and_then(Value::as_str) != Some(session_id) {
                            continue;
                        }
                        if json_mode {
                            emit_json_line(&custom)?;
                        } else {
                            println!(
                                "{}",
                                ui::render_signal_event_line(custom.ts_ms, &custom.name, &custom.payload, color)
                            );
                        }
                        if custom.name.ends_with(".session.closed") {
                            stream.close().await;
                            return Ok(true);
                        }
                    }
                    Some(Ok(SignalServerFrame::Lagged { channel, skipped })) => {
                        if !json_mode {
                            eprintln!(
                                "{} lagged on signal channel '{channel}' (skipped {skipped} events)",
                                warning_badge("LAGGED", color)
                            );
                        }
                    }
                    Some(Ok(_)) => {}
                    None | Some(Err(_)) => {
                        stream_dropped = true;
                        break;
                    }
                }
            }
        }
    }
    if stream_dropped {
        if !json_mode {
            eprintln!(
                "{} signal stream disconnected; keeping demo room open until Ctrl-C...",
                warning_badge("DISCONNECTED", color)
            );
        }
        let _ = tokio::signal::ctrl_c().await;
    }
    Ok(false)
}

async fn run_events(
    client: &OMachineClient,
    namespace: &str,
    args: &EventsArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let kind_filter = args
        .kind
        .as_deref()
        .map(RealtimeSessionKind::parse)
        .transpose()?;
    let pattern = format!("{namespace}.*");
    let mut stream = client
        .connect_signals(SignalFilter::custom([pattern.clone()]))
        .await
        .map_err(map_gateway_err)?;

    if !json_mode {
        println!(
            "{}",
            muted(
                &format!("Subscribed to WS /v1/signal ({pattern}); press Ctrl-C to stop."),
                color,
            )
        );
    }
    if args.limit == Some(0) {
        stream.close().await;
        return Ok(());
    }

    let mut seen = 0usize;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                stream.close().await;
                break;
            }
            maybe_frame = stream.recv() => {
                let Some(frame_res) = maybe_frame else {
                    break;
                };
                match frame_res.map_err(map_gateway_err)? {
                    SignalServerFrame::Signal { signal: Signal::Custom(custom) } => {
                        if let Some(ref sid) = args.session
                            && custom.payload.get("session_id").and_then(Value::as_str) != Some(sid.as_str())
                        {
                            continue;
                        }
                        if let Some(kind) = kind_filter
                            && custom.payload.get("kind").and_then(Value::as_str) != Some(kind.as_str())
                        {
                            continue;
                        }
                        if json_mode {
                            emit_json_line(&custom)?;
                        } else {
                            println!(
                                "{}",
                                ui::render_signal_event_line(custom.ts_ms, &custom.name, &custom.payload, color)
                            );
                        }
                        seen += 1;
                        if let Some(limit) = args.limit
                            && seen >= limit
                        {
                            stream.close().await;
                            break;
                        }
                    }
                    SignalServerFrame::Lagged { channel, skipped } if !json_mode => {
                        eprintln!(
                            "{} lagged on signal channel '{channel}' (skipped {skipped} events)",
                            warning_badge("LAGGED", color)
                        );
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

async fn run_watch(
    client: &OMachineClient,
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    args: &WatchArgs,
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
    let interval = Duration::from_secs(args.interval_secs.max(1));

    let mut signal_stream = if args.poll_only {
        None
    } else {
        let filter = SignalFilter::custom([format!("{}.*", handle.namespace())]);
        client.connect_signals(filter).await.ok()
    };

    let mut recent_events: VecDeque<String> = VecDeque::with_capacity(MAX_WATCH_RECENT_EVENTS);
    let mut step = 0usize;

    loop {
        let status = handle.status().await.map_err(map_gateway_err)?;
        let sessions = handle
            .session_list(&RealtimeSessionListRequest {
                kind,
                owner: owner.clone(),
                resource_key: args.resource_key.clone(),
                status: None,
                include_closed: args.include_closed,
                limit: args.limit,
                cursor: None,
            })
            .await
            .map_err(map_gateway_err)?;

        if json_mode {
            emit_json_line(&serde_json::json!({
                "status": status,
                "sessions": sessions.sessions,
                "total": sessions.total,
                "has_more": sessions.has_more,
                "next_cursor": sessions.next_cursor,
            }))?;
        } else {
            if step > 0 {
                println!();
            }
            let events_slice: Vec<String> = recent_events.iter().cloned().collect();
            println!(
                "{}",
                ui::render_watch_snapshot(
                    &status,
                    &sessions,
                    &events_slice,
                    color,
                    terminal_width()
                )
            );
        }

        step += 1;
        if let Some(limit) = args.iterations
            && step >= limit
        {
            break;
        }

        if !wait_watch_tick(&mut signal_stream, interval, &mut recent_events, color).await {
            break;
        }
    }
    Ok(())
}

async fn wait_watch_tick(
    signal_stream: &mut Option<sdk::SignalConnection>,
    interval: Duration,
    recent_events: &mut VecDeque<String>,
    color: ColorMode,
) -> bool {
    if let Some(stream) = signal_stream.as_mut() {
        tokio::select! {
            () = tokio::time::sleep(interval) => true,
            _ = tokio::signal::ctrl_c() => {
                stream.close().await;
                false
            }
            maybe_frame = stream.recv() => {
                match maybe_frame {
                    Some(Ok(SignalServerFrame::Signal { signal: Signal::Custom(custom) })) => {
                        let line = ui::render_signal_event_line(
                            custom.ts_ms,
                            &custom.name,
                            &custom.payload,
                            color,
                        );
                        if recent_events.len() == MAX_WATCH_RECENT_EVENTS {
                            recent_events.pop_front();
                        }
                        recent_events.push_back(line);
                    }
                    None | Some(Err(_)) => {
                        *signal_stream = None;
                    }
                    _ => {}
                }
                true
            }
        }
    } else {
        tokio::select! {
            () = tokio::time::sleep(interval) => true,
            _ = tokio::signal::ctrl_c() => false,
        }
    }
}

async fn run_inspect(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    args: &InspectArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let include_live = !args.no_live;
    let resp = handle
        .session_get(&RealtimeSessionGetRequest {
            session_id: args.session_id.clone(),
            include_live,
        })
        .await
        .map_err(map_gateway_err)?;

    let dispatches = if include_live && resp.session.status != RealtimeSessionStatus::Closed {
        handle
            .dispatch_list(&RealtimeDispatchListRequest {
                session_id: args.session_id.clone(),
            })
            .await
            .ok()
            .map(|r| r.dispatches)
    } else {
        None
    };

    if json_mode {
        return emit_json(&serde_json::json!({
            "session": resp.session,
            "live_participants": resp.live_participants,
            "dispatches": dispatches,
        }));
    }
    println!(
        "{}",
        ui::render_session_inspect(&resp, dispatches.as_deref(), color, terminal_width())
    );
    Ok(())
}

async fn run_session(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    action: SessionCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        SessionCommand::Open(args) => run_session_open(handle, *args, json_mode, color).await,
        SessionCommand::Join(args) => run_session_join(handle, args, json_mode, color).await,
        SessionCommand::Leave(args) => run_session_leave(handle, args, json_mode, color).await,
        SessionCommand::RefreshToken(args) => {
            run_session_refresh_token(handle, args, json_mode, color).await
        }
        SessionCommand::List(args) => run_session_list(handle, args, json_mode, color).await,
        SessionCommand::Get(args) => run_session_get(handle, &args, json_mode, color).await,
        SessionCommand::Update(args) => run_session_update(handle, args, json_mode, color).await,
        SessionCommand::Close(args) => run_session_close(handle, args, json_mode, color).await,
        SessionCommand::SendData(args) => {
            run_session_send_data(handle, args, json_mode, color).await
        }
    }
}

async fn run_session_open(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
    let tracks = args
        .tracks
        .iter()
        .map(|raw| parse_track_spec(raw))
        .collect::<Result<Vec<_>>>()?;
    let allowed_sources = args
        .allowed_sources
        .iter()
        .map(|s| RealtimePublishSource::parse(s))
        .collect::<Result<Vec<_>>>()?;
    let attributes = parse_kv_pairs(&args.attributes)?;
    let metadata = args.metadata.as_deref().map(parse_json_value).transpose()?;
    let agents = args
        .agents
        .iter()
        .map(|raw| parse_agent_spec(raw))
        .collect::<Result<Vec<_>>>()?;

    let req = RealtimeSessionOpenRequest {
        kind,
        title: args.title,
        resource_key: args.resource_key,
        if_exists,
        tracks,
        metadata,
        initial_floor,
        empty_timeout_secs: args.empty_timeout_secs,
        departure_timeout_secs: args.departure_timeout_secs,
        max_duration_secs: args.max_duration_secs,
        max_participants: args.max_participants,
        min_playout_delay_ms: args.min_playout_delay_ms,
        max_playout_delay_ms: args.max_playout_delay_ms,
        close_when_owner_leaves: args.close_when_owner_leaves,
        agents,
        join: !args.no_join,
        join_role,
        display_name: args.display_name,
        allowed_sources,
        attributes,
    };
    let resp = handle.session_open(&req).await.map_err(map_gateway_err)?;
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
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
    let resp = handle
        .session_join(&RealtimeSessionJoinRequest {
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
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_join_offer(&resp, args.show_token, color, terminal_width())
    );
    Ok(())
}

async fn run_session_leave(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    args: SessionLeaveArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = handle
        .session_leave(&RealtimeSessionLeaveRequest {
            session_id: args.session_id,
            participant_identity: args.participant_identity,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_session_leave(&resp, color, terminal_width())
    );
    Ok(())
}

async fn run_session_refresh_token(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    args: SessionRefreshTokenArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = handle
        .session_refresh_token(&RealtimeSessionRefreshTokenRequest {
            session_id: args.session_id,
            participant_identity: args.participant_identity,
            ttl_secs: args.ttl_secs,
        })
        .await
        .map_err(map_gateway_err)?;
    if json_mode {
        return emit_json(&resp);
    }
    println!(
        "{}",
        ui::render_join_offer(&resp, args.show_token, color, terminal_width())
    );
    Ok(())
}

async fn run_session_list(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
    let resp = handle
        .session_list(&RealtimeSessionListRequest {
            kind,
            owner,
            resource_key: args.resource_key,
            status,
            include_closed: args.include_closed,
            limit: args.limit,
            cursor: args.cursor,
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

async fn run_session_get(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    args: &SessionGetArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = handle
        .session_get(&RealtimeSessionGetRequest {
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

async fn run_session_update(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    args: SessionUpdateArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let metadata = args.metadata.as_deref().map(parse_json_value).transpose()?;
    let tracks = if args.clear_tracks {
        Some(Vec::new())
    } else if !args.tracks.is_empty() {
        Some(
            args.tracks
                .iter()
                .map(|raw| parse_track_spec(raw))
                .collect::<Result<Vec<_>>>()?,
        )
    } else {
        None
    };
    let resp = handle
        .session_update(&RealtimeSessionUpdateRequest {
            session_id: args.session_id,
            title: args.title,
            tracks,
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
    handle: &RealtimeControlHandle<'_, OMachineClient>,
    args: SessionCloseArgs,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let resp = handle
        .session_close(&RealtimeSessionCloseRequest {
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
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
    let resp = handle
        .session_send_data(&RealtimeSessionSendDataRequest {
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

async fn run_floor(
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
            let resp = handle
                .floor_acquire(&RealtimeFloorAcquireRequest {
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
            let resp = handle
                .floor_renew(&RealtimeFloorRenewRequest {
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
            let resp = handle
                .floor_release(&RealtimeFloorReleaseRequest {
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
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
            let resp = handle
                .participant_kick(&RealtimeParticipantKickRequest {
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
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
            let resp = handle
                .track_mute(&RealtimeTrackMuteRequest {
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
    handle: &RealtimeControlHandle<'_, OMachineClient>,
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
            let resp = handle
                .dispatch_create(&RealtimeDispatchCreateRequest {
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
            let resp = handle
                .dispatch_list(&RealtimeDispatchListRequest { session_id })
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
            let resp = handle
                .dispatch_delete(&RealtimeDispatchDeleteRequest {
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

fn parse_track_spec(raw: &str) -> Result<RealtimeTrackSpec> {
    let mut parts = raw.splitn(3, ':');
    let role = parts.next().unwrap_or_default().trim();
    if role.is_empty() {
        return Err(RealtimeError::InvalidArgument(format!(
            "invalid track spec '{raw}' (expected <role>[:<priority>[:<codec_hint>]])"
        )));
    }
    let priority = match parts.next() {
        Some(p) if !p.trim().is_empty() => RealtimeTrackPriority::parse(p)?,
        _ => RealtimeTrackPriority::Normal,
    };
    let codec_hint = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(RealtimeTrackSpec {
        role: role.to_owned(),
        priority,
        codec_hint,
        dynacast: true,
    })
}

fn parse_agent_spec(raw: &str) -> Result<RealtimeAgentDispatchSpec> {
    let (name, metadata) = match raw.split_once('=') {
        Some((n, m)) => (n.trim(), Some(m.to_owned())),
        None => (raw.trim(), None),
    };
    if name.is_empty() {
        return Err(RealtimeError::InvalidArgument(format!(
            "invalid agent spec '{raw}' (expected <agent_name>[=<metadata>])"
        )));
    }
    Ok(RealtimeAgentDispatchSpec {
        agent_name: name.to_owned(),
        metadata,
    })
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

fn emit_json_line<T: Serialize>(value: &T) -> Result<()> {
    let line = serde_json::to_string(value)
        .map_err(|err| RealtimeError::Transport(format!("encode NDJSON event: {err}")))?;
    println!("{line}");
    Ok(())
}
