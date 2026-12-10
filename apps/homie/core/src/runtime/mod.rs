// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust, zero-GUI async [`HomieRuntime`] orchestrating all 7 core domains (`machine`,
//! `chat`, `bot`, `extension`, `workspace`, `avatar`, `settings`) and reactive [`HomieEvent`]
//! broadcast streams.

pub mod bot;
pub mod chat;
pub mod extension;
pub mod reducer;
pub mod session;
pub mod workspace;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use proto::control::{BlobDisposition, BotTalkRequest, EventSearchRequest};
use proto::event::{BlobData, Part, Priority};
use proto::extension::ExtensionConfigPatchRequest;
use proto::wire::DataClientFrame;
use proto::{BotId, ExtensionId, Map, Value};
use sdk::{ClientConfig, OMachineClient, PairOptions};
use tokio::sync::broadcast;

use crate::contract::{
    AvatarCue, AvatarCueKind, AvatarGaze, AvatarIntent, AvatarInteraction, BotTalkInput,
    BotsSnapshot, ChatHistoryInput, ChatPart, ChatSearchInput, ChatSearchResult, ChatSnapshot,
    ConnectionState, DirectConnectInput, ExtensionConfigPatchInput, ExtensionControlCallInput,
    ExtensionControlCallOutput, ExtensionSignalEmitInput, ExtensionsSnapshot, HomieEvent,
    LocalWorkspaceState, LocalWorkspaceStatus, MachineSnapshot, MachineSummary, PairMachineInput,
    PetBubble, PetDockSide, PetDockState, SendMessageInput, SettingsPatchInput, SettingsSnapshot,
    StagedAttachmentsEvent, WindowPreferences, WorkspaceConfigureInput,
};
use crate::env::resolve_process_env;
use crate::error::{HomieError, Result};
use crate::layout::HomieLayout;
use crate::store::{
    HomieStore, LoadedMachine, MachineProfile, PersistedSettings, PersistedWorkspacePrefs,
    StoredToken, derive_machine_name,
};

pub use bot::BotState;
pub use chat::{
    ChatState, DEFAULT_PRESIGN_TTL_SECS, detect_attachment_mime, extract_bubble_preview,
    generate_idempotency_key, resolve_presigned_url,
};
pub use extension::{ExtensionState, MAX_RECENT_EXTENSION_SIGNALS};
pub use reducer::{ForegroundActivity, RuntimeSignals, reduce_avatar_intent};
pub use workspace::{
    WORKSPACE_SIDECAR_BINARY, WorkspaceSupervisor, build_workspace_permissions,
    derive_workspace_extension_id, resolve_workspace_binary,
};

use session::{
    ActiveSession, refresh_bots_roster, refresh_extensions_catalog, spawn_blob_hydration,
    spawn_session,
};

const DEFAULT_HISTORY_LIMIT: usize = 50;
const DEFAULT_SEARCH_LIMIT: usize = 25;
const EVENT_BROADCAST_CAPACITY: usize = 256;
const GAZE_EPSILON: f32 = 0.025;
const PET_HAPPY_BOOST: Duration = Duration::from_millis(2_200);
const DROP_HAPPY_BOOST: Duration = Duration::from_millis(1_800);

#[derive(Debug)]
pub(crate) struct RuntimeState {
    pub(crate) connection: ConnectionState,
    pub(crate) active_machine: Option<String>,
    pub(crate) machines: Vec<MachineSummary>,
    pub(crate) last_machine_error: Option<String>,
    pub(crate) chat: ChatState,
    pub(crate) bots: BotState,
    pub(crate) extensions: ExtensionState,
    pub(crate) preferences: WindowPreferences,
    pub(crate) workspace_prefs: PersistedWorkspacePrefs,
    pub(crate) workspace_state: LocalWorkspaceState,
    pub(crate) gaze: AvatarGaze,
    pub(crate) dock: PetDockState,
    pub(crate) user_typing: bool,
    pub(crate) awaiting_approval: bool,
    pub(crate) cue: Option<AvatarCue>,
    pub(crate) happy_until: Option<Instant>,
    pub(crate) audio_level: f32,
    pub(crate) unread_count: u32,
    pub(crate) bubble: Option<PetBubble>,
}

impl RuntimeState {
    pub(crate) fn machine_snapshot(&self) -> MachineSnapshot {
        MachineSnapshot {
            connection: self.connection,
            active_machine: self.active_machine.clone(),
            machines: self.machines.clone(),
            last_error: self.last_machine_error.clone(),
        }
    }

    pub(crate) fn avatar_intent(&self) -> AvatarIntent {
        let happy_boost = self.happy_until.is_some_and(|until| Instant::now() < until);
        let signals = RuntimeSignals {
            connection: self.connection,
            dnd: self.preferences.dnd,
            activity: self.chat.activity(),
            active_capability: self.chat.active_capability().map(ToOwned::to_owned),
            user_typing: self.user_typing,
            awaiting_approval: self.awaiting_approval,
            bots: self.bots.snapshot().bots,
            cue: self.cue,
            gaze: self.gaze,
            dock: self.dock,
            happy_boost,
            audio_level: self.audio_level,
            unread_count: self.unread_count,
            bubble: self.bubble.clone(),
        };
        reduce_avatar_intent(&signals)
    }

    pub(crate) fn settings_snapshot(&self, data_dir: String) -> SettingsSnapshot {
        SettingsSnapshot {
            preferences: self.preferences.clone(),
            data_dir,
        }
    }

    pub(crate) fn clear_session_projections(&mut self) {
        self.chat.reset();
        self.bots.reset();
        self.extensions.reset();
        self.user_typing = false;
        self.awaiting_approval = false;
        self.unread_count = 0;
        self.bubble = None;
        self.last_machine_error = None;
    }
}

#[derive(Debug)]
pub(crate) struct SharedRuntime {
    pub(crate) store: HomieStore,
    pub(crate) state: RwLock<RuntimeState>,
    pub(crate) session: RwLock<Option<ActiveSession>>,
    pub(crate) workspace: tokio::sync::Mutex<WorkspaceSupervisor>,
    pub(crate) events_tx: broadcast::Sender<HomieEvent>,
    pub(crate) workspace_bin_override: Option<PathBuf>,
    pub(crate) current_exe_dir: Option<PathBuf>,
    pub(crate) next_bubble_seq: AtomicU64,
    pub(crate) next_cue_seq: AtomicU64,
    pub(crate) session_gen: AtomicU64,
}

impl SharedRuntime {
    pub(crate) fn read_state(&self) -> RwLockReadGuard<'_, RuntimeState> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn write_state(&self) -> RwLockWriteGuard<'_, RuntimeState> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn emit(&self, event: HomieEvent) {
        let _ = self.events_tx.send(event);
    }

    pub(crate) fn next_bubble_id(&self) -> String {
        let seq = self.next_bubble_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("bubble_{seq}")
    }

    pub(crate) fn record_cue(&self, guard: &mut RuntimeState, kind: AvatarCueKind) {
        let id = self.next_cue_seq.fetch_add(1, Ordering::Relaxed) + 1;
        guard.cue = Some(AvatarCue { id, kind });
    }

    pub(crate) fn is_current_session(&self, generation: u64) -> bool {
        self.session_gen.load(Ordering::Acquire) == generation
    }

    pub(crate) fn reload_machine_summaries_and_emit(&self) {
        let Ok((active, machines)) = self.store.list_machine_summaries() else {
            return;
        };
        let machine_snap = {
            let mut guard = self.write_state();
            guard.active_machine = active;
            guard.machines = machines;
            guard.machine_snapshot()
        };
        self.emit(HomieEvent::MachineChanged(machine_snap));
    }
}

/// Thread-safe, pure-Rust runtime facade hosted by `apps/homie/desktop` (and directly testable
/// headless without any OS window or webview).
#[derive(Debug, Clone)]
pub struct HomieRuntime {
    shared: Arc<SharedRuntime>,
}

impl HomieRuntime {
    /// Constructs a new [`HomieRuntime`] anchored at `layout`, reading initial preferences and
    /// paired machine summaries from disk and resolving optional `OMACHINE_HOMIE_WORKSPACE_BIN`.
    pub fn new(layout: HomieLayout) -> Self {
        let env = resolve_process_env();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        Self::with_options(layout, env.workspace_bin, exe_dir)
    }

    /// Constructs a [`HomieRuntime`] with explicit sidecar binary discovery paths (ideal for
    /// deterministic unit and integration testing without mutating process environment variables).
    pub fn with_options(
        layout: HomieLayout,
        workspace_bin_override: Option<PathBuf>,
        current_exe_dir: Option<PathBuf>,
    ) -> Self {
        let store = HomieStore::new(layout);
        let persisted = store.load_settings().unwrap_or_else(|err| {
            tracing::warn!(error = %err, "failed to load settings.toml; using defaults");
            PersistedSettings::default()
        });
        let (active_machine, machines) = store.list_machine_summaries().unwrap_or_else(|err| {
            tracing::warn!(error = %err, "failed to load machines.toml; starting unpaired");
            (None, Vec::new())
        });
        let connection = if active_machine.is_some() {
            ConnectionState::Offline
        } else {
            ConnectionState::Unpaired
        };
        let workspace_state = LocalWorkspaceState {
            enabled: persisted.local_workspace.enabled,
            status: LocalWorkspaceStatus::Disabled,
            extension_id: None,
            root_dir: persisted.local_workspace.root_dir.clone(),
            last_error: None,
        };
        let (events_tx, _) = broadcast::channel(EVENT_BROADCAST_CAPACITY);

        let shared = Arc::new(SharedRuntime {
            store,
            state: RwLock::new(RuntimeState {
                connection,
                active_machine,
                machines,
                last_machine_error: None,
                chat: ChatState::default(),
                bots: BotState::default(),
                extensions: ExtensionState::default(),
                preferences: persisted.preferences,
                workspace_prefs: persisted.local_workspace,
                workspace_state,
                gaze: AvatarGaze::default(),
                dock: PetDockState::default(),
                user_typing: false,
                awaiting_approval: false,
                cue: None,
                happy_until: None,
                audio_level: 0.0,
                unread_count: 0,
                bubble: None,
            }),
            session: RwLock::new(None),
            workspace: tokio::sync::Mutex::new(WorkspaceSupervisor::default()),
            events_tx,
            workspace_bin_override,
            current_exe_dir,
            next_bubble_seq: AtomicU64::new(0),
            next_cue_seq: AtomicU64::new(0),
            session_gen: AtomicU64::new(0),
        });

        Self { shared }
    }

    /// Subscribes to the live reactive [`HomieEvent`] broadcast stream.
    pub fn subscribe(&self) -> broadcast::Receiver<HomieEvent> {
        self.shared.events_tx.subscribe()
    }

    /// Starts background server connectivity for the active paired machine (if any) and launches
    /// the optional bundled `oms-ext-workspace` sidecar when explicitly opted in.
    pub async fn start(&self) -> Result<()> {
        let Some(loaded) = self.shared.store.load_active_machine()? else {
            return Ok(());
        };
        self.launch_session(&loaded, 0)?;

        let ws_prefs = self.shared.read_state().workspace_prefs.clone();
        if ws_prefs.enabled
            && let Err(err) = self
                .start_workspace_if_connected(ws_prefs.root_dir.as_deref())
                .await
        {
            tracing::warn!(error = %err, "auto-start of local workspace sidecar failed");
        }
        Ok(())
    }

    /// Cleanly cancels active Data/Signal WebSocket sessions and terminates any supervised
    /// `oms-ext-workspace` sidecar process.
    pub async fn shutdown(&self) {
        self.shared.session_gen.fetch_add(1, Ordering::AcqRel);
        let old = self
            .shared
            .session
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(session) = old {
            session.cancel.cancel();
        }
        let ws_state = {
            let mut ws = self.shared.workspace.lock().await;
            ws.stop().await
        };
        let (machine_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            guard.workspace_state = ws_state.clone();
            if guard.active_machine.is_some() {
                guard.connection = ConnectionState::Offline;
            }
            guard.chat.clear_stream();
            (guard.machine_snapshot(), guard.avatar_intent())
        };
        self.shared.emit(HomieEvent::WorkspaceChanged(ws_state));
        self.shared.emit(HomieEvent::MachineChanged(machine_snap));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
    }

    // -----------------------------------------------------------------------
    // Domain 1: machine (pairing, direct connect, multi-machine switching)
    // -----------------------------------------------------------------------

    /// Returns the current [`MachineSnapshot`].
    pub fn machine_snapshot(&self) -> MachineSnapshot {
        self.shared.read_state().machine_snapshot()
    }

    /// Redeems an `om://p/...` KERI pairing ticket, saves the verified profile and `0600` token,
    /// activates the new machine, and starts resilient Data + Signal connections.
    pub async fn pair_machine(&self, input: &PairMachineInput) -> Result<MachineSnapshot> {
        let uri = input.pairing_uri.trim();
        if uri.is_empty() {
            return Err(HomieError::InvalidArgument(
                "pairing_uri must not be empty".to_owned(),
            ));
        }

        let label = input
            .device_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Homie")
            .to_owned();
        let mut opts = PairOptions::for_surface("desktop", Some(label));
        opts.allow_insecure_http = input.allow_insecure_http;

        let paired = OMachineClient::pair_from_uri(uri, opts).await?;
        let existing = self.shared.store.load_machines()?;
        let hint = paired
            .identity
            .profile
            .profile
            .display_name
            .as_deref()
            .or(paired.identity.profile.profile.handle.as_deref())
            .unwrap_or_else(|| paired.machine_id.as_str());
        let machine_name =
            derive_machine_name(input.machine_name.as_deref(), hint, &existing.machines)?;

        let profile = MachineProfile {
            machine_id: Some(paired.machine_id),
            endpoints: paired.client.endpoints(),
            source_id: paired.source_id,
            device_label: paired.label,
            token_id: paired.token_id,
            display_name: paired.identity.profile.profile.display_name,
            handle: paired.identity.profile.profile.handle,
            planes: paired.planes,
            paired_at_ms: chat::now_epoch_ms(),
            profile_version: paired.identity.profile.profile.version,
            allow_insecure_http: input.allow_insecure_http,
            workspace_extension_id: None,
        };
        let token = StoredToken::new(paired.token)?;
        let saved_name = self
            .shared
            .store
            .upsert_machine(&machine_name, profile, &token, true)?;
        let loaded = self.shared.store.load_machine(&saved_name)?;
        self.switch_active_session(&loaded).await
    }

    /// Connects directly to an `oms` endpoint using a bearer token, verifies identity via
    /// `token.whoami` (and `/v1/identity` when initialized), persists `0600` credentials, and
    /// activates the session.
    pub async fn connect_direct(&self, input: &DirectConnectInput) -> Result<MachineSnapshot> {
        let endpoint = input.endpoint.trim();
        let raw_token = input.token.trim();
        if endpoint.is_empty() {
            return Err(HomieError::InvalidArgument(
                "endpoint must not be empty".to_owned(),
            ));
        }
        if raw_token.is_empty() {
            return Err(HomieError::InvalidArgument(
                "token must not be empty".to_owned(),
            ));
        }

        let mut cfg = ClientConfig::new(endpoint, raw_token);
        cfg.allow_insecure_http = input.allow_insecure_http;
        let probe_client = OMachineClient::new(cfg)?;
        let whoami = probe_client.tokens().whoami().await?;

        let (machine_id, endpoints, display_name, handle, profile_version) =
            match probe_client.identity().fetch(true).await {
                Ok(snapshot) => (
                    Some(snapshot.machine_id),
                    probe_client.endpoints(),
                    snapshot.profile.profile.display_name,
                    snapshot.profile.profile.handle,
                    snapshot.profile.profile.version,
                ),
                Err(_) => (
                    whoami.machine_id.clone(),
                    probe_client.endpoints(),
                    None,
                    None,
                    0,
                ),
            };

        let existing = self.shared.store.load_machines()?;
        let hint = display_name
            .as_deref()
            .or(handle.as_deref())
            .or_else(|| machine_id.as_ref().map(proto::MachineId::as_str))
            .unwrap_or("direct");
        let machine_name =
            derive_machine_name(input.machine_name.as_deref(), hint, &existing.machines)?;

        let profile = MachineProfile {
            machine_id,
            endpoints,
            source_id: whoami.source_id,
            device_label: whoami.label,
            token_id: whoami.token_id,
            display_name,
            handle,
            planes: whoami.planes,
            paired_at_ms: chat::now_epoch_ms(),
            profile_version,
            allow_insecure_http: input.allow_insecure_http,
            workspace_extension_id: None,
        };
        let token = StoredToken::new(raw_token)?;
        let saved_name = self
            .shared
            .store
            .upsert_machine(&machine_name, profile, &token, true)?;
        let loaded = self.shared.store.load_machine(&saved_name)?;
        self.switch_active_session(&loaded).await
    }

    /// Switches the active paired machine profile and reconnects cleanly.
    pub async fn select_machine(&self, name: &str) -> Result<MachineSnapshot> {
        let loaded = self.shared.store.select_machine(name)?;
        self.switch_active_session(&loaded).await
    }

    /// Removes a paired machine profile and its `0600` device/workspace token files.
    pub async fn remove_machine(&self, name: &str) -> Result<MachineSnapshot> {
        let was_active = self.shared.read_state().active_machine.as_deref() == Some(name.trim());
        let next_active = self.shared.store.remove_machine(name)?;

        if was_active {
            self.stop_active_session_and_workspace().await;
            if let Some(ref next_name) = next_active {
                let loaded = self.shared.store.load_machine(next_name)?;
                return self.switch_active_session(&loaded).await;
            }
            let (active, machines) = self.shared.store.list_machine_summaries()?;
            let (machine_snap, chat_snap, bots_snap, ext_snap, avatar_snap) = {
                let mut guard = self.shared.write_state();
                guard.active_machine = active;
                guard.machines = machines;
                guard.connection = ConnectionState::Unpaired;
                guard.clear_session_projections();
                (
                    guard.machine_snapshot(),
                    guard.chat.snapshot(),
                    guard.bots.snapshot(),
                    guard.extensions.snapshot(),
                    guard.avatar_intent(),
                )
            };
            self.shared
                .emit(HomieEvent::MachineChanged(machine_snap.clone()));
            self.shared.emit(HomieEvent::ChatChanged(chat_snap));
            self.shared.emit(HomieEvent::BotChanged(bots_snap));
            self.shared.emit(HomieEvent::ExtensionChanged(ext_snap));
            self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
            return Ok(machine_snap);
        }

        let (active, machines) = self.shared.store.list_machine_summaries()?;
        let machine_snap = {
            let mut guard = self.shared.write_state();
            guard.active_machine = active;
            guard.machines = machines;
            guard.machine_snapshot()
        };
        self.shared
            .emit(HomieEvent::MachineChanged(machine_snap.clone()));
        Ok(machine_snap)
    }

    /// Forces a fresh reconnect to the active paired O-Machine server, preserving the current
    /// channel cursor so `Sync { since_id }` catches up seamlessly.
    pub fn reconnect_machine(&self) -> Result<MachineSnapshot> {
        let loaded = self
            .shared
            .store
            .load_active_machine()?
            .ok_or(HomieError::NotConnected)?;
        let since_id = self.shared.read_state().chat.last_seen_event_id();
        self.launch_session(&loaded, since_id)?;
        Ok(self.machine_snapshot())
    }

    // -----------------------------------------------------------------------
    // Domain 2: chat (channel ledger, multimodal send, history, search, cancel)
    // -----------------------------------------------------------------------

    /// Returns the current [`ChatSnapshot`].
    pub fn chat_snapshot(&self) -> ChatSnapshot {
        self.shared.read_state().chat.snapshot()
    }

    /// Uploads any attached local files via `BlobsApi::upload`, records an optimistic message,
    /// and transmits an idempotent `DataClientFrame::Send` frame over the Data Plane.
    pub async fn send_message(&self, input: &SendMessageInput) -> Result<ChatSnapshot> {
        let session = self.active_session()?;
        let trimmed_text = input.text.trim();
        if trimmed_text.is_empty() && input.attachment_paths.is_empty() {
            return Err(HomieError::InvalidArgument(
                "message must contain text or at least one attachment".to_owned(),
            ));
        }

        let mut proto_parts = Vec::new();
        let mut ui_parts = Vec::new();

        if !trimmed_text.is_empty() {
            proto_parts.push(Part::Text {
                text: input.text.clone(),
            });
            ui_parts.push(ChatPart::Text {
                text: input.text.clone(),
            });
        }

        for raw_path in &input.attachment_paths {
            let path = Path::new(raw_path);
            let raw_bytes = tokio::fs::read(path).await?;
            let mime = detect_attachment_mime(path, &raw_bytes);
            let name = path.file_name().and_then(|s| s.to_str()).map(str::to_owned);
            let receipt = session
                .client
                .blobs()
                .upload(BlobData::new(mime, name, Bytes::from(raw_bytes)))
                .await?;
            let presigned_url = match session
                .client
                .blobs()
                .presign(
                    &receipt.id,
                    Some(DEFAULT_PRESIGN_TTL_SECS),
                    BlobDisposition::Inline,
                )
                .await
            {
                Ok(ticket) => {
                    let full =
                        resolve_presigned_url(&session.client.active_endpoint(), &ticket.url_path);
                    self.shared.write_state().chat.record_presigned_url(
                        receipt.id.as_str(),
                        &full,
                        ticket.expires_at_ms,
                    );
                    Some(full)
                }
                Err(_) => None,
            };
            proto_parts.push(Part::Blob {
                id: receipt.id.clone(),
                mime: receipt.mime.clone(),
                name: receipt.name.clone(),
            });
            ui_parts.push(ChatPart::Attachment {
                blob_id: receipt.id.as_str().to_owned(),
                mime: receipt.mime,
                name: receipt.name,
                presigned_url,
            });
        }

        let idempotency_key = generate_idempotency_key();
        let optimistic_snap = {
            let mut guard = self.shared.write_state();
            guard.chat.record_pending(idempotency_key.clone(), ui_parts);
            guard.chat.snapshot()
        };
        self.shared.emit(HomieEvent::ChatChanged(optimistic_snap));

        let priority = if input.urgent {
            Priority::Urgent
        } else {
            Priority::High
        };
        let frame = DataClientFrame::Send {
            idempotency_key: idempotency_key.clone(),
            parts: proto_parts,
            priority,
            meta: Map::new(),
        };
        if session.data_tx.send(frame).await.is_err() {
            let rolled_back = {
                let mut guard = self.shared.write_state();
                guard.chat.rollback_pending(&idempotency_key);
                guard.chat.snapshot()
            };
            self.shared.emit(HomieEvent::ChatChanged(rolled_back));
            return Err(HomieError::NotConnected);
        }

        Ok(self.chat_snapshot())
    }

    /// Cancels the active Foreground turn and purges queued inputs for Homie's channel.
    pub async fn cancel_turn(&self) -> Result<()> {
        let session = self.active_session()?;
        let _ = session.data_tx.send(DataClientFrame::Cancel).await;
        let _ = session.client.timeline().cancel(None).await?;
        let (chat_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            guard.chat.clear_stream();
            self.shared.record_cue(&mut guard, AvatarCueKind::Cancelled);
            (guard.chat.snapshot(), guard.avatar_intent())
        };
        self.shared.emit(HomieEvent::ChatChanged(chat_snap));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        Ok(())
    }

    /// Paginates older persisted `Timeline::Channel` messages strictly before `input.before_id`.
    pub async fn load_history(&self, input: &ChatHistoryInput) -> Result<ChatSnapshot> {
        let session = self.active_session()?;
        let timeline = format!("channel:{}", session.source_id);
        let limit = input
            .limit
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_HISTORY_LIMIT);
        let before = input
            .before_id
            .or_else(|| self.shared.read_state().chat.snapshot().oldest_event_id);

        let page = session
            .client
            .timeline()
            .events_before(&timeline, before, Some(limit))
            .await?;

        let (chat_snap, uncached) = {
            let mut guard = self.shared.write_state();
            let uncached = guard.chat.ingest_events(&page.events, Some(page.has_more));
            (guard.chat.snapshot(), uncached)
        };
        self.shared.emit(HomieEvent::ChatChanged(chat_snap.clone()));
        spawn_blob_hydration(
            Arc::clone(&self.shared),
            session.client,
            session.generation,
            uncached,
            session.cancel,
        );
        Ok(chat_snap)
    }

    /// Searches persisted messages across Homie's channel timeline via Control Plane `event.search`.
    pub async fn search_history(&self, input: &ChatSearchInput) -> Result<ChatSearchResult> {
        let session = self.active_session()?;
        let query = input.query.trim();
        if query.is_empty() {
            return Err(HomieError::InvalidArgument(
                "search query must not be empty".to_owned(),
            ));
        }
        let limit = input
            .limit
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_SEARCH_LIMIT);

        let req = EventSearchRequest {
            timeline: format!("channel:{}", session.source_id),
            query: Some(query.to_owned()),
            kinds: Vec::new(),
            since_ms: None,
            until_ms: None,
            before_id: None,
            limit: Some(limit),
        };
        let page = session.client.timeline().event_search(&req).await?;
        let next_before_id = page.events.first().map(|ev| ev.id);
        let matches = {
            let guard = self.shared.read_state();
            page.events
                .iter()
                .map(|ev| guard.chat.project_event(ev).0)
                .collect()
        };
        Ok(ChatSearchResult {
            matches,
            has_more: page.has_more,
            next_before_id,
        })
    }

    // -----------------------------------------------------------------------
    // Domain 3: bot (specialist Bot roster, talk, stop, close)
    // -----------------------------------------------------------------------

    /// Returns the current [`BotsSnapshot`].
    pub fn bot_snapshot(&self) -> BotsSnapshot {
        self.shared.read_state().bots.snapshot()
    }

    /// Delivers an asynchronous message directly to a specialist Bot via `bot.talk`.
    pub async fn talk_bot(&self, input: &BotTalkInput) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let bot_id = parse_bot_id(&input.bot_id)?;
        let text = input.text.trim();
        if text.is_empty() {
            return Err(HomieError::InvalidArgument(
                "bot message text must not be empty".to_owned(),
            ));
        }
        let req = BotTalkRequest {
            bot_id,
            parts: vec![Part::Text {
                text: input.text.clone(),
            }],
            priority: if input.urgent {
                Priority::Urgent
            } else {
                Priority::Normal
            },
            idempotency_key: Some(generate_idempotency_key()),
        };
        let _ = session.client.bots().talk(&req).await?;
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }

    /// Stops an actively running specialist Bot via `bot.stop`.
    pub async fn stop_bot(&self, bot_id: &str) -> Result<bool> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(bot_id)?;
        let stopped = session.client.bots().stop(&parsed).await?;
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(stopped)
    }

    /// Permanently closes/archives a specialist Bot via `bot.close`.
    pub async fn close_bot(&self, bot_id: &str) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(bot_id)?;
        let _ = session.client.bots().close(&parsed).await?;
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }

    // -----------------------------------------------------------------------
    // Domain 4: extension (universal discovery, config, Control RPC, signals)
    // -----------------------------------------------------------------------

    /// Returns the current [`ExtensionsSnapshot`].
    pub fn extension_snapshot(&self) -> ExtensionsSnapshot {
        self.shared.read_state().extensions.snapshot()
    }

    /// Forces a fresh reload of `ext.list`, `control.list(Extensions)`, and `signal.list`.
    pub async fn refresh_extensions(&self) -> Result<ExtensionsSnapshot> {
        let session = self.active_session()?;
        refresh_extensions_catalog(&self.shared, &session.client, session.generation).await?;
        Ok(self.extension_snapshot())
    }

    /// Fetches an extension's declarative `[config]` schema and redacted state (`ext.config.get`)
    /// as serialized JSON.
    pub async fn extension_config_get(&self, id: &str) -> Result<String> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(id)?;
        let view = session
            .client
            .extensions()
            .config_get(valid_id.as_str())
            .await?;
        serde_json::to_string(&view)
            .map_err(|err| HomieError::InvalidArgument(format!("encode config view failed: {err}")))
    }

    /// Applies an atomic delta patch to an extension's host-managed declarative config
    /// (`ext.config.patch`) and returns the serialized result JSON.
    pub async fn extension_config_patch(
        &self,
        input: &ExtensionConfigPatchInput,
    ) -> Result<String> {
        let session = self.active_session()?;
        let id = parse_extension_id(&input.id)?;
        let set_map: BTreeMap<String, Value> = if input.set_json.trim().is_empty() {
            BTreeMap::new()
        } else {
            serde_json::from_str(&input.set_json).map_err(|err| {
                HomieError::InvalidArgument(format!("invalid set_json object: {err}"))
            })?
        };
        let unset: BTreeSet<String> = input
            .unset
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let req = ExtensionConfigPatchRequest {
            id,
            set: set_map,
            unset,
        };
        let result = session.client.extensions().config_patch(&req).await?;
        let _ = refresh_extensions_catalog(&self.shared, &session.client, session.generation).await;
        serde_json::to_string(&result).map_err(|err| {
            HomieError::InvalidArgument(format!("encode config patch result failed: {err}"))
        })
    }

    /// Runs an extension's connectivity probe (`ext.config.test`) and returns the serialized JSON.
    pub async fn extension_config_test(&self, id: &str) -> Result<String> {
        let session = self.active_session()?;
        let valid_id = parse_extension_id(id)?;
        let result = session
            .client
            .extensions()
            .config_test(valid_id.as_str())
            .await?;
        serde_json::to_string(&result).map_err(|err| {
            HomieError::InvalidArgument(format!("encode config test result failed: {err}"))
        })
    }

    /// Invokes any live extension Control Plane `<namespace>.<action>` RPC (e.g. `memory.search`,
    /// `scheduler.list`, `todo.list`), decoupled from compile-time extension knowledge.
    pub async fn extension_control_call(
        &self,
        input: &ExtensionControlCallInput,
    ) -> Result<ExtensionControlCallOutput> {
        let session = self.active_session()?;
        let namespace = input.namespace.trim();
        let action = input.action.trim();
        if namespace.is_empty() || namespace.contains('.') {
            return Err(HomieError::InvalidArgument(format!(
                "invalid extension control namespace '{}'",
                input.namespace
            )));
        }
        if action.is_empty() {
            return Err(HomieError::InvalidArgument(
                "extension control action must not be empty".to_owned(),
            ));
        }
        let payload: Value = if input.payload_json.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(&input.payload_json).map_err(|err| {
                HomieError::InvalidArgument(format!("invalid payload_json: {err}"))
            })?
        };
        let op = format!("{namespace}.{action}");
        let resp = session.client.control_ok(&op, payload).await?;
        let payload_json = serde_json::to_string(&resp).map_err(|err| {
            HomieError::InvalidArgument(format!("encode control output failed: {err}"))
        })?;
        Ok(ExtensionControlCallOutput { op, payload_json })
    }

    /// Emits a custom signal onto the unified Signal Bus (`signal.emit`) and returns the receipt JSON.
    pub async fn extension_signal_emit(&self, input: &ExtensionSignalEmitInput) -> Result<String> {
        let session = self.active_session()?;
        let name = input.name.trim();
        if name.is_empty() {
            return Err(HomieError::InvalidArgument(
                "signal name must not be empty".to_owned(),
            ));
        }
        let payload: Value = if input.payload_json.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(&input.payload_json).map_err(|err| {
                HomieError::InvalidArgument(format!("invalid payload_json: {err}"))
            })?
        };
        let receipt = session.client.signals().emit_simple(name, payload).await?;
        serde_json::to_string(&receipt).map_err(|err| {
            HomieError::InvalidArgument(format!("encode signal emit receipt failed: {err}"))
        })
    }

    // -----------------------------------------------------------------------
    // Domain 5: workspace (single-track opt-in bundled oms-ext-workspace)
    // -----------------------------------------------------------------------

    /// Returns the current [`LocalWorkspaceState`].
    pub fn workspace_snapshot(&self) -> LocalWorkspaceState {
        self.shared.read_state().workspace_state.clone()
    }

    /// Enables, disables, or retargets Homie's optional bundled `oms-ext-workspace` sidecar,
    /// persisting the user's opt-in preference to `settings.toml`.
    pub async fn configure_workspace(
        &self,
        input: &WorkspaceConfigureInput,
    ) -> Result<LocalWorkspaceState> {
        let normalized_root = input
            .root_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let persisted_doc = {
            let mut guard = self.shared.write_state();
            guard.workspace_prefs.enabled = input.enabled;
            if input.root_dir.is_some() {
                guard.workspace_prefs.root_dir.clone_from(&normalized_root);
            }
            PersistedSettings {
                schema_version: crate::store::SETTINGS_SCHEMA_VERSION,
                preferences: guard.preferences.clone(),
                local_workspace: guard.workspace_prefs.clone(),
            }
        };
        self.shared.store.save_settings(&persisted_doc)?;

        if !input.enabled {
            let ws_state = {
                let mut ws = self.shared.workspace.lock().await;
                ws.stop().await
            };
            self.shared.write_state().workspace_state = ws_state.clone();
            self.shared
                .emit(HomieEvent::WorkspaceChanged(ws_state.clone()));
            return Ok(ws_state);
        }

        let effective_root = persisted_doc.local_workspace.root_dir.as_deref();
        self.start_workspace_if_connected(effective_root).await
    }

    // -----------------------------------------------------------------------
    // Domain 6: avatar (semantic companion state & local interactions)
    // -----------------------------------------------------------------------

    /// Returns the deterministic [`AvatarIntent`] derived from current runtime signals.
    pub fn avatar_snapshot(&self) -> AvatarIntent {
        self.shared.read_state().avatar_intent()
    }

    /// Handles a local companion interaction (`click`, `pet`, `poke`, or `drop_files`).
    ///
    /// `DropFiles` stages deduplicated local file paths into Box 2 (`panel`)'s chat composer
    /// (Drop-to-Ask) rather than submitting an empty message immediately.
    pub fn interact_avatar(&self, interaction: &AvatarInteraction) -> AvatarIntent {
        match interaction {
            AvatarInteraction::Click => {
                let avatar = {
                    let mut guard = self.shared.write_state();
                    guard.bubble = None;
                    guard.unread_count = 0;
                    guard.awaiting_approval = false;
                    guard.avatar_intent()
                };
                self.shared.emit(HomieEvent::AvatarChanged(avatar.clone()));
                avatar
            }
            AvatarInteraction::Pet | AvatarInteraction::Poke => {
                tracing::debug!(?interaction, "received local companion interaction");
                self.trigger_happy_boost(PET_HAPPY_BOOST)
            }
            AvatarInteraction::Typing { active } => {
                let changed = {
                    let mut guard = self.shared.write_state();
                    if guard.user_typing == *active {
                        return guard.avatar_intent();
                    }
                    guard.user_typing = *active;
                    guard.avatar_intent()
                };
                self.shared.emit(HomieEvent::AvatarChanged(changed.clone()));
                changed
            }
            AvatarInteraction::DropFiles { paths } => {
                let mut seen = BTreeSet::new();
                let staged: Vec<String> = paths
                    .iter()
                    .map(|raw| raw.trim())
                    .filter(|trimmed| !trimmed.is_empty())
                    .filter(|trimmed| seen.insert((*trimmed).to_owned()))
                    .map(ToOwned::to_owned)
                    .collect();
                if staged.is_empty() {
                    return self.avatar_snapshot();
                }
                self.shared
                    .emit(HomieEvent::ChatAttachmentsStaged(StagedAttachmentsEvent {
                        paths: staged,
                    }));
                self.trigger_happy_boost(DROP_HAPPY_BOOST)
            }
        }
    }

    /// Updates global cursor gaze (with deadband deduplication) and optional screen-edge dock state.
    ///
    /// Returns `true` if a new [`HomieEvent::AvatarChanged`] snapshot was emitted.
    pub fn update_gaze_and_dock(&self, gaze: AvatarGaze, dock: Option<PetDockState>) -> bool {
        let clamped = AvatarGaze {
            dx: gaze.dx.clamp(-1.0, 1.0),
            dy: gaze.dy.clamp(-1.0, 1.0),
            is_near: gaze.is_near,
        };
        let next_avatar = {
            let mut guard = self.shared.write_state();
            let gaze_changed = (guard.gaze.dx - clamped.dx).abs() >= GAZE_EPSILON
                || (guard.gaze.dy - clamped.dy).abs() >= GAZE_EPSILON
                || guard.gaze.is_near != clamped.is_near;
            let dock_changed = dock.is_some_and(|next| guard.dock != next);
            if !gaze_changed && !dock_changed {
                return false;
            }
            if gaze_changed {
                guard.gaze = clamped;
            }
            if let Some(next_dock) = dock {
                guard.dock = next_dock;
            }
            guard.avatar_intent()
        };
        self.shared.emit(HomieEvent::AvatarChanged(next_avatar));
        true
    }

    /// Explicitly sets Homie's screen-edge docking posture and emits [`HomieEvent::AvatarChanged`].
    pub fn set_pet_dock(&self, side: PetDockSide, peeking: bool) -> AvatarIntent {
        let next = PetDockState {
            side,
            peeking: side != PetDockSide::None && peeking,
        };
        let avatar = {
            let mut guard = self.shared.write_state();
            if guard.dock == next {
                return guard.avatar_intent();
            }
            guard.dock = next;
            guard.avatar_intent()
        };
        self.shared.emit(HomieEvent::AvatarChanged(avatar.clone()));
        avatar
    }

    /// Triggers a brief [`crate::contract::AvatarMood::Happy`] boost that relaxes automatically.
    pub fn trigger_happy_boost(&self, duration: Duration) -> AvatarIntent {
        let deadline = Instant::now() + duration;
        let avatar = {
            let mut guard = self.shared.write_state();
            guard.happy_until = Some(deadline);
            guard.avatar_intent()
        };
        self.shared.emit(HomieEvent::AvatarChanged(avatar.clone()));

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let shared = Arc::clone(&self.shared);
            handle.spawn(async move {
                tokio::time::sleep(duration).await;
                let relaxed = {
                    let mut guard = shared.write_state();
                    if guard
                        .happy_until
                        .is_some_and(|until| Instant::now() >= until)
                    {
                        guard.happy_until = None;
                        Some(guard.avatar_intent())
                    } else {
                        None
                    }
                };
                if let Some(next) = relaxed {
                    shared.emit(HomieEvent::AvatarChanged(next));
                }
            });
        }

        avatar
    }

    /// Dismisses any active floating `PetBubble` and clears unread notification badges.
    pub fn dismiss_bubble(&self) -> AvatarIntent {
        let avatar = {
            let mut guard = self.shared.write_state();
            guard.bubble = None;
            guard.unread_count = 0;
            guard.avatar_intent()
        };
        self.shared.emit(HomieEvent::AvatarChanged(avatar.clone()));
        avatar
    }

    // -----------------------------------------------------------------------
    // Domain 7: settings (persisted desktop preferences)
    // -----------------------------------------------------------------------

    /// Returns the current [`SettingsSnapshot`].
    pub fn settings_snapshot(&self) -> SettingsSnapshot {
        let data_dir = self.shared.store.layout().root_dir().display().to_string();
        self.shared.read_state().settings_snapshot(data_dir)
    }

    /// Applies and atomically persists partial desktop preference updates into `settings.toml`.
    pub fn patch_settings(&self, patch: &SettingsPatchInput) -> Result<SettingsSnapshot> {
        let validated_skin = match patch.skin.as_deref() {
            Some(raw) => Some(validate_skin_id(raw)?),
            None => None,
        };
        let validated_avatar_skin = match patch.avatar_skin.as_deref() {
            Some(raw) => Some(validate_avatar_skin_id(raw)?),
            None => None,
        };
        let data_dir = self.shared.store.layout().root_dir().display().to_string();
        let (doc, settings_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            if let Some(theme) = patch.theme {
                guard.preferences.theme = theme;
            }
            if let Some(ref skin) = validated_skin {
                skin.clone_into(&mut guard.preferences.skin);
            }
            if let Some(ref avatar_skin) = validated_avatar_skin {
                avatar_skin.clone_into(&mut guard.preferences.avatar_skin);
            }
            if let Some(roundness) = patch.avatar_roundness {
                guard.preferences.avatar_roundness = roundness.min(100);
            }
            if let Some(ref shortcut) = patch.wake_shortcut
                && !shortcut.trim().is_empty()
            {
                shortcut
                    .trim()
                    .clone_into(&mut guard.preferences.wake_shortcut);
            }
            if let Some(always_on_top) = patch.pet_always_on_top {
                guard.preferences.pet_always_on_top = always_on_top;
            }
            if let Some(dnd) = patch.dnd {
                let waking = guard.preferences.dnd && !dnd;
                guard.preferences.dnd = dnd;
                if waking {
                    self.shared.record_cue(&mut guard, AvatarCueKind::Wake);
                }
            }
            if let Some(launch_at_login) = patch.launch_at_login {
                guard.preferences.launch_at_login = launch_at_login;
            }
            let doc = PersistedSettings {
                schema_version: crate::store::SETTINGS_SCHEMA_VERSION,
                preferences: guard.preferences.clone(),
                local_workspace: guard.workspace_prefs.clone(),
            };
            (
                doc,
                guard.settings_snapshot(data_dir),
                guard.avatar_intent(),
            )
        };

        self.shared.store.save_settings(&doc)?;
        self.shared
            .emit(HomieEvent::SettingsChanged(settings_snap.clone()));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        Ok(settings_snap)
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn active_session(&self) -> Result<ActiveSession> {
        self.shared
            .session
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or(HomieError::NotConnected)
    }

    fn launch_session(&self, loaded: &LoadedMachine, initial_since_id: u64) -> Result<()> {
        let generation = self.shared.session_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let new_session = spawn_session(&self.shared, loaded, generation, initial_since_id)?;

        let previous = self
            .shared
            .session
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(new_session);
        if let Some(old) = previous {
            old.cancel.cancel();
        }

        let (active, machines) = self.shared.store.list_machine_summaries()?;
        let (machine_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            guard.active_machine = active;
            guard.machines = machines;
            guard.connection = ConnectionState::Reconnecting;
            guard.last_machine_error = None;
            (guard.machine_snapshot(), guard.avatar_intent())
        };
        self.shared.emit(HomieEvent::MachineChanged(machine_snap));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        Ok(())
    }

    async fn stop_active_session_and_workspace(&self) {
        self.shared.session_gen.fetch_add(1, Ordering::AcqRel);
        let old = self
            .shared
            .session
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(session) = old {
            session.cancel.cancel();
        }
        let ws_state = {
            let mut ws = self.shared.workspace.lock().await;
            ws.stop().await
        };
        self.shared.write_state().workspace_state = ws_state.clone();
        self.shared.emit(HomieEvent::WorkspaceChanged(ws_state));
    }

    async fn switch_active_session(&self, loaded: &LoadedMachine) -> Result<MachineSnapshot> {
        self.stop_active_session_and_workspace().await;

        let (chat_snap, bots_snap, ext_snap) = {
            let mut guard = self.shared.write_state();
            guard.clear_session_projections();
            (
                guard.chat.snapshot(),
                guard.bots.snapshot(),
                guard.extensions.snapshot(),
            )
        };
        self.shared.emit(HomieEvent::ChatChanged(chat_snap));
        self.shared.emit(HomieEvent::BotChanged(bots_snap));
        self.shared.emit(HomieEvent::ExtensionChanged(ext_snap));

        self.launch_session(loaded, 0)?;

        let ws_prefs = self.shared.read_state().workspace_prefs.clone();
        if ws_prefs.enabled
            && let Err(err) = self
                .start_workspace_if_connected(ws_prefs.root_dir.as_deref())
                .await
        {
            tracing::warn!(error = %err, "workspace sidecar restart skipped after machine switch");
        }
        Ok(self.machine_snapshot())
    }

    async fn start_workspace_if_connected(
        &self,
        configured_root: Option<&str>,
    ) -> Result<LocalWorkspaceState> {
        let session = self.active_session()?;
        let loaded = self.shared.store.load_machine(&session.machine_name)?;
        let extension_id = match loaded.profile.workspace_extension_id {
            Some(ref saved) => ExtensionId::new(saved.clone()).map_err(|err| {
                HomieError::Store(format!("corrupt workspace_extension_id '{saved}': {err}"))
            })?,
            None => derive_workspace_extension_id(&session.machine_name)?,
        };
        let root_dir = configured_root
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || {
                    self.shared
                        .store
                        .layout()
                        .default_workspace_dir()
                        .to_path_buf()
                },
                PathBuf::from,
            );
        let endpoints = session.client.endpoints();

        let (result, latest_state) = {
            let mut ws = self.shared.workspace.lock().await;
            let res = ws
                .start(
                    &self.shared.store,
                    &session.client,
                    &session.machine_name,
                    &endpoints,
                    session.allow_insecure_http,
                    &extension_id,
                    &root_dir,
                    self.shared.workspace_bin_override.as_deref(),
                    self.shared.current_exe_dir.as_deref(),
                )
                .await;
            (res, ws.state())
        };
        self.shared.write_state().workspace_state = latest_state.clone();
        self.shared.emit(HomieEvent::WorkspaceChanged(latest_state));
        result
    }
}

fn parse_bot_id(raw: &str) -> Result<BotId> {
    let trimmed = raw.trim();
    BotId::new(trimmed)
        .map_err(|err| HomieError::InvalidArgument(format!("invalid bot_id '{raw}': {err}")))
}

fn parse_extension_id(raw: &str) -> Result<ExtensionId> {
    let trimmed = raw.trim();
    ExtensionId::new(trimmed)
        .map_err(|err| HomieError::InvalidArgument(format!("invalid extension_id '{raw}': {err}")))
}

fn validate_skin_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 32
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(HomieError::InvalidArgument(format!(
            "invalid skin id '{raw}' (expected 1..=32 [a-z0-9-])"
        )));
    }
    Ok(trimmed)
}

fn validate_avatar_skin_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let valid = trimmed == "auto"
        || ((3..=4).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_digit()));
    if !valid {
        return Err(HomieError::InvalidArgument(format!(
            "invalid avatar skin '{raw}' (expected 'auto' or 3..=4 digit skin code)"
        )));
    }
    Ok(trimmed)
}
