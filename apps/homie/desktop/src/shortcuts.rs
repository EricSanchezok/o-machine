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
///
/// If registering the new shortcut fails and `fallback_accelerator` is provided, restores the
/// prior binding before returning the registration error so persisted settings stay truthful.
#[cfg(desktop)]
pub(crate) fn register_wake_shortcut(
    app: &AppHandle,
    accelerator: &str,
    fallback_accelerator: Option<&str>,
) -> Result<(), String> {
    let trimmed = accelerator.trim();
    if trimmed.is_empty() {
        return Err("wake shortcut must not be empty".to_owned());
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
        if let Some(prev) = fallback_accelerator
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && prev != trimmed
            && let Err(restore_err) = manager.on_shortcut(prev, |app_handle, _shortcut, event| {
                if event.state() == ShortcutState::Pressed {
                    windows::toggle_pet_composer(app_handle);
                }
            })
        {
            tracing::warn!(
                shortcut = %prev,
                error = %restore_err,
                "failed to restore previous global wake shortcut"
            );
        }
        return Err(format!("无法注册全局唤醒快捷键 '{trimmed}'：{err}"));
    }
    Ok(())
}

/// No-op placeholder on non-desktop targets.
#[cfg(not(desktop))]
pub(crate) fn register_wake_shortcut(
    _app: &AppHandle,
    _accelerator: &str,
    _fallback_accelerator: Option<&str>,
) -> Result<(), String> {
    Ok(())
}
