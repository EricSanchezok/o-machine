// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 8 (`window`): OS-level Pet & Panel window visibility, docking, and menu.

use o_machine_homie_core::contract::AvatarIntent;
use tauri::{AppHandle, State};

use crate::app::HomieAppState;
use crate::windows;

/// Shows and focuses Box 2 (`panel`), anchored smartly beside Box 1 (`pet`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_open_panel(app: AppHandle) {
    windows::open_panel_near_pet(&app);
}

/// Hides Box 2 (`panel`) back to background/tray.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_hide_panel(app: AppHandle) {
    windows::hide_panel(&app);
}

/// Toggles Box 1 (`pet`) visibility.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_toggle_pet(app: AppHandle) {
    windows::toggle_pet(&app);
}

/// Snaps or undocks Box 1 (`pet`) relative to the active monitor's left/right work-area edge.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_sync_pet_dock(app: AppHandle, state: State<'_, HomieAppState>) -> AvatarIntent {
    let side = windows::sync_pet_dock(&app);
    // Start in peeking=true right after dragging onto an edge so Homie gently tucks once the
    // pointer leaves the edge band instead of vanishing abruptly under the cursor.
    state.runtime().set_pet_dock(
        side,
        side != o_machine_homie_core::contract::PetDockSide::None,
    )
}

/// Displays Homie's native OS right-click context menu anchored to Box 1 (`pet`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_show_pet_menu(app: AppHandle) {
    windows::show_pet_context_menu(&app);
}
