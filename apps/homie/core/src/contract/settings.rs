// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Desktop preferences and semantic theme contracts persisted in `settings.toml`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Supported semantic theme modes bound to `web/src/design/tokens.css`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Follow the operating system's appearance preference.
    #[default]
    System,
    /// Explicit light semantic palette.
    Light,
    /// Explicit dark semantic palette.
    Dark,
}

/// Non-secret desktop behavior preferences persisted in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WindowPreferences {
    /// Active UI theme mode.
    pub theme: ThemeMode,
    /// Global wake hotkey accelerator (e.g. `Alt+Space`).
    pub wake_shortcut: String,
    /// Keep the `pet` floating stage visible above other windows.
    pub pet_always_on_top: bool,
    /// Silence proactive speech bubbles and put Homie in sleepy mode.
    pub dnd: bool,
    /// Launch Homie automatically at OS login.
    pub launch_at_login: bool,
}

impl Default for WindowPreferences {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            wake_shortcut: "Alt+Space".to_owned(),
            pet_always_on_top: true,
            dnd: false,
            launch_at_login: false,
        }
    }
}

/// Settings snapshot pushed to `SettingsView`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    /// Active desktop preferences.
    pub preferences: WindowPreferences,
    /// Resolved local Homie data directory path (`~/.o-machine-homie`).
    pub data_dir: String,
}

/// Partial update patch for desktop preferences.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatchInput {
    /// Optional updated theme mode.
    pub theme: Option<ThemeMode>,
    /// Optional updated global wake shortcut.
    pub wake_shortcut: Option<String>,
    /// Optional updated always-on-top toggle.
    pub pet_always_on_top: Option<bool>,
    /// Optional updated Do-Not-Disturb toggle.
    pub dnd: Option<bool>,
    /// Optional updated launch-at-login toggle.
    pub launch_at_login: Option<bool>,
}
