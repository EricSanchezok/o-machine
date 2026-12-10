// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared Tauri managed application state wrapping [`o_machine_homie_core::HomieRuntime`],
//! dynamic Pet tray geometry state, and active native drag coordination.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use o_machine_homie_core::contract::HomieEvent;
use o_machine_homie_core::{HomieLayout, HomieRuntime};
use tauri::{AppHandle, Emitter as _};
use tokio::sync::broadcast::error::RecvError;

#[derive(Debug, Default)]
struct PetLayoutInner {
    expanded: bool,
    compact_anchor: Option<(f64, f64)>,
}

/// Managed layout state tracking Box 1 (`pet`)'s dynamic compact ↔ expanded micro-interaction tray.
#[derive(Debug, Default)]
pub struct DesktopPetLayoutState {
    inner: Mutex<PetLayoutInner>,
}

impl DesktopPetLayoutState {
    /// Returns `true` while Box 1 (`pet`)'s bottom micro-interaction tray is currently expanded.
    pub fn is_expanded(&self) -> bool {
        self.inner.lock().is_ok_and(|guard| guard.expanded)
    }

    /// Marks the tray expanded and records `compact_anchor` (`(x, y)` before expansion).
    /// Returns `true` only on a genuine `false -> true` transition.
    pub fn mark_expanded(&self, compact_anchor: (f64, f64)) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        if guard.expanded {
            return false;
        }
        guard.expanded = true;
        guard.compact_anchor = Some(compact_anchor);
        true
    }

    /// Marks the tray collapsed and returns the saved compact `(x, y)` anchor if previously expanded.
    pub fn take_collapsed(&self) -> Option<(f64, f64)> {
        let Ok(mut guard) = self.inner.lock() else {
            return None;
        };
        if !guard.expanded {
            return None;
        }
        guard.expanded = false;
        guard.compact_anchor.take()
    }

    /// Resets layout tracking to compact resting state (used on startup normalization).
    pub fn reset_compact(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.expanded = false;
            guard.compact_anchor = None;
        }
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
    pet_layout: Arc<DesktopPetLayoutState>,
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
            pet_layout: Arc::new(DesktopPetLayoutState::default()),
            drag_state: Arc::new(DesktopDragState::default()),
        }
    }

    /// Borrows the underlying pure-Rust [`HomieRuntime`].
    #[inline]
    pub const fn runtime(&self) -> &HomieRuntime {
        &self.runtime
    }

    /// Borrows the managed Pet tray geometry tracker.
    #[inline]
    pub fn pet_layout(&self) -> &DesktopPetLayoutState {
        &self.pet_layout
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
