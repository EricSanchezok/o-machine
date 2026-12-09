// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sensitivity-partitioned local filesystem layout (`HomieLayout`) rooted at
//! `~/.o-machine-homie/` (or `OMACHINE_HOMIE_DIR`).
//!
//! ```text
//! ~/.o-machine-homie/         (0700)
//! ├── settings.toml           Non-secret UI, hotkey, theme, and local-workspace preferences
//! ├── machines.toml           Non-secret paired O-Machine server profiles
//! ├── tokens/                 (0700)
//! │   └── <name>.token        (0600) Per-machine & sidecar bearer secrets
//! └── workspace/              Default sandboxed directory for optional local workspace sidecar
//! ```

use std::path::{Path, PathBuf};

use host::fs::normalize_lexical;

/// Filename of Homie's non-secret desktop preferences file.
pub const SETTINGS_FILE_NAME: &str = "settings.toml";
/// Filename of Homie's paired server registry.
pub const MACHINES_CONFIG_FILE: &str = "machines.toml";
/// Subdirectory holding strict `0600` bearer token files.
pub const TOKENS_DIR_NAME: &str = "tokens";
/// Default isolated directory for Homie's opt-in local `oms-ext-workspace` sidecar.
pub const WORKSPACE_DIR_NAME: &str = "workspace";

/// Partitioned local directory layout for `apps/homie`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomieLayout {
    root: PathBuf,
    tokens: PathBuf,
    workspace: PathBuf,
}

impl HomieLayout {
    /// Constructs a [`HomieLayout`] rooted at `root_dir`.
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        let root = normalize_lexical(&root_dir.into());
        let tokens = root.join(TOKENS_DIR_NAME);
        let workspace = root.join(WORKSPACE_DIR_NAME);
        Self {
            root,
            tokens,
            workspace,
        }
    }

    /// Root Homie data directory (`~/.o-machine-homie`).
    #[inline]
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Path to `settings.toml`.
    #[inline]
    pub fn settings_path(&self) -> PathBuf {
        self.root.join(SETTINGS_FILE_NAME)
    }

    /// Path to `machines.toml`.
    #[inline]
    pub fn machines_path(&self) -> PathBuf {
        self.root.join(MACHINES_CONFIG_FILE)
    }

    /// Directory containing strict `0600` token files (`tokens/`).
    #[inline]
    pub fn tokens_dir(&self) -> &Path {
        &self.tokens
    }

    /// Default sandboxed working directory for the optional bundled workspace sidecar.
    #[inline]
    pub fn default_workspace_dir(&self) -> &Path {
        &self.workspace
    }
}
