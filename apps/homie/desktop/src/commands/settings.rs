// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for desktop preferences, pairing, and two-window focus control.

use o_machine_homie_core::contract::{
    EVENT_AVATAR_INTENT_CHANGED, EVENT_SETTINGS_CHANGED, PairInput, SettingsSnapshot,
    SettingsUpdateInput,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::{AppHandle, Emitter as _, State};

use crate::app::HomieAppState;
use crate::commands::map_err;
use crate::windows;

/// Returns the current [`SettingsSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_settings_get_snapshot(state: State<'_, HomieAppState>) -> SettingsSnapshot {
    state.runtime().settings_snapshot()
}

/// Applies desktop preference updates and broadcasts refreshed snapshots to both windows.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_settings_update(
    app: AppHandle,
    state: State<'_, HomieAppState>,
    patch: SettingsUpdateInput,
) -> SettingsSnapshot {
    let settings = state.runtime().update_settings(&patch);
    let intent = state.runtime().avatar_intent();
    let _ = app.emit(EVENT_SETTINGS_CHANGED, &settings);
    let _ = app.emit(EVENT_AVATAR_INTENT_CHANGED, &intent);
    settings
}

/// Pairs Homie with an O-Machine server (Phase 1 implementation seam).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_pair_machine(
    state: State<'_, HomieAppState>,
    input: PairInput,
) -> Result<SettingsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .pair_machine(&input)
        .map_err(|err| map_err(&err))
}

/// Shows and focuses Box 2 (`panel`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_open_panel(app: AppHandle) {
    windows::focus_panel(&app);
}

/// Hides Box 2 (`panel`) back to background/tray.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_hide_panel(app: AppHandle) {
    windows::hide_panel(&app);
}
