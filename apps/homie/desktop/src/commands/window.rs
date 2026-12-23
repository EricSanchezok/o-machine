// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 8 (`window`): OS-level Pet & Panel window visibility, edge-docking,
//! dragging, and native menu.

use o_machine_homie_core::contract::{
    PanelWindowState, PetOverlayState, PetSatelliteKind, PetTrayMode, WindowDragOutcome,
    WindowPickDirectoryInput,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::{AppHandle, Manager as _, WebviewWindow};

use crate::{app::HomieAppState, drag, menu, windows};

/// Returns the current live visibility state of Box 2 (`panel`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_panel_state(app: AppHandle) -> PanelWindowState {
    windows::panel_window_state(&app)
}

/// Shows and focuses Box 2 (`panel`), anchored smartly beside Box 1 (`pet`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_open_panel(app: AppHandle) {
    windows::open_panel_near_pet(&app);
}

/// Hides Box 2 (`panel`) back to background/tray.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_hide_panel(app: AppHandle) {
    windows::hide_panel(&app);
}

/// Toggles Box 2 (`panel`) open or closed cleanly, returning its updated [`PanelWindowState`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_toggle_panel(app: AppHandle) -> PanelWindowState {
    windows::toggle_panel_visibility(&app)
}

/// Reports whether Box 2 (`panel`) is currently displaying the primary `chat` view so Pet
/// suppresses duplicate bubbles while keeping all live avatar animations active.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_set_panel_chat_active(app: AppHandle, active: bool) {
    windows::set_panel_chat_active(&app, active);
}

/// Toggles Box 1 (`pet`) half-peek edge docking against the nearest horizontal monitor edge.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_toggle_pet_dock(app: AppHandle) {
    windows::toggle_pet_dock(&app);
}

/// Returns the current single-source [`PetOverlayState`] for `pet`, `pet-tray`, and `pet-bubble`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_pet_overlay_state(app: AppHandle) -> PetOverlayState {
    windows::pet_overlay_state(&app)
}

/// Transitions `pet-tray` (`closed` | `actions` | `composer`) without resizing or moving `pet`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_set_pet_tray(app: AppHandle, tray: PetTrayMode) -> PetOverlayState {
    windows::set_pet_tray(&app, tray)
}

/// Opens `pet-tray` directly into `composer` mode, immediately staging any approved file paths
/// for background compression & upload.
#[tauri::command]
pub(crate) async fn homie_window_open_pet_composer(
    app: AppHandle,
    attachments: Vec<String>,
) -> PetOverlayState {
    let session = app
        .state::<HomieAppState>()
        .runtime()
        .machine_snapshot()
        .session;
    windows::open_pet_composer(&app, session, attachments).await
}

/// Opens a native OS file picker for Panel composers and registers selected paths in Rust.
#[tauri::command]
pub(crate) async fn homie_window_pick_files(app: AppHandle) -> Vec<String> {
    windows::pick_panel_files(&app).await
}

/// Opens a native OS directory picker and registers the selected directory in Rust's download allowlist.
#[tauri::command]
pub(crate) async fn homie_window_pick_directory(
    app: AppHandle,
    input: Option<WindowPickDirectoryInput>,
) -> Option<String> {
    windows::pick_directory(&app, input.unwrap_or_default()).await
}

/// Opens a native OS file picker for `PetMiniComposer` while suspending `pet-tray` blur auto-close.
#[tauri::command]
pub(crate) async fn homie_window_pick_pet_files(app: AppHandle) -> PetOverlayState {
    windows::pick_pet_files(&app).await
}

/// Removes and cancels one staged Pet upload (`Some(upload_id)`) or clears all (`None`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_clear_pet_attachments(
    app: AppHandle,
    upload_id: Option<String>,
) -> PetOverlayState {
    windows::clear_pet_attachments(&app, upload_id)
}

/// Folds (`true`) or unfolds (`false`) active bubbles between `pet-bubble` and Homie's unread badge.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_set_pet_bubble_folded(app: AppHandle, folded: bool) -> PetOverlayState {
    windows::set_pet_bubble_folded(&app, folded)
}

/// Hides a companion satellite window (`tray` | `bubble`) once its exit animation finishes.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_hide_pet_satellite(app: AppHandle, kind: PetSatelliteKind) {
    windows::hide_pet_satellite(&app, kind);
}

/// Displays Homie's native OS right-click context menu anchored to Box 1 (`pet`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_show_pet_menu(app: AppHandle) {
    menu::show_pet_context_menu(&app);
}

/// Tracks a native 120Hz OS-cursor drag on the calling window until mouse button release.
#[tauri::command]
pub(crate) async fn homie_window_track_drag(
    app: AppHandle,
    window: WebviewWindow,
) -> WindowDragOutcome {
    drag::track_window_drag(app, window).await
}

/// Explicitly stops any active native OS-cursor drag.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_stop_drag(app: AppHandle) {
    drag::cancel_active_drag(&app, "js_stop");
}

/// Opens a validated `http://` or `https://` URL in the user's default OS browser.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_open_external_url(
    app: AppHandle,
    url: String,
) -> Result<(), HomieErrorPayload> {
    windows::open_external_url(&app, &url)
}

/// Reveals a validated file or opens the active downloads directory in the native OS file manager.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_window_reveal_path(
    app: AppHandle,
    path: String,
) -> Result<(), HomieErrorPayload> {
    windows::reveal_path(&app, &path)
}
