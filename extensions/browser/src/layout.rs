// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical single-source host directory layout (`BrowserLayout`) for `oms-ext-browser`:
//!
//! ```text
//! <data-dir>/                    # 0700
//! ├── master.key                 # 0600 auto-generated HKDF root key (when --master-key-file unset)
//! ├── credentials.vault          # 0600 AEAD XChaCha20-Poly1305 encrypted web credentials
//! ├── profiles/                  # 0700 named persistent Chromium user-data directories (<name>/)
//! ├── states/                    # 0700 AEAD XChaCha20-Poly1305 encrypted browser session states
//! └── pinchtab/                  # 0700 managed PinchTab runtime state, config.json, uploads/
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use crate::contract::{BrowserError, Result};

/// Maximum length of a canonical named profile or state snapshot identifier.
pub const MAX_IDENTIFIER_LEN: usize = 48;

/// Single authoritative directory and file-path layout for `oms-ext-browser`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserLayout {
    root: PathBuf,
}

impl BrowserLayout {
    /// Initializes and secures `<root>` and its subdirectories (`0700` on Unix).
    pub fn ensure(root: impl Into<PathBuf>) -> Result<Self> {
        let root_raw = root.into();
        ensure_dir_0700(&root_raw)?;
        let root = root_raw.canonicalize()?;
        let layout = Self { root };
        ensure_dir_0700(&layout.profiles_dir())?;
        ensure_dir_0700(&layout.states_dir())?;
        ensure_dir_0700(&layout.pinchtab_dir())?;
        ensure_dir_0700(&layout.uploads_dir())?;
        Ok(layout)
    }

    /// Canonical root directory (`<data-dir>`).
    #[inline]
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Default path to the auto-generated `0600` 32-byte master key (`<data-dir>/master.key`).
    #[inline]
    #[must_use]
    pub fn default_master_key_path(&self) -> PathBuf {
        self.root.join("master.key")
    }

    /// Path to the AEAD-encrypted web credentials vault (`<data-dir>/credentials.vault`).
    #[inline]
    #[must_use]
    pub fn credentials_vault_path(&self) -> PathBuf {
        self.root.join("credentials.vault")
    }

    /// Root directory storing named persistent Chromium profiles (`<data-dir>/profiles/`).
    #[inline]
    #[must_use]
    pub fn profiles_dir(&self) -> PathBuf {
        self.root.join("profiles")
    }

    /// Validated path for a single named profile directory (`<data-dir>/profiles/<name>`).
    pub fn profile_dir(&self, name: &str) -> Result<PathBuf> {
        validate_identifier(name, "profile")?;
        Ok(self.profiles_dir().join(name))
    }

    /// Root directory storing AEAD-encrypted browser state snapshots (`<data-dir>/states/`).
    #[inline]
    #[must_use]
    pub fn states_dir(&self) -> PathBuf {
        self.root.join("states")
    }

    /// Validated path for a single encrypted state snapshot (`<data-dir>/states/<name>.enc`).
    pub fn state_file_path(&self, name: &str) -> Result<PathBuf> {
        validate_identifier(name, "state")?;
        Ok(self.states_dir().join(format!("{name}.enc")))
    }

    /// Managed `PinchTab` runtime state directory (`<data-dir>/pinchtab/`).
    #[inline]
    #[must_use]
    pub fn pinchtab_dir(&self) -> PathBuf {
        self.root.join("pinchtab")
    }

    /// Managed `PinchTab` configuration file (`<data-dir>/pinchtab/config.json`).
    #[inline]
    #[must_use]
    pub fn pinchtab_config_path(&self) -> PathBuf {
        self.pinchtab_dir().join("config.json")
    }

    /// Ephemeral RAII upload staging directory (`<data-dir>/pinchtab/uploads/`).
    #[inline]
    #[must_use]
    pub fn uploads_dir(&self) -> PathBuf {
        self.pinchtab_dir().join("uploads")
    }
}

/// Validates a safe lowercase slug (`[a-z0-9][a-z0-9_-]{0,47}`, no path traversal).
pub fn validate_identifier(raw: &str, kind: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed != raw || trimmed.is_empty() || trimmed.len() > MAX_IDENTIFIER_LEN {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid {kind} name '{raw}': expected 1..={MAX_IDENTIFIER_LEN} lowercase ASCII [a-z0-9_-]"
        )));
    }
    let bytes = trimmed.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid {kind} name '{raw}': must start with lowercase letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid {kind} name '{raw}': only lowercase ASCII letters, digits, '-' and '_' are allowed"
        )));
    }
    Ok(())
}

/// Sanitizes an optional upload filename into a single safe basename (no slashes or `..`).
pub fn sanitize_upload_filename(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > 128
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(char::is_control)
    {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid upload filename '{raw}'"
        )));
    }
    Ok(name.to_owned())
}

/// Ensures `dir` exists and restricts permissions to owner-only (`0700`) on Unix.
pub(crate) fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
