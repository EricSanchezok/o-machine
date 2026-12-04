// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sensitivity- and lifecycle-partitioned host directory layout (`ServerLayout`) with strict
//! isolation between cryptographic secrets (`identity/`) and the cloud agent working root
//! (`workspace/`).

use std::path::{Component, Path, PathBuf};

use crate::config::{CONFIG_FILE_NAME, DaemonConfig};
use crate::error::{Result, ServerError};
use crate::fs_atomic::ensure_secure_dir;

/// Subdirectory holding the `0600 signing.key`, `identity_log.json`, and `identity_profile.json`.
pub const IDENTITY_DIR_NAME: &str = "identity";
/// Subdirectory holding persistent storage driver files (future `sqlite` DB and `blobs/`).
pub const STORAGE_DIR_NAME: &str = "data";
/// Default subdirectory holding optional rotating daemon log files.
pub const LOGS_DIR_NAME: &str = "logs";
/// Default subdirectory holding the sandboxed cloud agent workspace.
pub const WORKSPACE_DIR_NAME: &str = "workspace";
/// Optional `0600` dotenv file holding operator/wizard-persisted static provider API keys.
pub const SECRETS_ENV_FILE_NAME: &str = "secrets.env";

/// Partitioned filesystem layout rooted at a server's `data_dir` (default `~/.o-machine`).
///
/// ```text
/// <root_dir>/               (0700)
/// ├── config.toml           Operator-owned non-secret configuration
/// ├── secrets.env           (0600) Optional static provider API keys (Process Env > secrets.env)
/// ├── identity/             (0700) Pure KERI cryptographic root (0600 signing.key, log, profile)
/// ├── data/                 (0700) Persistence backend storage root
/// ├── logs/                 (0700) Optional rolling daemon logs
/// └── workspace/            (0700) Sandboxed cloud agent working root
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLayout {
    root: PathBuf,
    identity: PathBuf,
    storage: PathBuf,
    logs: PathBuf,
    workspace: PathBuf,
}

impl ServerLayout {
    /// Creates a default [`ServerLayout`] rooted at `root_dir` using standard subdirectory names.
    #[must_use]
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        let root = root_dir.into();
        let identity = root.join(IDENTITY_DIR_NAME);
        let storage = root.join(STORAGE_DIR_NAME);
        let logs = root.join(LOGS_DIR_NAME);
        let workspace = root.join(WORKSPACE_DIR_NAME);
        Self {
            root,
            identity,
            storage,
            logs,
            workspace,
        }
    }

    /// Resolves a [`ServerLayout`] from `root_dir` and `config`, enforcing that `workspace_dir`
    /// never overlaps `root_dir` or `identity_dir`.
    pub fn from_config(root_dir: impl Into<PathBuf>, config: &DaemonConfig) -> Result<Self> {
        let root = root_dir.into();
        let identity = root.join(IDENTITY_DIR_NAME);
        let storage = root.join(STORAGE_DIR_NAME);
        let logs = match &config.logging.file.dir {
            Some(custom) => resolve_under_root(&root, custom),
            None => root.join(LOGS_DIR_NAME),
        };
        let workspace = resolve_under_root(&root, &config.workspace.dir);

        validate_workspace_isolation(&root, &identity, &storage, &logs, &workspace)?;

        Ok(Self {
            root,
            identity,
            storage,
            logs,
            workspace,
        })
    }

    /// Root server directory (`~/.o-machine` or `--data-dir`).
    #[inline]
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Default path to `config.toml` (`<root_dir>/config.toml`).
    #[must_use]
    pub fn default_config_path(&self) -> PathBuf {
        self.root.join(CONFIG_FILE_NAME)
    }

    /// Path to the optional `0600` static credential dotenv file (`<root_dir>/secrets.env`).
    #[must_use]
    pub fn secrets_env_path(&self) -> PathBuf {
        self.root.join(SECRETS_ENV_FILE_NAME)
    }

    /// High-sensitivity identity directory (`<root_dir>/identity`).
    #[inline]
    #[must_use]
    pub fn identity_dir(&self) -> &Path {
        &self.identity
    }

    /// Persistence backend storage directory (`<root_dir>/data`).
    #[inline]
    #[must_use]
    pub fn storage_dir(&self) -> &Path {
        &self.storage
    }

    /// Rolling log output directory (`<root_dir>/logs` or `[logging.file].dir`).
    #[inline]
    #[must_use]
    pub fn logs_dir(&self) -> &Path {
        &self.logs
    }

    /// Sandboxed cloud agent workspace directory (`<root_dir>/workspace` or `[workspace].dir`).
    #[inline]
    #[must_use]
    pub fn workspace_dir(&self) -> &Path {
        &self.workspace
    }

    /// Ensures the partitioned directory tree exists with strict `0700` Unix permissions.
    pub fn ensure_directories(&self, create_logs: bool) -> Result<()> {
        ensure_secure_dir(&self.root)?;
        ensure_secure_dir(&self.identity)?;
        ensure_secure_dir(&self.storage)?;
        ensure_secure_dir(&self.workspace)?;
        if create_logs {
            ensure_secure_dir(&self.logs)?;
        }
        Ok(())
    }

    /// Safely resolves a relative path strictly inside [`ServerLayout::workspace_dir`], rejecting
    /// absolute paths, `..` parent traversal, and symlink escapes outside the workspace root.
    pub fn resolve_workspace_path(&self, relative: &Path) -> Result<PathBuf> {
        if relative.is_absolute() {
            return Err(ServerError::Validation(format!(
                "workspace path '{}' must be relative",
                relative.display()
            )));
        }
        let mut clean_rel = PathBuf::new();
        for comp in relative.components() {
            match comp {
                Component::Normal(seg) => clean_rel.push(seg),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(ServerError::Validation(format!(
                        "workspace path '{}' escapes workspace boundary",
                        relative.display()
                    )));
                }
            }
        }

        let canonical_root = self.workspace.canonicalize().map_err(|err| {
            ServerError::Validation(format!(
                "workspace directory '{}' is not initialized: {err}",
                self.workspace.display()
            ))
        })?;
        let candidate = canonical_root.join(&clean_rel);

        // If the target or any existing ancestor resolves via symlink, verify it stays inside `canonical_root`.
        let mut probe = candidate.as_path();
        while !probe.exists() {
            let Some(parent) = probe.parent() else {
                break;
            };
            probe = parent;
        }
        let canonical_existing = probe.canonicalize()?;
        if !canonical_existing.starts_with(&canonical_root) {
            return Err(ServerError::Validation(format!(
                "workspace path '{}' resolves outside workspace root via symlink",
                relative.display()
            )));
        }
        Ok(candidate)
    }
}

fn resolve_under_root(root: &Path, candidate: &Path) -> PathBuf {
    if candidate.is_absolute() {
        normalize_lexical(candidate)
    } else {
        normalize_lexical(&root.join(candidate))
    }
}

fn validate_workspace_isolation(
    root_dir: &Path,
    identity_dir: &Path,
    storage_dir: &Path,
    logs_dir: &Path,
    workspace_dir: &Path,
) -> Result<()> {
    let norm_root = normalize_lexical(root_dir);
    let norm_workspace = normalize_lexical(workspace_dir);

    if norm_workspace == norm_root {
        return Err(ServerError::Validation(
            "workspace.dir must be an isolated subdirectory, never the server root data_dir"
                .to_owned(),
        ));
    }
    for (label, protected) in [
        ("identity", identity_dir),
        ("storage data", storage_dir),
        ("logs", logs_dir),
    ] {
        let norm_protected = normalize_lexical(protected);
        if norm_workspace == norm_protected
            || norm_workspace.starts_with(&norm_protected)
            || norm_protected.starts_with(&norm_workspace)
        {
            return Err(ServerError::Validation(format!(
                "workspace.dir '{}' must never overlap {label} directory '{}'",
                workspace_dir.display(),
                protected.display()
            )));
        }
    }
    Ok(())
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}
