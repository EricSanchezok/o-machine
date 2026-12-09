// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Desktop preferences, theme mode, and paired machine summary contracts.

use std::fmt;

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

/// Non-secret summary of a paired O-Machine server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MachineSummary {
    /// Local profile alias.
    pub name: String,
    /// Verified KERI `MachineId`.
    pub machine_id: String,
    /// Primary server endpoint URL.
    pub endpoint: String,
    /// Bound `SourceId` for Homie on this server.
    pub source_id: String,
    /// Whether this server is the active connection target.
    pub active: bool,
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

/// Full settings and pairing state snapshot pushed to `SettingsView` and `PairingView`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    /// Active desktop preferences.
    pub preferences: WindowPreferences,
    /// Non-secret paired O-Machine server profiles.
    pub machines: Vec<MachineSummary>,
    /// Resolved local Homie data directory path (`~/.o-machine-homie`).
    pub data_dir: String,
}

/// Partial update patch for desktop preferences.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SettingsUpdateInput {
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

/// Request payload to pair Homie with an O-Machine server.
///
/// Implements manual redacted [`fmt::Debug`] so pairing tickets are never written to logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PairInput {
    /// Pairing URI (`om://p/...`) or endpoint URL.
    pub pairing_uri: String,
    /// Optional human-readable device label (defaults to `Homie`).
    pub device_label: Option<String>,
}

impl fmt::Debug for PairInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairInput")
            .field("pairing_uri", &"[REDACTED]")
            .field("device_label", &self.device_label)
            .finish()
    }
}
