// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 7 (`settings`) runtime operations: validated desktop preference updates, download
//! directory resolution, sandboxed path-reveal allowlist checks, and atomic persistence into
//! `settings.toml`.

use std::path::{Path, PathBuf};

use crate::contract::{
    AvatarCueKind, HomieEvent, MAX_AVATAR_SIZE, MIN_AVATAR_SIZE, SettingsPatchInput,
    SettingsSnapshot,
};
use crate::error::{HomieError, Result};
use crate::runtime::{HomieRuntime, is_macos_package_bundle};
use crate::store::{PersistedSettings, SETTINGS_SCHEMA_VERSION};

impl HomieRuntime {
    /// Returns the active effective directory used for Chrome-style instant attachment downloads:
    /// the user's configured `preferences.download_dir` when set, otherwise the OS default
    /// downloads directory from [`crate::layout::HomieLayout::default_download_dir`].
    #[must_use]
    pub fn resolved_download_dir(&self) -> PathBuf {
        let guard = self.shared.read_state();
        resolve_effective_download_dir(
            guard.preferences.download_dir.as_deref(),
            self.shared.store.layout().default_download_dir(),
        )
    }

    /// Returns `true` if and only if `target` exists and its canonicalized path lies strictly
    /// within the active download directory, Homie's managed blob cache, or Homie's logs directory.
    #[must_use]
    pub fn is_allowed_reveal_path(&self, target: &Path) -> bool {
        let Ok(canonical_target) = std::fs::canonicalize(target) else {
            return false;
        };
        let layout = self.shared.store.layout();
        let allowed_roots = [
            self.resolved_download_dir(),
            layout.blob_cache_dir().to_path_buf(),
            layout.logs_dir().to_path_buf(),
        ];
        allowed_roots.iter().any(|root| {
            std::fs::canonicalize(root)
                .is_ok_and(|canonical_root| canonical_target.starts_with(&canonical_root))
        })
    }

    /// Returns `true` when `canonical` equals one of Homie's exact top-level managed directory
    /// roots (`resolved_download_dir` or `logs_dir`) and is not a macOS executable package bundle.
    #[must_use]
    pub fn is_exact_allowed_reveal_root(&self, canonical: &Path) -> bool {
        if !canonical.is_dir() || is_macos_package_bundle(canonical) {
            return false;
        }
        let layout = self.shared.store.layout();
        let exact_roots = [
            self.resolved_download_dir(),
            layout.logs_dir().to_path_buf(),
        ];
        exact_roots.iter().any(|root| {
            std::fs::canonicalize(root).is_ok_and(|canonical_root| canonical == canonical_root)
        })
    }

    /// Validates that `raw_path` may be revealed in the OS file manager (confining strictly to the
    /// active download directory, Homie's managed blob cache, or Homie's logs directory) and
    /// returns its canonical path.
    ///
    /// If `raw_path` refers exactly to the active download directory or logs directory and that
    /// directory has not been created yet, it is materialized on demand before canonicalization.
    pub fn validate_reveal_path(&self, raw_path: &Path) -> Result<PathBuf> {
        let raw_str = raw_path.to_str().ok_or_else(|| {
            HomieError::InvalidArgument("reveal path must be valid UTF-8".to_owned())
        })?;
        if raw_str.trim().is_empty() || raw_str.chars().any(char::is_control) {
            return Err(HomieError::InvalidArgument(
                "reveal path must not be empty or contain control characters".to_owned(),
            ));
        }
        if !raw_path.is_absolute() {
            return Err(HomieError::InvalidArgument(
                "reveal path must be an absolute path".to_owned(),
            ));
        }

        let normalized_raw = host::fs::normalize_lexical(raw_path);
        let download_dir = self.resolved_download_dir();
        let logs_dir = self.shared.store.layout().logs_dir().to_path_buf();
        if !raw_path.exists() {
            if normalized_raw == host::fs::normalize_lexical(&download_dir) {
                std::fs::create_dir_all(&download_dir)?;
            } else if normalized_raw == host::fs::normalize_lexical(&logs_dir) {
                host::fs::ensure_secure_dir(&logs_dir).map_err(|err| {
                    HomieError::Store(format!("failed to prepare logs directory: {err}"))
                })?;
            }
        }

        let canonical = std::fs::canonicalize(raw_path).map_err(|_| {
            HomieError::NotFound(format!(
                "file or directory not found: {}",
                raw_path.display()
            ))
        })?;
        if !self.is_allowed_reveal_path(&canonical) {
            return Err(HomieError::InvalidArgument(
                "path is outside Homie's allowed download, cache, and logs directories".to_owned(),
            ));
        }
        Ok(canonical)
    }

    /// Returns the current [`SettingsSnapshot`].
    pub fn settings_snapshot(&self) -> SettingsSnapshot {
        let layout = self.shared.store.layout();
        let data_dir = layout.root_dir().display().to_string();
        let logs_dir = layout.logs_dir().display().to_string();
        let guard = self.shared.read_state();
        let resolved_download_dir = resolve_effective_download_dir(
            guard.preferences.download_dir.as_deref(),
            layout.default_download_dir(),
        )
        .display()
        .to_string();
        guard.settings_snapshot(data_dir, resolved_download_dir, logs_dir)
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

    fn validate_download_dir_patch(&self, raw: &str, homie_root: &Path) -> Result<Option<String>> {
        let parsed = validate_download_dir(raw, homie_root)?;
        if let Some(ref next_dir) = parsed {
            let current_dir = self
                .shared
                .read_state()
                .preferences
                .download_dir
                .as_deref()
                .map(|p| host::fs::normalize_lexical(Path::new(p)));
            let next_path = Path::new(next_dir);
            let unchanged = current_dir.as_deref() == Some(next_path);
            if !unchanged && !self.shared.is_download_directory_approved(next_path) {
                return Err(HomieError::InvalidArgument(
                    "download_dir must be chosen via the native directory picker".to_owned(),
                ));
            }
        }
        Ok(parsed)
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
        let layout = self.shared.store.layout();
        let validated_download_dir = match patch.download_dir.as_deref() {
            Some(raw) => Some(self.validate_download_dir_patch(raw, layout.root_dir())?),
            None => None,
        };
        let data_dir = layout.root_dir().display().to_string();
        let logs_dir = layout.logs_dir().display().to_string();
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
            if let Some(ref maybe_dir) = validated_download_dir {
                next.download_dir.clone_from(maybe_dir);
            }
            let doc = PersistedSettings {
                schema_version: SETTINGS_SCHEMA_VERSION,
                preferences: next,
                local_workspace: guard.workspace_prefs.clone(),
            };
            (doc, waking)
        };

        self.shared.store.save_settings(&doc)?;

        let resolved_download_dir = resolve_effective_download_dir(
            doc.preferences.download_dir.as_deref(),
            layout.default_download_dir(),
        )
        .display()
        .to_string();

        let (settings_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            guard.preferences = doc.preferences;
            if waking {
                self.shared.record_cue(&mut guard, AvatarCueKind::Wake);
            }
            (
                guard.settings_snapshot(data_dir, resolved_download_dir, logs_dir),
                guard.avatar_intent(),
            )
        };

        self.shared
            .emit(HomieEvent::SettingsChanged(settings_snap.clone()));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        Ok(settings_snap)
    }
}

fn resolve_effective_download_dir(configured: Option<&str>, default_dir: &Path) -> PathBuf {
    match configured.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => default_dir.to_path_buf(),
    }
}

fn validate_download_dir(raw: &str, homie_root: &Path) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(HomieError::InvalidArgument(
            "download_dir must not contain control characters".to_owned(),
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(HomieError::InvalidArgument(format!(
            "download_dir '{trimmed}' must be an absolute directory path"
        )));
    }
    let normalized = host::fs::normalize_lexical(path);
    if !normalized.is_absolute() || normalized.parent().is_none() {
        return Err(HomieError::InvalidArgument(format!(
            "download_dir '{trimmed}' cannot be a filesystem root"
        )));
    }
    if is_macos_package_bundle(&normalized) {
        return Err(HomieError::InvalidArgument(format!(
            "download_dir '{trimmed}' cannot be an application or package bundle"
        )));
    }
    let norm_homie = host::fs::normalize_lexical(homie_root);
    let canon_target = std::fs::canonicalize(&normalized).ok();
    let canon_homie = std::fs::canonicalize(&norm_homie).ok();
    let overlaps_homie = normalized.starts_with(&norm_homie)
        || norm_homie.starts_with(&normalized)
        || canon_target
            .as_ref()
            .zip(canon_homie.as_ref())
            .is_some_and(|(t, h)| t.starts_with(h) || h.starts_with(t));
    if overlaps_homie {
        return Err(HomieError::InvalidArgument(
            "download_dir cannot be inside or enclose Homie's application data directory"
                .to_owned(),
        ));
    }
    Ok(Some(normalized.display().to_string()))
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
