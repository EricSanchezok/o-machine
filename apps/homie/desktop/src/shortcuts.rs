// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Global wake shortcut registration and hot-rebinding via `tauri-plugin-global-shortcut`.

use tauri::AppHandle;

#[cfg(desktop)]
use tauri_plugin_global_shortcut::{GlobalShortcutExt as _, ShortcutState};

#[cfg(desktop)]
use crate::windows;

/// Replaces any active global wake shortcut with `accelerator` (e.g. `Alt+Space`), summoning
/// Box 1 (`pet`)'s inline mini composer directly on the desktop.
#[cfg(desktop)]
pub(crate) fn register_wake_shortcut(app: &AppHandle, accelerator: &str) {
    let trimmed = accelerator.trim();
    if trimmed.is_empty() {
        return;
    }
    let manager = app.global_shortcut();
    if let Err(err) = manager.unregister_all() {
        tracing::debug!(error = %err, "failed to clear prior global shortcuts");
    }
    if let Err(err) = manager.on_shortcut(trimmed, |app_handle, _shortcut, event| {
        if event.state() == ShortcutState::Pressed {
            windows::toggle_pet_composer(app_handle);
        }
    }) {
        tracing::warn!(
            shortcut = %trimmed,
            error = %err,
            "failed to register global wake shortcut"
        );
    }
}

/// No-op placeholder on non-desktop targets.
#[cfg(not(desktop))]
pub(crate) fn register_wake_shortcut(_app: &AppHandle, _accelerator: &str) {}
