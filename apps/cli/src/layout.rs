// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sensitivity-partitioned local filesystem layout (`ClientLayout`) for `o-machine`:
//!
//! ```text
//! ~/.o-machine/             (0700)
//! ├── machines.toml         Non-secret multi-machine profile registry
//! ├── tokens/               (0700)
//! │   └── <name>.token      (0600) Per-machine bearer secret
//! ├── extensions/           (0700)
//! │   └── om-<id>           (0700) Installed companion CLI helpers for hot-pluggable extensions
//! └── history.txt           (0600) Persistent interactive chat REPL history
//! ```

use std::path::{Path, PathBuf};

use host::fs::{ensure_secure_dir, normalize_lexical};
use proto::identity::is_valid_extension_id;

use crate::error::{CliError, Result};

/// Filename of the non-secret multi-machine profile registry inside `<cli-dir>`.
pub const MACHINES_CONFIG_FILE: &str = "machines.toml";
/// Subdirectory holding strict `0600` per-machine bearer token files.
pub const TOKENS_DIR_NAME: &str = "tokens";
/// Subdirectory holding installed companion extension CLI binaries (`om-<id>`).
pub const EXTENSIONS_DIR_NAME: &str = "extensions";
/// Filename of the persistent interactive `chat` REPL line history.
pub const HISTORY_FILE_NAME: &str = "history.txt";

const MAX_MACHINE_NAME_LEN: usize = 64;

/// Validates that `name` is a safe single-segment machine profile alias (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`).
pub fn validate_machine_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MACHINE_NAME_LEN {
        return Err(CliError::InvalidArgument(format!(
            "machine name '{name}' must be 1..={MAX_MACHINE_NAME_LEN} ASCII characters"
        )));
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return Err(CliError::InvalidArgument(
            "machine name must not be empty".to_owned(),
        ));
    };
    if !first.is_ascii_alphanumeric()
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(CliError::InvalidArgument(format!(
            "machine name '{name}' must start with a letter/digit and contain only [A-Za-z0-9._-]"
        )));
    }
    Ok(trimmed)
}

/// Partitioned local directory layout rooted at `cli_dir` (default `~/.o-machine`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientLayout {
    root: PathBuf,
    tokens: PathBuf,
    extensions: PathBuf,
}

impl ClientLayout {
    /// Creates a [`ClientLayout`] rooted at `root_dir`.
    #[must_use]
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        let root = normalize_lexical(&root_dir.into());
        let tokens = root.join(TOKENS_DIR_NAME);
        let extensions = root.join(EXTENSIONS_DIR_NAME);
        Self {
            root,
            tokens,
            extensions,
        }
    }

    /// Root client directory (`~/.o-machine` or `--cli-dir`).
    #[inline]
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Path to `machines.toml` (`<root_dir>/machines.toml`).
    #[must_use]
    pub fn machines_config_path(&self) -> PathBuf {
        self.root.join(MACHINES_CONFIG_FILE)
    }

    /// Directory storing `0600` per-machine bearer token files (`<root_dir>/tokens`).
    #[inline]
    #[must_use]
    pub fn tokens_dir(&self) -> &Path {
        &self.tokens
    }

    /// Validates `machine_name` and returns `<root_dir>/tokens/<machine_name>.token`.
    pub fn token_path(&self, machine_name: &str) -> Result<PathBuf> {
        let clean = validate_machine_name(machine_name)?;
        Ok(self.tokens.join(format!("{clean}.token")))
    }

    /// Directory storing installed companion extension CLI binaries (`<root_dir>/extensions`).
    #[inline]
    #[must_use]
    pub fn extensions_dir(&self) -> &Path {
        &self.extensions
    }

    /// Validates `extension_id` and returns `<root_dir>/extensions/om-<id>` (`.exe` on Windows).
    pub fn extension_cli_path(&self, extension_id: &str) -> Result<PathBuf> {
        let clean = extension_id.trim();
        if !is_valid_extension_id(clean) {
            return Err(CliError::InvalidArgument(format!(
                "invalid extension id '{extension_id}' (expected 1..=30 lowercase ASCII [a-z0-9_-])"
            )));
        }
        Ok(self.extensions.join(companion_cli_filename(clean)))
    }

    /// Path to the persistent interactive `chat` REPL history file (`<root_dir>/history.txt`).
    #[must_use]
    pub fn history_path(&self) -> PathBuf {
        self.root.join(HISTORY_FILE_NAME)
    }

    /// Ensures `<root_dir>`, `<root_dir>/tokens`, and `<root_dir>/extensions` exist with strict
    /// `0700` Unix permissions.
    pub fn ensure_directories(&self) -> Result<()> {
        ensure_secure_dir(&self.root)?;
        ensure_secure_dir(&self.tokens)?;
        ensure_secure_dir(&self.extensions)?;
        Ok(())
    }
}

/// Returns the platform-appropriate companion CLI filename (`om-<id>` or `om-<id>.exe`).
#[must_use]
pub fn companion_cli_filename(name: &str) -> String {
    #[cfg(windows)]
    {
        format!("om-{name}.exe")
    }
    #[cfg(not(windows))]
    {
        format!("om-{name}")
    }
}
