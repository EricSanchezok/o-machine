// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared Tauri managed application state wrapping [`o_machine_homie_core::HomieRuntime`],
//! desktop window focus-handoff tracking, and active native drag coordination.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use o_machine_homie_core::contract::HomieEvent;
use o_machine_homie_core::{HomieLayout, HomieRuntime};
use tauri::{AppHandle, Emitter as _};
use tokio::sync::broadcast::error::RecvError;

const DIRECT_FOCUS_HANDOFF_WINDOW: Duration = Duration::from_millis(400);

/// Managed focus-handoff tracker for deciding whether clicking `pet` should hide `panel` or bring
/// it cleanly to the front.
#[derive(Debug, Default)]
pub struct DesktopWindowState {
    panel_was_front_before_pet: AtomicBool,
    panel_last_blurred_at: Mutex<Option<Instant>>,
}

impl DesktopWindowState {
    /// Records a focus transition on Box 2 (`panel`).
    pub fn record_panel_focus(&self, focused: bool) {
        if focused {
            self.panel_was_front_before_pet
                .store(false, Ordering::Relaxed);
            if let Ok(mut guard) = self.panel_last_blurred_at.lock() {
                *guard = None;
            }
        } else if let Ok(mut guard) = self.panel_last_blurred_at.lock() {
            *guard = Some(Instant::now());
        }
    }

    /// Records a focus transition on Box 1 (`pet`), detecting immediate focus handoff from `panel`.
    pub fn record_pet_focus(&self, focused: bool) {
        if focused {
            let handed_off_from_panel = self
                .panel_last_blurred_at
                .lock()
                .ok()
                .and_then(|guard| *guard)
                .is_some_and(|blurred_at| blurred_at.elapsed() <= DIRECT_FOCUS_HANDOFF_WINDOW);
            self.panel_was_front_before_pet
                .store(handed_off_from_panel, Ordering::Relaxed);
        }
    }

    /// Atomically consumes and returns whether `panel` was active immediately before `pet` gained focus.
    pub fn take_panel_was_front(&self) -> bool {
        self.panel_was_front_before_pet
            .swap(false, Ordering::Relaxed)
    }
}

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

    /// Cancels the active drag session ONLY if it belongs to `window_label`.
    pub fn cancel_for(&self, window_label: &str) -> Option<(String, u64)> {
        let matches = self
            .active_label
            .lock()
            .is_ok_and(|guard| guard.as_deref() == Some(window_label));
        if matches { self.cancel() } else { None }
    }
}

/// Managed desktop application state injected into Tauri IPC commands and window event handlers.
#[derive(Debug, Clone)]
pub struct HomieAppState {
    runtime: HomieRuntime,
    window_state: Arc<DesktopWindowState>,
    drag_state: Arc<DesktopDragState>,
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
        Self {
            runtime: HomieRuntime::with_options(layout, workspace_bin_override, current_exe_dir),
            window_state: Arc::new(DesktopWindowState::default()),
            drag_state: Arc::new(DesktopDragState::default()),
        }
    }

    /// Borrows the underlying pure-Rust [`HomieRuntime`].
    #[inline]
    pub const fn runtime(&self) -> &HomieRuntime {
        &self.runtime
    }

    /// Borrows the managed window focus-handoff state.
    #[inline]
    pub fn window_state(&self) -> &DesktopWindowState {
        &self.window_state
    }

    /// Borrows the managed native drag coordinator.
    #[inline]
    pub const fn drag_state(&self) -> &Arc<DesktopDragState> {
        &self.drag_state
    }

    /// Subscribes to [`HomieRuntime::subscribe`] and spawns the single event-bridge task that
    /// forwards every [`HomieEvent`] 1:1 to both webview windows, then starts the runtime.
    pub fn start_background_bridge(&self, app: AppHandle) {
        let mut rx = self.runtime.subscribe();
        let emit_app = app;
        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => emit_homie_event(&emit_app, &event),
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
        HomieEvent::ChatAttachmentsStaged(payload) => app.emit(channel, payload),
        HomieEvent::BotChanged(payload) => app.emit(channel, payload),
        HomieEvent::ExtensionChanged(payload) => app.emit(channel, payload),
        HomieEvent::ExtensionSignal(payload) => app.emit(channel, payload),
        HomieEvent::WorkspaceChanged(payload) => app.emit(channel, payload),
        HomieEvent::AvatarChanged(payload) => app.emit(channel, payload),
        HomieEvent::SettingsChanged(payload) => app.emit(channel, payload),
    };
    if let Err(err) = res {
        tracing::warn!(channel, error = %err, "failed to emit runtime event to webviews");
    }
}
