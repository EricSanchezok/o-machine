// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Active O-Machine server session orchestration (`OMachineClient`, `ResilientDataConnection`,
//! and `ResilientSignalConnection`) decoupled cleanly from any GUI framework.

use std::sync::Arc;
use std::time::Duration;

use proto::BlobId;
use proto::cancel::CancelToken;
use proto::control::{BlobDisposition, ControlListScope};
use proto::event::{EventKind, StreamFrame};
use proto::signal::{CustomSignal, RuntimeChangeKind, Signal, SignalFilter, SignalTopic};
use proto::store::BotStatus;
use proto::wire::{DataClientFrame, DataServerFrame, SignalServerFrame};
use sdk::{ClientConfig, DataEvent, OMachineClient, SignalStreamEvent};
use tokio::sync::{mpsc, watch};

use crate::contract::{AvatarCueKind, BotRunState, ConnectionState, HomieEvent, PetBubble};
use crate::error::Result;
use crate::runtime::blob::DEFAULT_PRESIGN_TTL_SECS;
use crate::runtime::chat::extract_bubble_preview;
use crate::runtime::{ForegroundActivity, SharedRuntime};
use crate::store::LoadedMachine;

/// Initial page size hydrated from `Timeline::Channel` upon connecting to a paired server.
const INITIAL_HISTORY_LIMIT: usize = 50;

/// Live handle to an active server session (clonable without holding `RuntimeState`).
#[derive(Clone)]
pub(crate) struct ActiveSession {
    pub(crate) generation: u64,
    pub(crate) machine_name: String,
    pub(crate) source_id: String,
    pub(crate) planes: proto::PlaneAccess,
    pub(crate) allow_insecure_http: bool,
    pub(crate) client: OMachineClient,
    pub(crate) blob_urls: super::SessionBlobUrls,
    pub(super) previews: Arc<super::blob::SessionPreviews>,
    pub(super) answers: Arc<om_ext_ui::client::AnswerSession>,
    pub(super) choice_scope: crate::store::AnswerScope,
    pub(crate) data_tx: mpsc::Sender<DataClientFrame>,
    pub(crate) cancel: CancelToken,
}

impl std::fmt::Debug for ActiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveSession")
            .field("generation", &self.generation)
            .field("machine_name", &self.machine_name)
            .field("source_id", &self.source_id)
            .field("planes", &self.planes)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish_non_exhaustive()
    }
}

/// Builds an authenticated [`OMachineClient`] from a persisted [`LoadedMachine`], wiring an
/// [`sdk::IdentityUpdateHook`] that persists verified endpoint and profile updates back into
/// `machines.toml`.
pub(crate) fn build_client_for_machine(
    shared: &Arc<SharedRuntime>,
    loaded: &LoadedMachine,
) -> Result<OMachineClient> {
    let mut cfg = ClientConfig::with_endpoints(
        loaded.profile.endpoints.clone(),
        loaded.token.as_str().to_owned(),
    );
    if loaded.profile.planes.control {
        cfg.presentation_formats = om_ext_ui::contract::formats();
    }
    cfg.expected_machine_id
        .clone_from(&loaded.profile.machine_id);
    cfg.allow_insecure_http = loaded.profile.allow_insecure_http;
    cfg.known_profile_version = loaded.profile.profile_version;

    let hook_shared = Arc::clone(shared);
    let hook_machine = loaded.name.clone();
    cfg.on_identity_updated = Some(Arc::new(move |signed, effective_endpoints| {
        if let Err(err) = hook_shared.store.update_machine_identity(
            &hook_machine,
            signed.profile.version,
            signed.profile.display_name.clone(),
            signed.profile.handle.clone(),
            effective_endpoints,
        ) {
            tracing::warn!(
                machine = %hook_machine,
                error = %err,
                "failed to persist verified server identity profile update"
            );
            return;
        }
        hook_shared.reload_machine_summaries_and_emit();
    }));

    Ok(OMachineClient::new(cfg)?)
}

/// Constructs Homie's canonical surgical Signal Bus subscription filter covering Bot lifecycle,
/// Foreground turns, runtime topology/extension changes, token revocation, and all custom
/// extension signals (`memory.*`, `scheduler.*`, `todo.*`, etc.).
pub(crate) fn homie_signal_filter() -> SignalFilter {
    SignalFilter::topics([
        SignalTopic::Bots,
        SignalTopic::Runtime,
        SignalTopic::Auth,
        SignalTopic::Custom,
    ])
    .with_custom_patterns(["*"])
}

/// Constructs an [`ActiveSession`] and its outbound Data Plane channel without spawning background
/// tasks yet, allowing [`crate::runtime::HomieRuntime::launch_session`] to publish initial state
/// before any network event can race in.
pub(crate) fn prepare_session(
    shared: &Arc<SharedRuntime>,
    loaded: &LoadedMachine,
    generation: u64,
) -> Result<(ActiveSession, mpsc::Receiver<DataClientFrame>)> {
    let client = build_client_for_machine(shared, loaded)?;
    let cancel = CancelToken::new();
    let (data_tx, data_rx) = mpsc::channel::<DataClientFrame>(128);

    Ok((
        ActiveSession {
            generation,
            machine_name: loaded.name.clone(),
            source_id: loaded.profile.source_id.as_str().to_owned(),
            planes: loaded.profile.planes,
            allow_insecure_http: loaded.profile.allow_insecure_http,
            client,
            blob_urls: super::SessionBlobUrls::default(),
            previews: Arc::default(),
            answers: Arc::default(),
            choice_scope: crate::store::AnswerScope::for_pairing(&loaded.name, &loaded.profile),
            data_tx,
            cancel,
        },
        data_rx,
    ))
}

/// Spawns resilient Data Plane and Signal Bus tasks for an already-installed [`ActiveSession`].
pub(crate) fn start_session_tasks(
    shared: &Arc<SharedRuntime>,
    session: &ActiveSession,
    initial_since_id: u64,
    data_rx: mpsc::Receiver<DataClientFrame>,
) {
    tokio::spawn(run_data_loop(
        Arc::clone(shared),
        session.clone(),
        initial_since_id,
        data_rx,
    ));

    tokio::spawn(run_signal_loop(
        Arc::clone(shared),
        session.client.clone(),
        session.source_id.clone(),
        session.generation,
        session.cancel.clone(),
    ));
}

async fn run_data_loop(
    shared: Arc<SharedRuntime>,
    session: ActiveSession,
    initial_since_id: u64,
    mut outbound_rx: mpsc::Receiver<DataClientFrame>,
) {
    let mut data_conn = session
        .client
        .connect_data_resilient("desktop", initial_since_id);
    let (cursor_tx, mut cursor_rx) = watch::channel(initial_since_id);
    // QUIC can switch between a relay and a direct path without a WebSocket reconnect.
    let mut path_poll = tokio::time::interval(Duration::from_secs(2));
    path_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut track_path = false;

    loop {
        tokio::select! {
            biased;
            () = session.cancel.cancelled() => {
                data_conn.close();
                break;
            }
            _ = path_poll.tick(), if track_path => {
                let transport = data_conn.transport().map(Into::into);
                let snapshot = {
                    let mut guard = shared.write_state();
                    if !shared.is_current_session(session.generation)
                        || guard.connection != ConnectionState::Connected
                        || guard.transport == transport
                    {
                        continue;
                    }
                    guard.transport = transport;
                    guard.machine_snapshot()
                };
                shared.emit(HomieEvent::MachineChanged(snapshot));
            }
            Ok(()) = cursor_rx.changed() => {
                let hydrated_id = *cursor_rx.borrow_and_update();
                data_conn.advance_last_seen_event_id(hydrated_id);
            }
            maybe_out = outbound_rx.recv() => {
                let Some(frame) = maybe_out else {
                    data_conn.close();
                    break;
                };
                if let Err(err) = data_conn.send_frame(frame).await {
                    tracing::warn!(error = %err, "failed to enqueue outbound DataClientFrame");
                }
            }
            maybe_event = data_conn.recv() => {
                let Some(event) = maybe_event else {
                    break;
                };
                if !shared.is_current_session(session.generation) {
                    break;
                }
                match event {
                    DataEvent::Connected { reconnected } => {
                        let path = data_conn.transport();
                        track_path = !matches!(
                            path,
                            Some(sdk::ConnectionTransport::DirectHttp | sdk::ConnectionTransport::DirectHttps)
                        );
                        handle_data_connected(&shared, &session, &cursor_tx, reconnected, path);
                    }
                    DataEvent::Frame(frame) => {
                        handle_data_frame(&shared, &session.client, session.generation, &session.cancel, frame);
                    }
                    DataEvent::Disconnected { error, will_retry } => {
                        track_path = false;
                        handle_data_disconnected(&shared, &session, Some(error), will_retry);
                    }
                    DataEvent::Closed => {
                        handle_data_disconnected(&shared, &session, None, false);
                        break;
                    }
                }
            }
        }
    }
}

fn handle_data_connected(
    shared: &Arc<SharedRuntime>,
    session: &ActiveSession,
    cursor_tx: &watch::Sender<u64>,
    reconnected: bool,
    live_transport: Option<sdk::ConnectionTransport>,
) {
    tracing::info!(
        reconnected,
        source_id = %session.source_id,
        transport = ?live_transport,
        "oms data plane connected"
    );
    let (machine_snap, avatar_snap) = {
        let mut guard = shared.write_state();
        if !shared.is_current_session(session.generation) {
            return;
        }
        guard.connection = ConnectionState::Connected;
        guard.transport = live_transport.map(Into::into);
        guard.last_machine_error = None;
        if reconnected {
            shared.record_cue(&mut guard, AvatarCueKind::Reconnected);
        }
        (guard.machine_snapshot(), guard.avatar_intent())
    };
    shared.emit(HomieEvent::MachineChanged(machine_snap));
    shared.emit(HomieEvent::AvatarChanged(avatar_snap));

    spawn_initial_hydration(
        Arc::clone(shared),
        session.client.clone(),
        session.source_id.clone(),
        session.generation,
        reconnected,
        cursor_tx.clone(),
        session.cancel.clone(),
    );
}

fn handle_data_disconnected(
    shared: &SharedRuntime,
    session: &ActiveSession,
    error: Option<String>,
    will_retry: bool,
) {
    let (machine_snap, chat_snap, avatar_snap) = {
        let mut guard = shared.write_state();
        if !shared.is_current_session(session.generation) || session.cancel.is_cancelled() {
            return;
        }
        guard.connection = if will_retry {
            ConnectionState::Reconnecting
        } else {
            ConnectionState::Offline
        };
        guard.transport = None;
        guard.chat.clear_stream();
        if let Some(error) = error {
            tracing::warn!(%error, will_retry, source_id = %session.source_id, "oms data plane disconnected");
            guard.last_machine_error = Some(error);
            shared.record_cue(&mut guard, AvatarCueKind::Error);
        }
        (
            guard.machine_snapshot(),
            guard.chat.snapshot(),
            guard.avatar_intent(),
        )
    };
    shared.emit(HomieEvent::MachineChanged(machine_snap));
    shared.emit(HomieEvent::ChatChanged(chat_snap));
    shared.emit(HomieEvent::AvatarChanged(avatar_snap));
}

fn handle_data_frame(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    generation: u64,
    cancel: &CancelToken,
    frame: DataServerFrame,
) {
    match frame {
        DataServerFrame::Ack {
            idempotency_key,
            event_id,
        } => {
            tracing::info!(event_id, "oms data ack received");
            let (chat_snap, avatar_snap) = {
                let mut guard = shared.write_state();
                let prev_chat_activity = guard.chat.chat_activity();
                guard.chat.apply_ack(&idempotency_key, event_id);
                let avatar = (guard.chat.chat_activity() != prev_chat_activity)
                    .then(|| guard.avatar_intent());
                (guard.chat.snapshot(), avatar)
            };
            shared.emit(HomieEvent::ChatChanged(chat_snap));
            if let Some(avatar) = avatar_snap {
                shared.emit(HomieEvent::AvatarChanged(avatar));
            }
        }
        DataServerFrame::Sync { events, .. } => {
            // `DataServerFrame::Sync.has_more` tracks forward catch-up pagination from `since_id`,
            // NEVER backward history pagination before `oldest_event_id`. Pass `None` so reconnects
            // never wipe `ChatState.has_more_history`.
            let (chat_snap, avatar_snap, uncached_blobs) = {
                let mut guard = shared.write_state();
                let prev_chat_activity = guard.chat.chat_activity();
                let uncached = guard.chat.ingest_events(&events, None);
                let avatar = (guard.chat.chat_activity() != prev_chat_activity)
                    .then(|| guard.avatar_intent());
                (guard.chat.snapshot(), avatar, uncached)
            };
            shared.emit(HomieEvent::ChatChanged(chat_snap));
            if let Some(avatar) = avatar_snap {
                shared.emit(HomieEvent::AvatarChanged(avatar));
            }
            spawn_blob_hydration(
                Arc::clone(shared),
                client.clone(),
                generation,
                uncached_blobs,
                cancel.clone(),
            );
        }
        DataServerFrame::Stream { turn_id, frame } => {
            handle_stream_frame(shared, turn_id, &frame);
        }
        DataServerFrame::Event { event } => {
            handle_live_channel_event(shared, client, generation, cancel, &event);
        }
    }
}

fn handle_live_channel_event(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    generation: u64,
    cancel: &CancelToken,
    event: &proto::event::Event,
) {
    let is_assistant = matches!(event.kind, EventKind::Assistant(_));
    let is_user = matches!(event.kind, EventKind::User { .. });
    let bubble_preview = if is_assistant {
        extract_bubble_preview(event)
    } else {
        None
    };
    let (chat_snap, avatar_snap, uncached_blobs, dnd, bubble_shown) = {
        let mut guard = shared.write_state();
        let reply_preview = if is_assistant {
            guard.chat.non_adjacent_reply_preview(event)
        } else {
            None
        };
        let prev_chat_activity = guard.chat.chat_activity();
        let uncached = guard.chat.ingest_live_event(event);
        let dnd = guard.preferences.dnd;
        let suppressed = guard.bubble_suppressed;
        let avatar = if is_assistant {
            if !suppressed {
                if !dnd && let Some((text, truncated)) = bubble_preview {
                    let seq = shared.next_bubble_id();
                    guard.push_bubble(PetBubble {
                        id: seq,
                        text,
                        truncated,
                        reply_preview,
                    });
                } else {
                    guard.unread_count = guard.unread_count.saturating_add(1);
                }
            }
            Some(guard.avatar_intent())
        } else if guard.chat.chat_activity() != prev_chat_activity {
            Some(guard.avatar_intent())
        } else {
            None
        };
        let bubble_shown = !guard.bubbles.is_empty();
        (guard.chat.snapshot(), avatar, uncached, dnd, bubble_shown)
    };
    tracing::info!(
        event_id = event.id,
        is_assistant,
        is_user,
        dnd,
        bubble_shown,
        "oms channel event received"
    );
    shared.emit(HomieEvent::ChatChanged(chat_snap));
    if let Some(avatar) = avatar_snap {
        shared.emit(HomieEvent::AvatarChanged(avatar));
    }
    spawn_blob_hydration(
        Arc::clone(shared),
        client.clone(),
        generation,
        uncached_blobs,
        cancel.clone(),
    );
}

fn handle_stream_frame(shared: &Arc<SharedRuntime>, turn_id: u64, frame: &StreamFrame) {
    let stream_error = match frame {
        StreamFrame::Error { code, message, .. } => {
            tracing::warn!(%code, %message, turn_id, "foreground stream reported error");
            Some(message.clone())
        }
        StreamFrame::CapabilityCall { name, .. } => {
            tracing::info!(turn_id, capability = %name, "foreground stream capability call");
            None
        }
        StreamFrame::TrajectoryBound {
            triggers,
            base_version,
        } => {
            tracing::debug!(
                turn_id,
                trigger_count = triggers.len(),
                base_version,
                "foreground trajectory bound"
            );
            None
        }
        StreamFrame::TrajectoryCoalesced { into_turn_id } => {
            tracing::debug!(turn_id, into_turn_id, "foreground trajectory coalesced");
            None
        }
        StreamFrame::TrajectoryRebased {
            base_version,
            retry,
        } => {
            tracing::debug!(
                turn_id,
                base_version,
                retry,
                "foreground trajectory rebased"
            );
            None
        }
        StreamFrame::End { event_id } => {
            tracing::info!(turn_id, ?event_id, "foreground stream ended");
            None
        }
        StreamFrame::Reasoning { .. }
        | StreamFrame::Text { .. }
        | StreamFrame::CapabilityResult { .. } => None,
    };
    let (chat_snap, avatar_snap, started_turn) = {
        let mut guard = shared.write_state();
        let started_turn =
            guard.chat.is_new_turn(turn_id) && !matches!(frame, StreamFrame::End { .. });
        let clean_turn_end = matches!(frame, StreamFrame::End { event_id: Some(_) })
            && guard.chat.is_clean_active_turn(turn_id);
        let prev_activity = guard.chat.activity();
        let prev_chat_activity = guard.chat.chat_activity();
        let prev_capability = guard.chat.active_capability();
        let chat_changed = guard.chat.apply_stream_frame(turn_id, frame);
        let mut avatar_changed = guard.chat.activity() != prev_activity
            || guard.chat.chat_activity() != prev_chat_activity
            || guard.chat.active_capability() != prev_capability;
        if clean_turn_end && guard.chat.activity() == ForegroundActivity::Idle {
            shared.record_cue(&mut guard, AvatarCueKind::Celebrate);
            avatar_changed = true;
        }
        if let Some(err_msg) = stream_error {
            shared.record_cue(&mut guard, AvatarCueKind::Error);
            if !guard.preferences.dnd && !guard.bubble_suppressed {
                let seq = shared.next_bubble_id();
                guard.push_bubble(PetBubble {
                    id: seq,
                    text: format!("出错了：{err_msg}"),
                    truncated: false,
                    reply_preview: None,
                });
            }
            avatar_changed = true;
        }
        (
            chat_changed.then(|| guard.chat.snapshot()),
            avatar_changed.then(|| guard.avatar_intent()),
            started_turn,
        )
    };
    if started_turn {
        tracing::info!(turn_id, "foreground stream started");
    }
    if let Some(chat) = chat_snap {
        shared.emit(HomieEvent::ChatChanged(chat));
    }
    if let Some(avatar) = avatar_snap {
        shared.emit(HomieEvent::AvatarChanged(avatar));
    }
}

async fn run_signal_loop(
    shared: Arc<SharedRuntime>,
    client: OMachineClient,
    source_id: String,
    generation: u64,
    cancel: CancelToken,
) {
    let mut signal_conn = client.connect_signals_resilient(homie_signal_filter());

    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                signal_conn.close();
                break;
            }
            maybe_event = signal_conn.recv() => {
                let Some(event) = maybe_event else {
                    break;
                };
                handle_signal_event(&shared, &client, &source_id, generation, &cancel, event);
            }
        }
    }
}

fn handle_signal_event(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    source_id: &str,
    generation: u64,
    cancel: &CancelToken,
    event: SignalStreamEvent,
) {
    if !shared.is_current_session(generation) {
        return;
    }

    match event {
        SignalStreamEvent::Subscribed { reconnected, .. } => {
            tracing::info!(reconnected, source_id, "oms signal plane subscribed");
            spawn_roster_and_extension_refresh(
                Arc::clone(shared),
                client.clone(),
                generation,
                cancel.clone(),
            );
        }
        SignalStreamEvent::Frame(SignalServerFrame::Signal { signal }) => {
            handle_live_signal(shared, client, source_id, generation, cancel, signal);
        }
        SignalStreamEvent::Frame(SignalServerFrame::Lagged { channel, skipped }) => {
            tracing::warn!(
                %channel,
                skipped,
                "signal stream lagged; refreshing bot roster and extension catalog"
            );
            spawn_roster_and_extension_refresh(
                Arc::clone(shared),
                client.clone(),
                generation,
                cancel.clone(),
            );
        }
        SignalStreamEvent::Frame(SignalServerFrame::Error { code, message }) => {
            tracing::warn!(%code, %message, "signal stream reported server error");
        }
        SignalStreamEvent::Disconnected { error, will_retry } => {
            tracing::warn!(%error, will_retry, source_id, "oms signal plane disconnected");
            if !will_retry {
                let (machine_snap, avatar_snap) = {
                    let mut guard = shared.write_state();
                    guard.last_machine_error = Some(error);
                    shared.record_cue(&mut guard, AvatarCueKind::Error);
                    (guard.machine_snapshot(), guard.avatar_intent())
                };
                shared.emit(HomieEvent::MachineChanged(machine_snap));
                shared.emit(HomieEvent::AvatarChanged(avatar_snap));
            }
        }
        SignalStreamEvent::Closed => {
            if !cancel.is_cancelled() {
                tracing::warn!(source_id, "oms signal plane closed unexpectedly");
            }
        }
        SignalStreamEvent::Frame(SignalServerFrame::Subscribed { .. }) => {}
    }
}

fn handle_live_signal(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    source_id: &str,
    generation: u64,
    cancel: &CancelToken,
    signal: Signal,
) {
    match signal {
        Signal::BotStatusChanged {
            bot_id,
            name,
            status,
            status_note,
        } => {
            let (bots_snap, thread_snap, avatar_snap) = {
                let mut guard = shared.write_state();
                let (prev, open_snap) = guard.bots.apply_status_changed(
                    bot_id.as_str(),
                    &name,
                    status,
                    status_note.as_deref(),
                );
                if prev == Some(BotRunState::Running) && status == BotStatus::Idle {
                    shared.record_cue(&mut guard, AvatarCueKind::Celebrate);
                } else if status == BotStatus::Failed {
                    shared.record_cue(&mut guard, AvatarCueKind::Error);
                }
                (guard.bots.snapshot(), open_snap, guard.avatar_intent())
            };
            shared.emit(HomieEvent::BotChanged(bots_snap));
            if let Some(thread) = thread_snap {
                shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(thread))));
            }
            shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        }
        Signal::BotUpdated { bot } => {
            let (bots_snap, thread_snap, avatar_snap) = {
                let mut guard = shared.write_state();
                let open_snap = guard.bots.apply_updated(&bot);
                (guard.bots.snapshot(), open_snap, guard.avatar_intent())
            };
            shared.emit(HomieEvent::BotChanged(bots_snap));
            if let Some(thread) = thread_snap {
                shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(thread))));
            }
            shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        }
        Signal::RuntimeChanged { kind } => {
            handle_runtime_changed(shared, client, cancel, generation, kind);
        }
        Signal::TokenRevoked {
            source_id: revoked_src,
            has_other_active_tokens,
            reason,
            ..
        } => {
            if revoked_src.as_str() == source_id && !has_other_active_tokens {
                let (machine_snap, chat_snap, avatar_snap) = {
                    let mut guard = shared.write_state();
                    guard.connection = ConnectionState::Offline;
                    guard.transport = None;
                    guard.last_machine_error = Some(format!(
                        "device token invalidated ({reason}); please re-pair"
                    ));
                    guard.chat.clear_stream();
                    (
                        guard.machine_snapshot(),
                        guard.chat.snapshot(),
                        guard.avatar_intent(),
                    )
                };
                shared.emit(HomieEvent::MachineChanged(machine_snap));
                shared.emit(HomieEvent::ChatChanged(chat_snap));
                shared.emit(HomieEvent::AvatarChanged(avatar_snap));
                cancel.cancel();
            }
        }
        Signal::Custom(custom) => handle_custom_signal(shared, &custom),
        // Foreground turn completion (including `AvatarCueKind::Celebrate`) is driven causally
        // by `StreamFrame::End` on `WS /v1/data` so `WS /v1/signal` can never race out of order
        // ahead of `StreamFrame::End` or emit spurious `Celebrate` cues on aborted turns.
        Signal::TurnFinished { .. }
        | Signal::EventAppended { .. }
        | Signal::UsageRecorded { .. }
        | Signal::SkillsChanged { .. }
        | Signal::Stream { .. } => {}
    }
}

fn handle_runtime_changed(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    cancel: &CancelToken,
    generation: u64,
    kind: RuntimeChangeKind,
) {
    if matches!(
        kind,
        RuntimeChangeKind::Extensions
            | RuntimeChangeKind::ControlNamespaces
            | RuntimeChangeKind::Signals
            | RuntimeChangeKind::Config
    ) {
        let s = Arc::clone(shared);
        let c = client.clone();
        let tok = cancel.clone();
        tokio::spawn(async move {
            let _ = tok
                .run_until_cancelled(refresh_extensions_catalog(&s, &c, generation))
                .await;
        });
    }
    if matches!(kind, RuntimeChangeKind::Oracle | RuntimeChangeKind::Config) {
        let s = Arc::clone(shared);
        let c = client.clone();
        let tok = cancel.clone();
        tokio::spawn(async move {
            let _ = tok
                .run_until_cancelled(refresh_oracle_snapshot(&s, &c, generation))
                .await;
        });
    }
}

fn handle_custom_signal(shared: &Arc<SharedRuntime>, custom: &CustomSignal) {
    let (sig_event, avatar_snap) = {
        let mut guard = shared.write_state();
        let ev = guard.extensions.record_custom_signal(custom);
        let mut avatar_changed = false;
        let name = ev.name.as_str();
        if name.starts_with("memory.") {
            shared.record_cue(&mut guard, AvatarCueKind::Noted);
            avatar_changed = true;
        } else if name.starts_with("scheduler.") || name.starts_with("reminder.") {
            shared.record_cue(&mut guard, AvatarCueKind::Nudge);
            avatar_changed = true;
        } else if name.contains("approval.requested") {
            guard.awaiting_approval = true;
            avatar_changed = true;
        } else if name.contains("approval.resolved") && guard.awaiting_approval {
            guard.awaiting_approval = false;
            avatar_changed = true;
        }
        (ev, avatar_changed.then(|| guard.avatar_intent()))
    };
    shared.emit(HomieEvent::ExtensionSignal(sig_event));
    if let Some(avatar) = avatar_snap {
        shared.emit(HomieEvent::AvatarChanged(avatar));
    }
}

fn spawn_initial_hydration(
    shared: Arc<SharedRuntime>,
    client: OMachineClient,
    source_id: String,
    generation: u64,
    reconnected: bool,
    cursor_tx: watch::Sender<u64>,
    cancel: CancelToken,
) {
    tokio::spawn(async move {
        let _ = Box::pin(cancel.run_until_cancelled(async {
            if !reconnected {
                hydrate_initial_history(
                    &shared, &client, &source_id, generation, &cursor_tx, &cancel,
                )
                .await;
            }
            let _ = tokio::join!(
                refresh_bots_roster(&shared, &client, generation),
                refresh_extensions_catalog(&shared, &client, generation),
            );
        }))
        .await;
    });
}

fn spawn_roster_and_extension_refresh(
    shared: Arc<SharedRuntime>,
    client: OMachineClient,
    generation: u64,
    cancel: CancelToken,
) {
    tokio::spawn(async move {
        let _ = Box::pin(cancel.run_until_cancelled(async {
            let _ = tokio::join!(
                refresh_bots_roster(&shared, &client, generation),
                refresh_extensions_catalog(&shared, &client, generation),
            );
        }))
        .await;
    });
}

async fn hydrate_initial_history(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    source_id: &str,
    generation: u64,
    cursor_tx: &watch::Sender<u64>,
    cancel: &CancelToken,
) {
    let timeline = format!("channel:{source_id}");
    match client
        .timeline()
        .events_before(&timeline, None, Some(INITIAL_HISTORY_LIMIT))
        .await
    {
        Ok(page) => {
            if !shared.is_current_session(generation) {
                return;
            }
            let (chat_snap, uncached, latest_event_id) = {
                let mut guard = shared.write_state();
                let uncached = guard.chat.ingest_events(&page.events, Some(page.has_more));
                (
                    guard.chat.snapshot(),
                    uncached,
                    guard.chat.last_seen_event_id(),
                )
            };
            if latest_event_id > 0 {
                cursor_tx.send_if_modified(|cur| {
                    if latest_event_id > *cur {
                        *cur = latest_event_id;
                        true
                    } else {
                        false
                    }
                });
            }
            shared.emit(HomieEvent::ChatChanged(chat_snap));
            spawn_blob_hydration(
                Arc::clone(shared),
                client.clone(),
                generation,
                uncached,
                cancel.clone(),
            );
        }
        Err(err) => {
            tracing::debug!(error = %err, "initial channel history hydration skipped");
        }
    }
}

/// Refreshes the specialist Bot roster from `oms` and broadcasts updated snapshots.
pub(crate) async fn refresh_bots_roster(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    generation: u64,
) -> Result<()> {
    let roster = client.bots().roster().await?;
    if !shared.is_current_session(generation) {
        return Ok(());
    }
    let (bots_snap, avatar_snap) = {
        let mut guard = shared.write_state();
        let prev_avatar = guard.avatar_intent();
        guard.bots.replace_roster(&roster);
        let next_avatar = guard.avatar_intent();
        (
            guard.bots.snapshot(),
            (next_avatar != prev_avatar).then_some(next_avatar),
        )
    };
    shared.emit(HomieEvent::BotChanged(bots_snap));
    if let Some(avatar) = avatar_snap {
        shared.emit(HomieEvent::AvatarChanged(avatar));
    }
    Ok(())
}

/// Refreshes remote Oracle defaults, providers, and failover routes on runtime-change signals.
async fn refresh_oracle_snapshot(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    generation: u64,
) {
    match crate::runtime::oracle::fetch_oracle_snapshot(client).await {
        Ok(snapshot) => {
            if shared.is_current_session(generation) {
                shared.emit(HomieEvent::OracleChanged(snapshot));
            }
        }
        Err(err) => {
            tracing::debug!(error = %err, "oracle refresh skipped after runtime change signal");
        }
    }
}

/// Refreshes `ext.list`, `control.list(Extensions)`, and `signal.list` concurrently and broadcasts
/// an updated [`crate::contract::ExtensionsSnapshot`].
pub(crate) async fn refresh_extensions_catalog(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    generation: u64,
) -> Result<()> {
    let ext_api = client.extensions();
    let rt_api = client.runtime();
    let sig_api = client.signals();
    let (ext_res, ctrl_res, sig_res) = tokio::join!(
        ext_api.list(),
        rt_api.controls_filtered(ControlListScope::Extensions, None),
        sig_api.list(),
    );
    let extensions = ext_res.unwrap_or_else(|err| {
        tracing::debug!(error = %err, "ext.list unavailable on connected server");
        Vec::new()
    });
    let control_services = ctrl_res?;
    let signals = sig_res?;

    if !shared.is_current_session(generation) {
        return Ok(());
    }
    let ext_snap = {
        let mut guard = shared.write_state();
        guard
            .extensions
            .replace_catalog(&extensions, &control_services, &signals);
        guard.extensions.snapshot()
    };
    shared.emit(HomieEvent::ExtensionChanged(ext_snap));
    Ok(())
}

/// Asynchronously mints short-lived `blob.presign` download URLs for uncached blob attachments.
pub(crate) fn spawn_blob_hydration(
    shared: Arc<SharedRuntime>,
    client: OMachineClient,
    generation: u64,
    blobs: Vec<BlobId>,
    cancel: CancelToken,
) {
    if blobs.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let _ = cancel
            .run_until_cancelled(async {
                let mut hydrated_any = false;
                for blob_id in blobs {
                    if !shared.is_current_session(generation) {
                        return;
                    }
                    match client
                        .blobs()
                        .presign(
                            &blob_id,
                            Some(DEFAULT_PRESIGN_TTL_SECS),
                            BlobDisposition::Inline,
                        )
                        .await
                    {
                        Ok(receipt) => {
                            let Ok(full_url) = shared.attachment_url(generation, &receipt) else {
                                return;
                            };
                            let mut guard = shared.write_state();
                            if !shared.is_current_session(generation) {
                                return;
                            }
                            guard.chat.record_presigned_url(
                                blob_id.as_str(),
                                &full_url,
                                receipt.expires_at_ms,
                            );
                            hydrated_any = true;
                        }
                        Err(err) => {
                            tracing::debug!(
                                blob_id = %blob_id,
                                error = %err,
                                "failed to presign blob attachment"
                            );
                        }
                    }
                }
                if hydrated_any && shared.is_current_session(generation) {
                    let chat_snap = shared.read_state().chat.snapshot();
                    shared.emit(HomieEvent::ChatChanged(chat_snap));
                }
            })
            .await;
    });
}
