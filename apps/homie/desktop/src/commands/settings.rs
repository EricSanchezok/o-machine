// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 7 (`settings`): persisted desktop preferences and OS side-effects.

use o_machine_homie_core::contract::{SettingsPatchInput, SettingsSnapshot};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::{AppHandle, State};

use crate::app::HomieAppState;
use crate::commands::map_err;
use crate::{shortcuts, windows};

/// Returns the current [`SettingsSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_settings_snapshot(state: State<'_, HomieAppState>) -> SettingsSnapshot {
    state.runtime().settings_snapshot()
}

/// Applies and persists desktop preference updates, syncing OS-level window/shortcut/autostart state.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_settings_patch(
    app: AppHandle,
    state: State<'_, HomieAppState>,
    patch: SettingsPatchInput,
) -> Result<SettingsSnapshot, HomieErrorPayload> {
    let updated = state
        .runtime()
        .patch_settings(&patch)
        .map_err(|err| map_err(&err))?;

    if let Some(always_on_top) = patch.pet_always_on_top {
        windows::apply_pet_always_on_top(&app, always_on_top);
    }
    if patch.avatar_size.is_some() {
        windows::sync_pet_size(&app);
    }
    if patch.dnd.is_some() {
        windows::sync_pet_bubble_from_runtime(&app);
    }
    if patch.wake_shortcut.is_some() {
        shortcuts::register_wake_shortcut(&app, &updated.preferences.wake_shortcut);
    }
    #[cfg(desktop)]
    if let Some(launch_at_login) = patch.launch_at_login {
        use tauri_plugin_autostart::ManagerExt as _;
        let autolaunch = app.autolaunch();
        let res = if launch_at_login {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        if let Err(err) = res {
            tracing::warn!(
                launch_at_login,
                error = %err,
                "failed to synchronize OS autostart registration"
            );
        }
    }

    Ok(updated)
}
