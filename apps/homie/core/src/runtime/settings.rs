// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 7 (`settings`) runtime operations: validated desktop preference updates and atomic
//! persistence into `settings.toml`.

use crate::contract::{
    AvatarCueKind, HomieEvent, MAX_AVATAR_SIZE, MIN_AVATAR_SIZE, SettingsPatchInput,
    SettingsSnapshot,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::store::{PersistedSettings, SETTINGS_SCHEMA_VERSION};

impl HomieRuntime {
    /// Returns the current [`SettingsSnapshot`].
    pub fn settings_snapshot(&self) -> SettingsSnapshot {
        let data_dir = self.shared.store.layout().root_dir().display().to_string();
        self.shared.read_state().settings_snapshot(data_dir)
    }

    /// Returns the active clamped companion body size in logical CSS pixels (`72..=160`).
    #[inline]
    pub fn avatar_size(&self) -> u16 {
        self.shared
            .read_state()
            .preferences
            .avatar_size
            .clamp(MIN_AVATAR_SIZE, MAX_AVATAR_SIZE)
    }

    /// Applies and atomically persists partial desktop preference updates into `settings.toml`.
    pub fn patch_settings(&self, patch: &SettingsPatchInput) -> Result<SettingsSnapshot> {
        let validated_panel_skin = match patch.panel_skin.as_deref() {
            Some(raw) => Some(validate_panel_skin_id(raw)?),
            None => None,
        };
        let validated_avatar_skin = match patch.avatar_skin.as_deref() {
            Some(raw) => Some(validate_avatar_skin_id(raw)?),
            None => None,
        };
        let data_dir = self.shared.store.layout().root_dir().display().to_string();
        // Validate and persist to `settings.toml` BEFORE mutating in-memory state.
        let (doc, waking) = {
            let guard = self.shared.read_state();
            let mut next = guard.preferences.clone();
            if let Some(theme) = patch.theme {
                next.theme = theme;
            }
            if let Some(ref panel_skin) = validated_panel_skin {
                panel_skin.clone_into(&mut next.panel_skin);
            }
            if let Some(ref avatar_skin) = validated_avatar_skin {
                avatar_skin.clone_into(&mut next.avatar_skin);
            }
            if let Some(roundness) = patch.avatar_roundness {
                next.avatar_roundness = roundness.min(100);
            }
            if let Some(size) = patch.avatar_size {
                next.avatar_size = size.clamp(MIN_AVATAR_SIZE, MAX_AVATAR_SIZE);
            }
            if let Some(ref shortcut) = patch.wake_shortcut
                && !shortcut.trim().is_empty()
            {
                shortcut.trim().clone_into(&mut next.wake_shortcut);
            }
            if let Some(always_on_top) = patch.pet_always_on_top {
                next.pet_always_on_top = always_on_top;
            }
            let waking = patch.dnd.is_some_and(|dnd| {
                let wake = next.dnd && !dnd;
                next.dnd = dnd;
                wake
            });
            if let Some(launch_at_login) = patch.launch_at_login {
                next.launch_at_login = launch_at_login;
            }
            let doc = PersistedSettings {
                schema_version: SETTINGS_SCHEMA_VERSION,
                preferences: next,
                local_workspace: guard.workspace_prefs.clone(),
            };
            (doc, waking)
        };

        self.shared.store.save_settings(&doc)?;

        let (settings_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            guard.preferences = doc.preferences;
            if waking {
                self.shared.record_cue(&mut guard, AvatarCueKind::Wake);
            }
            (guard.settings_snapshot(data_dir), guard.avatar_intent())
        };

        self.shared
            .emit(HomieEvent::SettingsChanged(settings_snap.clone()));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        Ok(settings_snap)
    }
}

fn validate_panel_skin_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 32
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(HomieError::InvalidArgument(format!(
            "invalid panel skin id '{raw}' (expected 1..=32 [a-z0-9-])"
        )));
    }
    Ok(trimmed)
}

fn validate_avatar_skin_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let valid = trimmed == "auto"
        || ((3..=4).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_digit()));
    if !valid {
        return Err(HomieError::InvalidArgument(format!(
            "invalid avatar skin '{raw}' (expected 'auto' or 3..=4 digit skin code)"
        )));
    }
    Ok(trimmed)
}
