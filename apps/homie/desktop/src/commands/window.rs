// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 8 (`window`): OS-level Pet & Panel window visibility and focus.

use tauri::AppHandle;

use crate::windows;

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

/// Toggles Box 1 (`pet`) visibility.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_window_toggle_pet(app: AppHandle) {
    windows::toggle_pet(&app);
}
