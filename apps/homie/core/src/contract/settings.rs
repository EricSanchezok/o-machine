// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Desktop preferences, extensible panel skin, and companion appearance contracts persisted in
//! `settings.toml`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Default built-in panel skin identifier (`ivory` = Warm Ivory).
pub const DEFAULT_PANEL_SKIN: &str = "ivory";
/// Default avatar material skin (`auto` = harmonized automatically with the active panel skin).
pub const DEFAULT_AVATAR_SKIN: &str = "auto";
/// Default avatar head roundness percentage (`0..=100`).
pub const DEFAULT_AVATAR_ROUNDNESS: u8 = 50;
/// Default companion body size in logical CSS pixels (`72..=160`).
pub const DEFAULT_AVATAR_SIZE: u16 = 108;
/// Minimum allowed companion body size in logical CSS pixels.
pub const MIN_AVATAR_SIZE: u16 = 72;
/// Maximum allowed companion body size in logical CSS pixels.
pub const MAX_AVATAR_SIZE: u16 = 160;

fn default_panel_skin() -> String {
    DEFAULT_PANEL_SKIN.to_owned()
}

fn default_avatar_skin() -> String {
    DEFAULT_AVATAR_SKIN.to_owned()
}

const fn default_avatar_roundness() -> u8 {
    DEFAULT_AVATAR_ROUNDNESS
}

const fn default_avatar_size() -> u16 {
    DEFAULT_AVATAR_SIZE
}

/// Supported semantic light/dark theme modes bound to `web/src/design/tokens.css`.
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

/// Non-secret desktop behavior and appearance preferences persisted in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct HomiePreferences {
    /// Active UI light/dark mode.
    pub theme: ThemeMode,
    /// Active extensible panel skin identifier (e.g. `"ivory"`, `"glass"`, or future custom skins).
    #[serde(default = "default_panel_skin")]
    pub panel_skin: String,
    /// Active companion surface skin (`"auto"` or a permanent `BoopFace` skin code such as `"1010"`).
    #[serde(default = "default_avatar_skin")]
    pub avatar_skin: String,
    /// Companion head roundness percentage (`0..=100`).
    #[serde(default = "default_avatar_roundness")]
    pub avatar_roundness: u8,
    /// Companion body size in logical CSS pixels (`72..=160`, default `108`).
    #[serde(default = "default_avatar_size")]
    pub avatar_size: u16,
    /// Global wake hotkey accelerator (e.g. `Alt+Space`).
    pub wake_shortcut: String,
    /// Keep the `pet` floating stage visible above other windows.
    pub pet_always_on_top: bool,
    /// Silence proactive speech bubbles and put Homie in sleepy mode.
    pub dnd: bool,
    /// Launch Homie automatically at OS login.
    pub launch_at_login: bool,
    /// Optional user-configured attachment download directory (`None` uses OS `~/Downloads`).
    #[serde(default)]
    pub download_dir: Option<String>,
}

impl Default for HomiePreferences {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            panel_skin: default_panel_skin(),
            avatar_skin: default_avatar_skin(),
            avatar_roundness: default_avatar_roundness(),
            avatar_size: default_avatar_size(),
            wake_shortcut: "Alt+Space".to_owned(),
            pet_always_on_top: true,
            dnd: false,
            launch_at_login: false,
            download_dir: None,
        }
    }
}

/// Settings snapshot pushed to `SettingsView` and both desktop windows.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    /// Active desktop preferences.
    pub preferences: HomiePreferences,
    /// Resolved local Homie data directory path (`~/.o-machine-homie`).
    pub data_dir: String,
    /// Effective active attachment download directory (custom override or OS `~/Downloads`).
    pub resolved_download_dir: String,
    /// Local directory storing daily rolling redacted desktop logs (`~/.o-machine-homie/logs`).
    pub logs_dir: String,
}

/// Partial update patch for desktop preferences.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatchInput {
    /// Optional updated light/dark mode.
    pub theme: Option<ThemeMode>,
    /// Optional updated panel skin identifier (`[a-z0-9-]`, 1–32 chars).
    pub panel_skin: Option<String>,
    /// Optional updated companion surface skin (`"auto"` or 3–4 ASCII digits).
    pub avatar_skin: Option<String>,
    /// Optional updated companion head roundness (`0..=100`).
    pub avatar_roundness: Option<u8>,
    /// Optional updated companion body size (`72..=160`).
    pub avatar_size: Option<u16>,
    /// Optional updated global wake shortcut.
    pub wake_shortcut: Option<String>,
    /// Optional updated always-on-top toggle.
    pub pet_always_on_top: Option<bool>,
    /// Optional updated Do-Not-Disturb toggle.
    pub dnd: Option<bool>,
    /// Optional updated launch-at-login toggle.
    pub launch_at_login: Option<bool>,
    /// Optional updated attachment download directory (`Some("")` resets to system default).
    pub download_dir: Option<String>,
}
