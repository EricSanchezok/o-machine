// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared Tauri managed application state wrapping [`o_machine_homie_core::HomieRuntime`]
//! and active native drag coordination.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use o_machine_homie_core::contract::{HomieEvent, PetOverlayState};
use o_machine_homie_core::{HomieLayout, HomieRuntime};
use tauri::{AppHandle, Emitter as _};
use tokio::sync::broadcast::error::RecvError;

use crate::oauth::OAuthLoopbackRegistry;

/// Managed generation and window ownership tracker for native 120Hz OS-cursor dragging.
#[derive(Debug, Default)]
pub struct DesktopDragState {
    active_gen: AtomicU64,
    active_label: Mutex<Option<String>>,
}

impl DesktopDragState {
    /// Begins a new native drag session for `window_label` and returns its unique generation token.
    pub fn begin(&self, window_label: &str) -> u64 {
        let generation = self
            .active_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        if let Ok(mut guard) = self.active_label.lock() {
            *guard = Some(window_label.to_owned());
        }
        generation
    }

    /// Returns `true` if `generation` is still the active drag session.
    #[inline]
    pub fn is_current(&self, generation: u64) -> bool {
        self.active_gen.load(Ordering::Acquire) == generation
    }

    /// Clears the active window label when `generation` finishes naturally.
    pub fn finish_if_current(&self, generation: u64) {
        if self.is_current(generation)
            && let Ok(mut guard) = self.active_label.lock()
        {
            *guard = None;
        }
    }

    /// Cancels any active drag session, returning `(label, generation)` if one was active.
    pub fn cancel(&self) -> Option<(String, u64)> {
        let prev_gen = self.active_gen.fetch_add(1, Ordering::AcqRel);
        let label = self.active_label.lock().ok().and_then(|mut g| g.take());
        label.map(|l| (l, prev_gen))
    }

    /// Returns `true` if `window_label` currently owns an in-flight native drag session.
    pub fn is_active_for(&self, window_label: &str) -> bool {
        self.active_label
            .lock()
            .is_ok_and(|guard| guard.as_deref() == Some(window_label))
    }

    /// Cancels the active drag session ONLY if it belongs to `window_label`.
    pub fn cancel_for(&self, window_label: &str) -> Option<(String, u64)> {
        if self.is_active_for(window_label) {
            self.cancel()
        } else {
            None
        }
    }
}

/// Single-source transient overlay state and satellite hide-generation guards for `pet-tray` & `pet-bubble`.
#[derive(Debug, Default)]
pub struct PetOverlayController {
    /// Authoritative overlay state broadcast identically to `pet`, `pet-tray`, and `pet-bubble`.
    pub state: PetOverlayState,
    /// Last seen top bubble ID so incoming replies automatically unfold `pet-bubble`.
    pub last_top_bubble_id: Option<String>,
    /// Monotonic generation bumped on every `pet-tray` open/close transition.
    pub tray_gen: u64,
    /// Monotonic generation bumped on every `pet-bubble` show/hide transition.
    pub bubble_gen: u64,
    /// `true` while `pet-bubble` is logically active and should remain visible.
    pub bubble_visible: bool,
    /// `true` while Box 1 (`pet`) is being dragged so satellites stay cleanly hidden.
    pub dragging_hidden: bool,
}

/// Managed desktop application state injected into Tauri IPC commands and window event handlers.
#[derive(Debug, Clone)]
pub struct HomieAppState {
    runtime: HomieRuntime,
    drag_state: Arc<DesktopDragState>,
    panel_open: Arc<AtomicBool>,
    panel_frontmost: Arc<AtomicBool>,
    pet_overlay: Arc<Mutex<PetOverlayController>>,
    oauth_loopback: Arc<OAuthLoopbackRegistry>,
}

impl HomieAppState {
    /// Initializes a new [`HomieAppState`] with explicit environment-resolved paths injected by
    /// the desktop binary entrypoint.
    pub fn new(
        homie_dir: PathBuf,
        workspace_bin_override: Option<PathBuf>,
        current_exe_dir: Option<PathBuf>,
    ) -> Self {
        let layout = HomieLayout::new(homie_dir);
        let runtime = HomieRuntime::with_options(layout, workspace_bin_override, current_exe_dir);
        Self {
            runtime,
            drag_state: Arc::new(DesktopDragState::default()),
            panel_open: Arc::new(AtomicBool::new(false)),
            panel_frontmost: Arc::new(AtomicBool::new(false)),
            pet_overlay: Arc::new(Mutex::new(PetOverlayController::default())),
            oauth_loopback: Arc::new(OAuthLoopbackRegistry::default()),
        }
    }

    /// Borrows the underlying pure-Rust [`HomieRuntime`].
    #[inline]
    pub const fn runtime(&self) -> &HomieRuntime {
        &self.runtime
    }

    /// Borrows the managed native drag coordinator.
    #[inline]
    pub const fn drag_state(&self) -> &Arc<DesktopDragState> {
        &self.drag_state
    }

    /// Borrows the managed ephemeral `127.0.0.1` OAuth loopback callback registry.
    #[inline]
    pub const fn oauth_loopback(&self) -> &Arc<OAuthLoopbackRegistry> {
        &self.oauth_loopback
    }

    /// Returns a cloned snapshot of the current single-source [`PetOverlayState`].
    pub fn pet_overlay_snapshot(&self) -> PetOverlayState {
        self.pet_overlay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            .clone()
    }

    /// Mutates or inspects the managed [`PetOverlayController`] under a single lock.
    pub fn with_pet_overlay<R>(&self, f: impl FnOnce(&mut PetOverlayController) -> R) -> R {
        let mut guard = self
            .pet_overlay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// Updates the tracked Box 2 (`panel`) visibility flag, returning `true` only when the state
    /// actually transitioned so callers avoid emitting duplicate `EVENT_WINDOW_PANEL_STATE` events.
    #[inline]
    pub fn record_panel_open(&self, open: bool) -> bool {
        self.panel_open.swap(open, Ordering::AcqRel) != open
    }

    /// Records whether Box 2 (`panel`) is currently active/frontmost relative to external OS apps
    /// (transitions to `pet`/`pet-tray` within Homie keep this `true`; switching to another app
    /// or minimizing/hiding resets it to `false`).
    #[inline]
    pub fn set_panel_frontmost(&self, frontmost: bool) {
        self.panel_frontmost.store(frontmost, Ordering::Release);
    }

    /// Returns whether Box 2 (`panel`) is currently considered frontmost relative to external apps.
    #[inline]
    pub fn is_panel_frontmost(&self) -> bool {
        self.panel_frontmost.load(Ordering::Acquire)
    }

    /// Subscribes to [`HomieRuntime::subscribe`] and spawns the single event-bridge task that
    /// forwards every [`HomieEvent`] 1:1 to all webview windows (and keeps `pet-bubble` synced
    /// with live replies/streaming), then starts the runtime.
    pub fn start_background_bridge(&self, app: AppHandle) {
        let mut rx = self.runtime.subscribe();
        let emit_app = app;
        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let sync_bubble = matches!(
                            event,
                            HomieEvent::AvatarChanged(_) | HomieEvent::ChatChanged(_)
                        );
                        emit_homie_event(&emit_app, &event);
                        if sync_bubble {
                            crate::windows::sync_pet_bubble_from_runtime(&emit_app);
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "desktop event forwarder lagged behind runtime");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });

        let runtime = self.runtime.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = runtime.start().await {
                tracing::warn!(error = %err, "homie runtime startup encountered an error");
            }
        });
    }

    /// Synchronously executes [`HomieRuntime::shutdown`] during application exit so WebSocket
    /// sessions and any bundled `oms-ext-workspace` sidecar terminate cleanly.
    pub fn shutdown_blocking(&self) {
        let runtime = self.runtime.clone();
        tauri::async_runtime::block_on(async move {
            runtime.shutdown().await;
        });
    }
}

fn emit_homie_event(app: &AppHandle, event: &HomieEvent) {
    let channel = event.ipc_name();
    let res = match event {
        HomieEvent::MachineChanged(payload) => app.emit(channel, payload),
        HomieEvent::ChatChanged(payload) => app.emit(channel, payload),
        HomieEvent::BotChanged(payload) => app.emit(channel, payload),
        HomieEvent::ExtensionChanged(payload) => app.emit(channel, payload),
        HomieEvent::ExtensionSignal(payload) => app.emit(channel, payload),
        HomieEvent::WorkspaceChanged(payload) => app.emit(channel, payload),
        HomieEvent::AvatarChanged(payload) => app.emit(channel, payload),
        HomieEvent::SettingsChanged(payload) => app.emit(channel, payload),
        HomieEvent::OracleChanged(payload) => app.emit(channel, payload),
    };
    if let Err(err) = res {
        tracing::warn!(channel, error = %err, "failed to emit runtime event to webviews");
    }
}
