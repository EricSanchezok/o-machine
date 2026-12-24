// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust, zero-GUI async [`HomieRuntime`] orchestrating all 10 core runtime domains
//! (`machine`, `chat`, `bot`, `extension`, `workspace`, `avatar`, `settings`, `telemetry`,
//! `oracle`, `blob`) and reactive [`HomieEvent`] broadcast streams.

mod answers;
mod attachments;
mod avatar;
mod blob;
pub mod bot;
pub mod chat;
pub mod extension;
pub mod image_compress;
mod machine;
mod oracle;
pub mod qr;
pub mod reducer;
mod session;
mod settings;
mod telemetry;
pub mod workspace;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

use tokio::sync::{Semaphore, broadcast};

use crate::contract::{
    AvatarCue, AvatarCueKind, AvatarGaze, AvatarIntent, BlobUploadItem, ConnectionState,
    HomieEvent, HomiePreferences, LocalWorkspaceState, LocalWorkspaceStatus, MAX_PET_BUBBLES,
    MachineConnectionTransport, MachineSnapshot, MachineSummary, PetBubble, PetDockState,
    SettingsSnapshot,
};
use crate::error::{HomieError, Result};
use crate::layout::HomieLayout;
use crate::store::{HomieStore, LoadedMachine, PersistedSettings, PersistedWorkspacePrefs};

pub use blob::{
    ProtocolBlobResponse, ProtocolByteRangeOutcome, SessionBlobUrls, is_macos_package_bundle,
    is_safe_native_open_extension, parse_protocol_blob_id, parse_protocol_byte_range,
    prune_blob_cache_dir, sanitize_download_filename,
};
pub use bot::{
    BotThreadState, LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, compute_bot_policy_patch,
    extract_project_ref, format_tool_args_json, format_tool_output, merge_orphan_process_into_live,
    parse_profile_json, project_bot_timeline, strip_bot_attribution, summarize_tool_args,
};
pub use chat::{
    ChatState, classify_message_origin, detect_attachment_mime, extract_bubble_preview,
    generate_idempotency_key,
};
pub use image_compress::{
    MAX_CLIENT_IMAGE_EDGE_PX, PASSTHROUGH_IMAGE_BYTES, PreparedBlobPayload,
    TARGET_CLIENT_IMAGE_BYTES, is_compressible_raster_mime, optimize_image_for_upload,
    sync_filename_extension,
};
pub use qr::{EncodedQrVector, encode_qr_svg_path};
pub use reducer::{ForegroundActivity, RuntimeSignals, reduce_avatar_intent};
pub use workspace::{
    WORKSPACE_SIDECAR_BINARY, build_workspace_permissions, derive_workspace_extension_id,
    resolve_workspace_binary,
};

use blob::{MAX_CONCURRENT_BLOB_UPLOADS, StagedBlobUpload};
use bot::{ActiveBotStream, BotState};
use extension::ExtensionState;
use session::{ActiveSession, prepare_session, start_session_tasks};
use workspace::WorkspaceSupervisor;

const EVENT_BROADCAST_CAPACITY: usize = 256;
const MAX_APPROVED_ATTACHMENTS: usize = 512;
const MAX_APPROVED_DOWNLOAD_DIRS: usize = 64;

#[derive(Debug)]
pub(crate) struct RuntimeState {
    session_generation: Option<u64>,
    answer_generation: u64,
    pub(crate) connection: ConnectionState,
    pub(crate) transport: Option<MachineConnectionTransport>,
    pub(crate) active_machine: Option<String>,
    pub(crate) machines: Vec<MachineSummary>,
    pub(crate) last_machine_error: Option<String>,
    pub(crate) chat: ChatState,
    pub(crate) bots: BotState,
    pub(crate) extensions: ExtensionState,
    pub(crate) preferences: HomiePreferences,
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
    pub(crate) bubbles: Vec<PetBubble>,
    pub(crate) bubble_suppressed: bool,
    pub(crate) blob_uploads: BTreeMap<u64, StagedBlobUpload>,
}

impl RuntimeState {
    pub(crate) fn machine_snapshot(&self) -> MachineSnapshot {
        MachineSnapshot {
            session: self
                .session_generation
                .map(|generation| generation.to_string()),
            answer_session: self
                .session_generation
                .map(|_| self.answer_generation.to_string()),
            connection: self.connection,
            transport: self.transport,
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
            chat_activity: self.chat.chat_activity(),
            active_capability: self.chat.active_capability(),
            user_typing: self.user_typing,
            awaiting_approval: self.awaiting_approval,
            bots: self.bots.snapshot().bots,
            cue: self.cue,
            gaze: self.gaze,
            dock: self.dock,
            happy_boost,
            audio_level: self.audio_level,
            unread_count: self.unread_count,
            bubbles: self.bubbles.clone(),
        };
        reduce_avatar_intent(&signals)
    }

    pub(crate) fn push_bubble(&mut self, bubble: PetBubble) {
        self.bubbles.insert(0, bubble);
        self.bubbles.truncate(MAX_PET_BUBBLES);
        self.unread_count = self.unread_count.saturating_add(1);
    }

    pub(crate) fn clear_bubbles(&mut self) -> bool {
        let had = !self.bubbles.is_empty() || self.unread_count > 0 || self.awaiting_approval;
        self.bubbles.clear();
        self.unread_count = 0;
        self.awaiting_approval = false;
        had
    }

    pub(crate) fn settings_snapshot(
        &self,
        data_dir: String,
        resolved_download_dir: String,
        logs_dir: String,
    ) -> SettingsSnapshot {
        SettingsSnapshot {
            preferences: self.preferences.clone(),
            data_dir,
            resolved_download_dir,
            logs_dir,
        }
    }

    pub(crate) fn blob_upload_snapshot(&self) -> Vec<BlobUploadItem> {
        self.blob_uploads
            .values()
            .map(|entry| entry.item.clone())
            .collect()
    }

    pub(crate) fn clear_session_projections(&mut self) {
        self.session_generation = None;
        self.transport = None;
        self.chat.reset();
        self.bots.reset();
        self.extensions.reset();
        self.user_typing = false;
        self.cue = None;
        self.happy_until = None;
        self.clear_bubbles();
        self.last_machine_error = None;
    }
}

#[derive(Debug)]
pub(crate) struct SharedRuntime {
    pub(crate) store: HomieStore,
    pub(crate) state: RwLock<RuntimeState>,
    pub(crate) session: RwLock<Option<ActiveSession>>,
    pub(crate) active_bot_stream: std::sync::Mutex<Option<ActiveBotStream>>,
    pub(crate) workspace: tokio::sync::Mutex<WorkspaceSupervisor>,
    pub(crate) events_tx: broadcast::Sender<HomieEvent>,
    pub(crate) workspace_bin_override: Option<PathBuf>,
    pub(crate) current_exe_dir: Option<PathBuf>,
    pub(crate) next_bubble_seq: AtomicU64,
    pub(crate) next_cue_seq: AtomicU64,
    pub(crate) next_upload_seq: AtomicU64,
    pub(crate) session_gen: AtomicU64,
    pub(crate) bot_open_gen: AtomicU64,
    pub(crate) approved_attachments: RwLock<HashSet<PathBuf>>,
    pub(crate) approved_download_dirs: RwLock<HashSet<PathBuf>>,
    pub(crate) blob_upload_sem: Arc<Semaphore>,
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

    pub(crate) fn next_upload_seq(&self) -> u64 {
        self.next_upload_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Send synchronously under the staging write lock. Concurrent workers
    /// cannot publish an older snapshot after a removal or reconnect.
    fn publish_blob_uploads(&self, state: &RuntimeState) {
        self.emit(HomieEvent::BlobUploadsChanged(state.blob_upload_snapshot()));
    }

    pub(crate) fn cancel_and_clear_blob_uploads(&self) {
        let removed: Vec<StagedBlobUpload> = {
            let mut guard = self.write_state();
            if guard.blob_uploads.is_empty() {
                return;
            }
            let removed = std::mem::take(&mut guard.blob_uploads);
            self.publish_blob_uploads(&guard);
            removed.into_values().collect()
        };
        for entry in removed {
            entry.cancel.cancel();
        }
    }

    pub(crate) fn fail_prior_session_blob_uploads(&self, current_session_gen: u64, reason: &str) {
        let mut to_cancel = Vec::new();
        {
            let mut guard = self.write_state();
            let mut changed = false;
            for entry in guard.blob_uploads.values_mut() {
                if entry.session_gen >= current_session_gen {
                    continue;
                }
                let old_cancel =
                    std::mem::replace(&mut entry.cancel, proto::cancel::CancelToken::new());
                to_cancel.push(old_cancel);
                entry.attempt_gen = entry.attempt_gen.saturating_add(1);
                entry.presigned_expires_at_ms = None;
                entry.item.stage = crate::contract::BlobUploadStage::Failed;
                entry.item.progress = 0.0;
                entry.item.uploaded_bytes = None;
                entry.item.session = None;
                entry.item.blob_id = None;
                entry.item.presigned_url = None;
                entry.item.error = Some(if entry.canonical_path.is_none() {
                    "请从资料空间重新添加".to_owned()
                } else {
                    reason.to_owned()
                });
                changed = true;
            }
            if !changed {
                return;
            }
            self.publish_blob_uploads(&guard);
        }
        for cancel in to_cancel {
            cancel.cancel();
        }
    }

    pub(crate) fn is_current_session(&self, generation: u64) -> bool {
        self.session_gen.load(Ordering::Acquire) == generation
    }

    pub(crate) fn next_bot_open_gen(&self) -> u64 {
        self.bot_open_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn is_current_bot_open(&self, open_gen: u64) -> bool {
        self.bot_open_gen.load(Ordering::Acquire) == open_gen
    }

    pub(crate) fn approve_attachment_paths(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut guard = self
            .approved_attachments
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for raw in paths {
            let Ok(canonical) = std::fs::canonicalize(&raw) else {
                continue;
            };
            if !canonical.is_file() {
                continue;
            }
            if guard.len() >= MAX_APPROVED_ATTACHMENTS
                && !guard.contains(&canonical)
                && let Some(evict) = guard.iter().next().cloned()
            {
                guard.remove(&evict);
            }
            guard.insert(canonical);
        }
    }

    pub(crate) fn is_attachment_path_approved(&self, path: &Path) -> bool {
        let Ok(canonical) = std::fs::canonicalize(path) else {
            return false;
        };
        self.approved_attachments
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&canonical)
    }

    pub(crate) fn clear_approved_attachments(&self) {
        self.approved_attachments
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn approve_download_directory(&self, raw: &Path) {
        let normalized = host::fs::normalize_lexical(raw);
        if !normalized.is_absolute() {
            return;
        }
        let target = std::fs::canonicalize(&normalized).unwrap_or(normalized);
        let mut guard = self
            .approved_download_dirs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_APPROVED_DOWNLOAD_DIRS
            && !guard.contains(&target)
            && let Some(evict) = guard.iter().next().cloned()
        {
            guard.remove(&evict);
        }
        guard.insert(target);
    }

    pub(crate) fn is_download_directory_approved(&self, path: &Path) -> bool {
        let normalized = host::fs::normalize_lexical(path);
        let canonical = std::fs::canonicalize(&normalized).ok();
        let guard = self
            .approved_download_dirs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains(&normalized) || canonical.as_ref().is_some_and(|c| guard.contains(c))
    }

    pub(crate) fn clear_approved_download_directories(&self) {
        self.approved_download_dirs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn attach_bot_stream(
        self: &Arc<Self>,
        session: &ActiveSession,
        bot_id: proto::BotId,
    ) -> proto::cancel::CancelToken {
        let mut old_to_cancel = None;
        let cancel = {
            let mut guard = self
                .active_bot_stream
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.as_ref()
                && existing.session_gen == session.generation
                && !existing.cancel.is_cancelled()
            {
                existing.set_target(bot_id);
                existing.cancel.clone()
            } else {
                let handle = crate::runtime::bot::spawn_bot_stream(
                    Arc::clone(self),
                    session.client.clone(),
                    session.generation,
                    &session.cancel,
                    bot_id,
                );
                let cancel = handle.cancel.clone();
                old_to_cancel = guard.replace(handle);
                cancel
            }
        };
        if let Some(old) = old_to_cancel {
            old.cancel();
        }
        cancel
    }

    pub(crate) fn has_active_bot_stream_for(
        &self,
        session_gen: u64,
        bot_id: &proto::BotId,
    ) -> bool {
        self.active_bot_stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|stream| {
                stream.session_gen == session_gen
                    && !stream.cancel.is_cancelled()
                    && stream.is_targeting(bot_id)
            })
    }

    pub(crate) fn stop_active_bot_stream(&self) {
        let prev = self
            .active_bot_stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(old) = prev {
            old.cancel();
        }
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
    pub(crate) shared: Arc<SharedRuntime>,
}

impl HomieRuntime {
    /// Constructs a [`HomieRuntime`] with explicit sidecar binary discovery paths injected by the
    /// executable host or test harness.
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
                session_generation: None,
                answer_generation: 0,
                connection,
                transport: None,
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
                bubbles: Vec::new(),
                bubble_suppressed: false,
                blob_uploads: BTreeMap::new(),
            }),
            session: RwLock::new(None),
            active_bot_stream: std::sync::Mutex::new(None),
            workspace: tokio::sync::Mutex::new(WorkspaceSupervisor::default()),
            events_tx,
            workspace_bin_override,
            current_exe_dir,
            next_bubble_seq: AtomicU64::new(0),
            next_cue_seq: AtomicU64::new(0),
            next_upload_seq: AtomicU64::new(0),
            session_gen: AtomicU64::new(0),
            bot_open_gen: AtomicU64::new(0),
            approved_attachments: RwLock::new(HashSet::new()),
            approved_download_dirs: RwLock::new(HashSet::new()),
            blob_upload_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_UPLOADS)),
        });

        Self { shared }
    }

    /// Registers user-picked or user-dropped local file paths in the runtime's attachment
    /// allowlist so `send_message`, `spawn_bot`, and `talk_bot` never read arbitrary unapproved
    /// paths supplied by webview JavaScript.
    pub fn approve_attachment_paths(&self, paths: impl IntoIterator<Item = PathBuf>) {
        self.shared.approve_attachment_paths(paths);
    }

    /// Returns `true` when `path` was explicitly approved via native file picking or OS drag-drop.
    #[must_use]
    pub fn is_attachment_path_approved(&self, path: &Path) -> bool {
        self.shared.is_attachment_path_approved(path)
    }

    /// Registers a user-picked local directory in the runtime's download-directory allowlist so
    /// `patch_settings` never accepts arbitrary unpicked filesystem paths from webview JavaScript.
    pub fn approve_download_directory(&self, path: &Path) {
        self.shared.approve_download_directory(path);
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
        let _ = self.shared.next_bot_open_gen();
        self.shared.clear_approved_attachments();
        self.shared.clear_approved_download_directories();
        self.shared.cancel_and_clear_blob_uploads();
        self.shared.stop_active_bot_stream();
        let old = self
            .shared
            .session
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(session) = old {
            session.cancel.cancel();
        }
        let (ws_state, machine_snap, avatar_snap) = {
            let mut ws = self.shared.workspace.lock().await;
            let ws_state = ws.stop().await;
            let (machine_snap, avatar_snap) = {
                let mut guard = self.shared.write_state();
                guard.workspace_state = ws_state.clone();
                guard.session_generation = None;
                if guard.active_machine.is_some() {
                    guard.connection = ConnectionState::Offline;
                }
                guard.transport = None;
                guard.chat.clear_stream();
                (guard.machine_snapshot(), guard.avatar_intent())
            };
            (ws_state, machine_snap, avatar_snap)
        };
        self.shared.emit(HomieEvent::WorkspaceChanged(ws_state));
        self.shared.emit(HomieEvent::MachineChanged(machine_snap));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
    }

    // -----------------------------------------------------------------------
    // Internal session orchestration shared across domain modules
    // -----------------------------------------------------------------------

    pub(crate) fn active_session(&self) -> Result<ActiveSession> {
        self.shared
            .session
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or(HomieError::NotConnected)
    }

    /// A delayed renderer action can only use the generation that issued it.
    /// Authorization for a particular operation belongs to its own plane.
    fn bound_session(&self, expected: Option<&str>) -> Result<ActiveSession> {
        let session = self.active_session()?;
        if expected.is_some_and(|id| id != session.generation.to_string())
            || !self.shared.is_current_session(session.generation)
            || session.cancel.is_cancelled()
        {
            return Err(HomieError::NotConnected);
        }
        Ok(session)
    }

    fn control_session(&self, expected: Option<&str>) -> Result<ActiveSession> {
        let session = self.bound_session(expected)?;
        if !session.planes.control {
            return Err(HomieError::InvalidArgument(
                "This operation requires Control access".into(),
            ));
        }
        Ok(session)
    }

    pub(crate) fn launch_session(
        &self,
        loaded: &LoadedMachine,
        initial_since_id: u64,
    ) -> Result<()> {
        // Failed setup must leave the working session intact. A competing
        // switch or disconnect invalidates this attempt before publication.
        let current = self.shared.session_gen.load(Ordering::Acquire);
        let generation = current + 1;
        let (mut new_session, data_rx) = prepare_session(&self.shared, loaded, generation)?;
        let (active, machines) = self.shared.store.list_machine_summaries()?;
        if active.as_deref() != Some(loaded.name.as_str()) {
            return Err(HomieError::NotConnected);
        }
        let mut reused_generation = None;
        let previous = {
            let mut slot = self
                .shared
                .session
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.shared
                .session_gen
                .compare_exchange(current, generation, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| HomieError::NotConnected)?;
            if let Some(old) = slot.as_ref()
                && old.choice_scope == new_session.choice_scope
                && old.planes == new_session.planes
                && !old.cancel.is_cancelled()
            {
                // Only local computation and revision locks survive. All RPCs,
                // attachment grants and action confirmations remain generation-bound.
                new_session.answers = Arc::clone(&old.answers);
                reused_generation = Some(old.generation);
            }
            slot.replace(new_session.clone())
        };
        let _ = self.shared.next_bot_open_gen();
        self.shared.stop_active_bot_stream();
        if let Some(old) = previous {
            old.cancel.cancel();
            self.shared
                .fail_prior_session_blob_uploads(generation, "会话已重连，请点击重试重新上传附件");
        }

        let (machine_snap, avatar_snap, retained_chat, retained_thread) = {
            let mut guard = self.shared.write_state();
            if !self.shared.is_current_session(generation) {
                return Err(HomieError::NotConnected);
            }
            // Publish retained history without stale tickets before background hydration.
            let retained_chat = guard.session_generation.is_some().then(|| {
                guard.chat.clear_attachment_urls();
                guard.chat.snapshot()
            });
            let retained_thread = guard.bots.active_open_thread_mut().map(|thread| {
                thread.clear_attachment_urls();
                thread.snapshot()
            });
            guard.active_machine = active;
            if reused_generation.is_none() || reused_generation != guard.session_generation {
                guard.answer_generation = generation;
            }
            guard.session_generation = Some(generation);
            guard.machines = machines;
            guard.connection = ConnectionState::Reconnecting;
            guard.transport = None;
            guard.last_machine_error = None;
            guard
                .chat
                .set_self_source_id(Some(new_session.source_id.clone()));
            (
                guard.machine_snapshot(),
                guard.avatar_intent(),
                retained_chat,
                retained_thread,
            )
        };
        self.shared.emit(HomieEvent::MachineChanged(machine_snap));
        if let Some(chat) = retained_chat {
            self.shared.emit(HomieEvent::ChatChanged(chat));
        }
        if let Some(thread) = retained_thread {
            self.shared
                .emit(HomieEvent::BotThreadChanged(Some(Box::new(thread))));
        }
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));

        // Spawn background WS loops strictly AFTER publishing `Reconnecting` and installing
        // `ActiveSession` so fast localhost connects can never be overwritten back to Reconnecting.
        start_session_tasks(&self.shared, &new_session, initial_since_id, data_rx);
        Ok(())
    }

    pub(crate) async fn stop_active_session_and_workspace(&self) {
        self.shared.session_gen.fetch_add(1, Ordering::AcqRel);
        let _ = self.shared.next_bot_open_gen();
        self.shared.clear_approved_attachments();
        self.shared.clear_approved_download_directories();
        self.shared.cancel_and_clear_blob_uploads();
        self.shared.stop_active_bot_stream();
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
            let ws_state = ws.stop().await;
            self.shared.write_state().workspace_state = ws_state.clone();
            ws_state
        };
        self.shared.emit(HomieEvent::WorkspaceChanged(ws_state));
    }

    pub(crate) async fn switch_active_session(
        &self,
        loaded: &LoadedMachine,
    ) -> Result<MachineSnapshot> {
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
        self.shared.emit(HomieEvent::BotThreadChanged(None));
        self.shared.emit(HomieEvent::ExtensionChanged(ext_snap));

        if let Err(err) = self.launch_session(loaded, 0) {
            let summaries = self.shared.store.list_machine_summaries().ok();
            let (machine_snap, avatar_snap) = {
                let mut guard = self.shared.write_state();
                if let Some((active, machines)) = summaries {
                    guard.active_machine = active;
                    guard.machines = machines;
                }
                guard.connection = if guard.active_machine.is_some() {
                    ConnectionState::Offline
                } else {
                    ConnectionState::Unpaired
                };
                guard.transport = None;
                guard.last_machine_error = Some(err.to_string());
                (guard.machine_snapshot(), guard.avatar_intent())
            };
            self.shared.emit(HomieEvent::MachineChanged(machine_snap));
            self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
            return Err(err);
        }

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
}
