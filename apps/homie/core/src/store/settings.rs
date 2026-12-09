// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Atomic TOML persistence for Homie's non-secret desktop preferences (`settings.toml`).

use std::fs;

use host::fs::{ensure_secure_dir, write_bytes_atomic};
use serde::{Deserialize, Serialize};

use crate::contract::WindowPreferences;
use crate::error::{HomieError, Result};
use crate::layout::HomieLayout;

/// Current on-disk schema version for `settings.toml`.
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

const SETTINGS_HEADER: &str = "\
# O-Machine Homie desktop preferences (non-secret metadata).\n\n";

/// Persisted user opt-in settings for Homie's bundled `oms-ext-workspace` sidecar.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedWorkspacePrefs {
    /// Whether the user has opted into starting Homie's local workspace sidecar.
    #[serde(default)]
    pub enabled: bool,
    /// Optional user-selected root directory path confined by OS sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_dir: Option<String>,
}

/// Complete serializable `settings.toml` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedSettings {
    /// Monotonic schema version (refuses newer unknown versions on load).
    #[serde(default = "default_settings_schema_version")]
    pub schema_version: u32,
    /// Desktop UI, hotkey, theme, and Do-Not-Disturb preferences.
    #[serde(default)]
    pub preferences: WindowPreferences,
    /// Local workspace sidecar opt-in preferences.
    #[serde(default)]
    pub local_workspace: PersistedWorkspacePrefs,
}

const fn default_settings_schema_version() -> u32 {
    SETTINGS_SCHEMA_VERSION
}

impl Default for PersistedSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            preferences: WindowPreferences::default(),
            local_workspace: PersistedWorkspacePrefs::default(),
        }
    }
}

/// Loads `settings.toml` from `layout`, returning defaults when the file does not exist yet.
pub fn load_settings(layout: &HomieLayout) -> Result<PersistedSettings> {
    let path = layout.settings_path();
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PersistedSettings::default());
        }
        Err(err) => {
            return Err(HomieError::Store(format!(
                "failed to read '{}': {err}",
                path.display()
            )));
        }
    };

    let parsed: PersistedSettings = toml::from_str(&raw)
        .map_err(|err| HomieError::Store(format!("invalid '{}': {err}", path.display())))?;
    if parsed.schema_version > SETTINGS_SCHEMA_VERSION {
        return Err(HomieError::Store(format!(
            "'{}' schema_version {} is newer than supported version {SETTINGS_SCHEMA_VERSION}; upgrade Homie before opening",
            path.display(),
            parsed.schema_version
        )));
    }
    Ok(parsed)
}

/// Atomically persists `settings.toml` under `layout.root_dir()` (`0700`).
pub fn save_settings(layout: &HomieLayout, settings: &PersistedSettings) -> Result<()> {
    ensure_secure_dir(layout.root_dir()).map_err(|err| HomieError::Store(err.to_string()))?;
    let body = toml::to_string_pretty(settings)
        .map_err(|err| HomieError::Store(format!("failed to encode settings.toml: {err}")))?;
    let mut bytes = Vec::with_capacity(SETTINGS_HEADER.len() + body.len());
    bytes.extend_from_slice(SETTINGS_HEADER.as_bytes());
    bytes.extend_from_slice(body.as_bytes());
    write_bytes_atomic(&layout.settings_path(), &bytes)
        .map_err(|err| HomieError::Store(err.to_string()))
}
