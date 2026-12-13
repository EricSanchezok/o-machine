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
//! │   ├── cache/            (0700) Content-addressed `<id>/<version>/<sha256>/om-<id>` binaries
//! │   └── bindings.toml     Per-machine companion CLI version/SHA-256 bindings
//! ├── agent-skills.stamp    Version & synced directories for local external AI agent skills
//! ├── update-check.json     24-hour cached GitHub Releases check metadata
//! └── history.txt           (0600) Persistent interactive chat REPL history
//! ```

use std::path::{Path, PathBuf};

use host::fs::{ensure_secure_dir, normalize_lexical};
use proto::ExtensionId;

use crate::error::{CliError, Result};

/// Filename of the non-secret multi-machine profile registry inside `<cli-dir>`.
pub const MACHINES_CONFIG_FILE: &str = "machines.toml";
/// Subdirectory holding strict `0600` per-machine bearer token files.
pub const TOKENS_DIR_NAME: &str = "tokens";
/// Subdirectory holding installed companion extension CLI cache and bindings (`extensions/`).
pub const EXTENSIONS_DIR_NAME: &str = "extensions";
/// Subdirectory under `extensions/` holding immutable `<id>/<version>/<sha256>/` binaries.
pub const EXTENSIONS_CACHE_DIR_NAME: &str = "cache";
/// Filename of the per-machine companion CLI binding registry (`extensions/bindings.toml`).
pub const EXTENSION_BINDINGS_FILE_NAME: &str = "bindings.toml";
/// Filename of the persistent interactive `chat` REPL line history.
pub const HISTORY_FILE_NAME: &str = "history.txt";
/// Filename of the local external coding-agent skill sync stamp (`agent-skills.stamp`).
pub const AGENT_SKILLS_STAMP_FILE: &str = "agent-skills.stamp";
/// Filename of the 24-hour cached GitHub Releases check file (`update-check.json`).
pub const UPDATE_CACHE_FILE: &str = "update-check.json";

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

    /// Validates `machine_name` and returns `<root_dir>/tokens/<machine_name>.token`.
    pub fn token_path(&self, machine_name: &str) -> Result<PathBuf> {
        let clean = validate_machine_name(machine_name)?;
        Ok(self.tokens.join(format!("{clean}.token")))
    }

    /// Directory storing installed companion extension CLI cache and bindings (`<root_dir>/extensions`).
    #[inline]
    #[must_use]
    pub fn extensions_dir(&self) -> &Path {
        &self.extensions
    }

    /// Directory storing immutable content-addressed companion CLI binaries (`<root_dir>/extensions/cache`).
    #[must_use]
    pub fn extension_cache_dir(&self) -> PathBuf {
        self.extensions.join(EXTENSIONS_CACHE_DIR_NAME)
    }

    /// Path to the per-machine companion CLI binding file (`<root_dir>/extensions/bindings.toml`).
    #[must_use]
    pub fn extension_bindings_path(&self) -> PathBuf {
        self.extensions.join(EXTENSION_BINDINGS_FILE_NAME)
    }

    /// Validates `(extension_id, version, sha256)` and returns the immutable cached binary path
    /// `<root_dir>/extensions/cache/<id>/<version>/<sha256>/om-<id>[.exe]`.
    pub fn extension_cache_cli_path(
        &self,
        extension_id: &str,
        version: &str,
        sha256: &str,
    ) -> Result<PathBuf> {
        let id = ExtensionId::new(extension_id.trim())?;
        let ver = validate_cache_version_segment(version)?;
        let digest = validate_cache_sha256(sha256)?;
        Ok(self
            .extension_cache_dir()
            .join(id.as_str())
            .join(ver)
            .join(digest)
            .join(companion_cli_filename(id.as_str())))
    }

    /// Path to the persistent interactive `chat` REPL history file (`<root_dir>/history.txt`).
    #[must_use]
    pub fn history_path(&self) -> PathBuf {
        self.root.join(HISTORY_FILE_NAME)
    }

    /// Path to the local external coding-agent skills stamp (`<root_dir>/agent-skills.stamp`).
    #[must_use]
    pub fn agent_skills_stamp_path(&self) -> PathBuf {
        self.root.join(AGENT_SKILLS_STAMP_FILE)
    }

    /// Path to the 24-hour cached CLI update check metadata (`<root_dir>/update-check.json`).
    #[must_use]
    pub fn update_cache_path(&self) -> PathBuf {
        self.root.join(UPDATE_CACHE_FILE)
    }

    /// Ensures `<root_dir>`, `<root_dir>/tokens`, `<root_dir>/extensions`, and
    /// `<root_dir>/extensions/cache` exist with strict `0700` Unix permissions.
    pub fn ensure_directories(&self) -> Result<()> {
        ensure_secure_dir(&self.root)?;
        ensure_secure_dir(&self.tokens)?;
        ensure_secure_dir(&self.extensions)?;
        ensure_secure_dir(&self.extension_cache_dir())?;
        Ok(())
    }
}

fn validate_cache_version_segment(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed == "."
        || trimmed == ".."
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return Err(CliError::InvalidArgument(format!(
            "invalid extension cache version segment '{raw}'"
        )));
    }
    Ok(trimmed)
}

fn validate_cache_sha256(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.len() != 64
        || !trimmed
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CliError::InvalidArgument(format!(
            "invalid extension cache sha256 digest '{raw}' (expected 64 lowercase hex chars)"
        )));
    }
    Ok(trimmed)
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
