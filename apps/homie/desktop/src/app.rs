// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared Tauri managed application state wrapping [`o_machine_homie_core::HomieRuntime`]
//! and forwarding its reactive [`HomieEvent`] broadcast stream to both desktop windows.

use std::path::PathBuf;

use o_machine_homie_core::contract::HomieEvent;
use o_machine_homie_core::{HomieLayout, HomieRuntime};
use tauri::{AppHandle, Emitter as _};
use tokio::sync::broadcast::error::RecvError;

/// Managed desktop application state injected into Tauri IPC commands.
#[derive(Debug, Clone)]
pub struct HomieAppState {
    runtime: HomieRuntime,
}

impl HomieAppState {
    /// Initializes a new [`HomieAppState`] rooted at `homie_dir`.
    pub fn new(homie_dir: PathBuf) -> Self {
        let layout = HomieLayout::new(homie_dir);
        Self {
            runtime: HomieRuntime::new(layout),
        }
    }

    /// Borrows the underlying pure-Rust [`HomieRuntime`].
    #[inline]
    pub const fn runtime(&self) -> &HomieRuntime {
        &self.runtime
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
        tracing::debug!(channel, error = %err, "failed to emit runtime event to webviews");
    }
}
