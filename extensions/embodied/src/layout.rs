// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical single-source host directory layout (`EmbodiedLayout`) for `oms-ext-embodied`:
//!
//! ```text
//! <data-dir>/                    # 0700
//! ├── master.key                 # 0600 auto-generated HKDF root key (when --master-key-file unset)
//! └── embodied.vault             # 0600 AEAD XChaCha20-Poly1305 encrypted Cerebellum secrets & Body token hashes
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use crate::contract::Result;

/// Single authoritative directory and file-path layout for `oms-ext-embodied`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbodiedLayout {
    root: PathBuf,
}

impl EmbodiedLayout {
    /// Initializes and secures `<root>` (`0700` on Unix).
    pub fn ensure(root: impl Into<PathBuf>) -> Result<Self> {
        let root_raw = root.into();
        ensure_dir_0700(&root_raw)?;
        let root = root_raw.canonicalize()?;
        Ok(Self { root })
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

    /// Path to the AEAD-encrypted embodied vault (`<data-dir>/embodied.vault`).
    #[inline]
    #[must_use]
    pub fn vault_path(&self) -> PathBuf {
        self.root.join("embodied.vault")
    }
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
