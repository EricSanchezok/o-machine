// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 8 (`window`): OS-level Pet & Panel window visibility, tray geometry,
//! edge-docking, dragging, and native menu.

use o_machine_homie_core::contract::WindowDragOutcome;
use tauri::{AppHandle, WebviewWindow};

use crate::{drag, menu, windows};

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

/// Toggles Box 1 (`pet`) half-peek edge docking against the nearest horizontal monitor edge.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_toggle_pet_dock(app: AppHandle) {
    windows::toggle_pet_dock(&app);
}

/// Dynamically expands or collapses Box 1 (`pet`)'s bottom micro-interaction tray.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_set_pet_tray(app: AppHandle, expanded: bool) {
    windows::set_pet_tray_expanded(&app, expanded);
}

/// Displays Homie's native OS right-click context menu anchored to Box 1 (`pet`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_show_pet_menu(app: AppHandle) {
    menu::show_pet_context_menu(&app);
}

/// Tracks a native 120Hz OS-cursor drag on the calling window until mouse button release.
#[tauri::command]
pub async fn homie_window_track_drag(app: AppHandle, window: WebviewWindow) -> WindowDragOutcome {
    drag::track_window_drag(app, window).await
}

/// Explicitly stops any active native OS-cursor drag.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_stop_drag(app: AppHandle) {
    drag::cancel_active_drag(&app, "js_stop");
}
