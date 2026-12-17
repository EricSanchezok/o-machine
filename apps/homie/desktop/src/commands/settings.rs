// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 7 (`settings`): persisted desktop preferences and OS side-effects.

use o_machine_homie_core::contract::{SettingsPatchInput, SettingsSnapshot};
use o_machine_homie_core::error::{HomieError, HomieErrorPayload};
use tauri::{AppHandle, State};

use crate::app::HomieAppState;
use crate::commands::map_err;
use crate::{shortcuts, windows};

/// Returns the current [`SettingsSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_settings_snapshot(state: State<'_, HomieAppState>) -> SettingsSnapshot {
    state.runtime().settings_snapshot()
}

/// Applies and persists desktop preference updates, validating/registering OS-level wake shortcut
/// and autostart state strictly before persisting `settings.toml`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_settings_patch(
    app: AppHandle,
    state: State<'_, HomieAppState>,
    input: SettingsPatchInput,
) -> Result<SettingsSnapshot, HomieErrorPayload> {
    let prev_prefs = state.runtime().settings_snapshot().preferences;
    let mut shortcut_rebound = false;
    if let Some(ref next_shortcut) = input.wake_shortcut {
        let trimmed = next_shortcut.trim();
        if trimmed != prev_prefs.wake_shortcut {
            shortcuts::register_wake_shortcut(&app, trimmed, Some(&prev_prefs.wake_shortcut))
                .map_err(|msg| map_err(&HomieError::InvalidArgument(msg)))?;
            shortcut_rebound = true;
        }
    }

    #[cfg(desktop)]
    let mut autostart_changed = false;
    #[cfg(desktop)]
    if let Some(launch_at_login) = input.launch_at_login
        && launch_at_login != prev_prefs.launch_at_login
    {
        use tauri_plugin_autostart::ManagerExt as _;
        let autolaunch = app.autolaunch();
        let res = if launch_at_login {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        if let Err(err) = res {
            if shortcut_rebound {
                let _ = shortcuts::register_wake_shortcut(&app, &prev_prefs.wake_shortcut, None);
            }
            return Err(map_err(&HomieError::Io(std::io::Error::other(format!(
                "无法更新开机自启动设置：{err}"
            )))));
        }
        autostart_changed = true;
    }

    let updated = match state.runtime().patch_settings(&input) {
        Ok(updated) => updated,
        Err(err) => {
            if shortcut_rebound {
                let _ = shortcuts::register_wake_shortcut(&app, &prev_prefs.wake_shortcut, None);
            }
            #[cfg(desktop)]
            if autostart_changed {
                use tauri_plugin_autostart::ManagerExt as _;
                let autolaunch = app.autolaunch();
                let _ = if prev_prefs.launch_at_login {
                    autolaunch.enable()
                } else {
                    autolaunch.disable()
                };
            }
            return Err(map_err(&err));
        }
    };

    if let Some(always_on_top) = input.pet_always_on_top {
        windows::apply_pet_always_on_top(&app, always_on_top);
    }
    if input.avatar_size.is_some() {
        windows::sync_pet_size(&app);
    }
    if input.dnd.is_some() {
        windows::sync_pet_bubble_from_runtime(&app);
    }

    Ok(updated)
}
