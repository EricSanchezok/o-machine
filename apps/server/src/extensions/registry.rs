// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! On-disk extension registry under `<data-dir>/extensions/<id>/` (`extension.toml`, `state.json`,
//! `bundle/`, `data/`) with atomic staging, strict path validation, and crash-safe state writes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use host::extension::{
    BundleLimits, extract_extension_bundle_tar_gz, load_extension_manifest_from_dir,
    pack_extension_bundle_tar_gz,
};
use host::fs::{ensure_secure_dir, write_bytes_atomic, write_json_atomic};
use proto::identity::is_valid_extension_id;
use proto::{EXTENSION_MANIFEST_FILE, ExtensionManifest};
use serde::{Deserialize, Serialize};

use crate::error::{Result, ServerError};

const STATE_FILE_NAME: &str = "state.json";
const BUNDLE_DIR_NAME: &str = "bundle";
const DATA_DIR_NAME: &str = "data";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// Host-owned durable lifecycle state persisted in `<data-dir>/extensions/<id>/state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExtensionDiskState {
    pub(crate) enabled: bool,
    pub(crate) installed_at_ms: i64,
}

/// Complete installed extension descriptor loaded from `<data-dir>/extensions/<id>/`.
#[derive(Debug, Clone)]
pub(crate) struct InstalledExtension {
    pub(crate) id: String,
    pub(crate) manifest: ExtensionManifest,
    pub(crate) state: ExtensionDiskState,
    pub(crate) bundle_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
}

impl InstalledExtension {
    /// Absolute path to the bundle's server-side runtime executable.
    #[must_use]
    pub(crate) fn command_path(&self) -> PathBuf {
        self.bundle_dir.join(&self.manifest.runtime.command)
    }
}

/// Manages `<data-dir>/extensions/` on disk.
#[derive(Debug, Clone)]
pub(crate) struct ExtensionDiskRegistry {
    root: PathBuf,
}

impl ExtensionDiskRegistry {
    pub(crate) fn new(root: PathBuf) -> Result<Self> {
        ensure_secure_dir(&root)?;
        Ok(Self { root })
    }

    pub(crate) fn ext_dir(&self, id: &str) -> Result<PathBuf> {
        validate_id(id)?;
        Ok(self.root.join(id))
    }

    /// Scans all installed extensions under `<data-dir>/extensions/<id>/` in sorted ID order.
    pub(crate) fn load_all(&self) -> Result<Vec<InstalledExtension>> {
        if !self.root.is_dir() {
            return Ok(Vec::new());
        }
        let mut dirs: Vec<PathBuf> = fs::read_dir(&self.root)?
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        let mut out = Vec::new();
        for dir in dirs {
            let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') || !is_valid_extension_id(name) {
                continue;
            }
            match self.load_one(name) {
                Ok(installed) => out.push(installed),
                Err(err) => {
                    tracing::warn!(
                        extension_id = name,
                        error = %err,
                        "skipping invalid installed extension directory during recovery"
                    );
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn load_one(&self, id: &str) -> Result<InstalledExtension> {
        let dir = self.ext_dir(id)?;
        let bundle_dir = dir.join(BUNDLE_DIR_NAME);
        let data_dir = dir.join(DATA_DIR_NAME);
        let manifest = load_extension_manifest_from_dir(&bundle_dir)?;
        if manifest.extension.id != id {
            return Err(ServerError::Validation(format!(
                "extension directory '{id}' mismatches manifest id '{}'",
                manifest.extension.id
            )));
        }
        let state_path = dir.join(STATE_FILE_NAME);
        let state: ExtensionDiskState = if state_path.is_file() {
            let raw = fs::read_to_string(&state_path)?;
            serde_json::from_str(&raw).map_err(|err| {
                ServerError::Config(format!(
                    "corrupt extension state '{}': {err}",
                    state_path.display()
                ))
            })?
        } else {
            ExtensionDiskState {
                enabled: true,
                installed_at_ms: 0,
            }
        };
        ensure_secure_dir(&data_dir)?;
        Ok(InstalledExtension {
            id: id.to_owned(),
            manifest,
            state,
            bundle_dir,
            data_dir,
        })
    }

    /// Safely extracts a `.tar.gz` bundle archive into `<root>/<id>/` atomically.
    ///
    /// Returns `(InstalledExtension, replaced)`.
    pub(crate) fn install_from_tar_gz(
        &self,
        archive_bytes: &[u8],
        enable: bool,
        replace: bool,
        now_ms: i64,
    ) -> Result<(InstalledExtension, bool)> {
        ensure_secure_dir(&self.root)?;
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging_dir = self
            .root
            .join(format!(".staging-{}-{seq}", std::process::id()));

        let extract_res =
            extract_extension_bundle_tar_gz(archive_bytes, &staging_dir, BundleLimits::default());
        let manifest = match extract_res {
            Ok(manifest) => manifest,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(ServerError::Host(err));
            }
        };

        let id = manifest.extension.id.clone();
        let target_dir = self.ext_dir(&id)?;
        let existed = target_dir.exists();
        if existed && !replace {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ServerError::InvalidArgument(format!(
                "extension '{id}' is already installed (pass replace=true to upgrade)"
            )));
        }

        ensure_secure_dir(&target_dir)?;
        let bundle_dir = target_dir.join(BUNDLE_DIR_NAME);
        let data_dir = target_dir.join(DATA_DIR_NAME);
        ensure_secure_dir(&data_dir)?;

        let backup_bundle = target_dir.join(format!(".bundle-old-{seq}"));
        if bundle_dir.exists() {
            fs::rename(&bundle_dir, &backup_bundle)?;
        }
        if let Err(err) = fs::rename(&staging_dir, &bundle_dir) {
            if backup_bundle.exists() {
                let _ = fs::rename(&backup_bundle, &bundle_dir);
            }
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ServerError::Io(err));
        }
        if backup_bundle.exists() {
            let _ = fs::remove_dir_all(&backup_bundle);
        }

        // Mirror validated extension.toml at `<id>/extension.toml` for direct operator inspection.
        let manifest_src = bundle_dir.join(EXTENSION_MANIFEST_FILE);
        if let Ok(raw_manifest) = fs::read(&manifest_src) {
            write_bytes_atomic(&target_dir.join(EXTENSION_MANIFEST_FILE), &raw_manifest)?;
        }

        let state = ExtensionDiskState {
            enabled: enable,
            installed_at_ms: now_ms,
        };
        write_json_atomic(&target_dir.join(STATE_FILE_NAME), &state)?;

        Ok((
            InstalledExtension {
                id,
                manifest,
                state,
                bundle_dir,
                data_dir,
            },
            existed,
        ))
    }

    /// Packages and installs a local bundle directory through the exact same `.tar.gz` validation path.
    pub(crate) fn install_from_dir(
        &self,
        src_dir: &Path,
        enable: bool,
        replace: bool,
        now_ms: i64,
    ) -> Result<(InstalledExtension, bool)> {
        let (_manifest, archive) = pack_extension_bundle_tar_gz(src_dir)?;
        self.install_from_tar_gz(&archive, enable, replace, now_ms)
    }

    /// Atomically updates `<root>/<id>/state.json`.
    pub(crate) fn save_state(&self, id: &str, state: &ExtensionDiskState) -> Result<()> {
        let dir = self.ext_dir(id)?;
        write_json_atomic(&dir.join(STATE_FILE_NAME), state)?;
        Ok(())
    }

    /// Permanently removes `<root>/<id>/` from disk, returning `true` if it existed.
    pub(crate) fn remove_dir(&self, id: &str) -> Result<bool> {
        let dir = self.ext_dir(id)?;
        if !dir.exists() {
            return Ok(false);
        }
        fs::remove_dir_all(&dir)?;
        Ok(true)
    }
}

fn validate_id(id: &str) -> Result<()> {
    if !is_valid_extension_id(id) {
        return Err(ServerError::InvalidArgument(format!(
            "invalid extension id '{id}' (expected 1..=30 lowercase ASCII [a-z0-9_-])"
        )));
    }
    Ok(())
}
