// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transactional on-disk extension registry under `<data-dir>/extensions/<id>/` (`extension.toml`,
//! `state.json`, `bundle/`, `data/`): two-phase staging (`StagedBundle`), rollback-preserving
//! bundle swaps (`RollbackBackup`), manifest SHA-256 verification (`C1`), install-time
//! `control_provide` and `signal_emit` conflict detection, and startup crash recovery.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use host::extension::{
    BundleLimits, extract_extension_bundle_tar_gz_reader, load_extension_manifest_from_dir,
};
use host::fs::{ensure_secure_dir, write_bytes_atomic, write_json_atomic};
use proto::permissions::is_valid_extension_id;
use proto::{EXTENSION_MANIFEST_FILE, ExtensionId, ExtensionManifest, current_platform_target};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::{Result, ServerError};

const STATE_FILE_NAME: &str = "state.json";
const BUNDLE_DIR_NAME: &str = "bundle";
const DATA_DIR_NAME: &str = "data";
const STAGING_PREFIX: &str = ".staging-";
const ROLLBACK_PREFIX: &str = ".rollback-";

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
    pub(crate) id: ExtensionId,
    pub(crate) manifest: ExtensionManifest,
    pub(crate) state: ExtensionDiskState,
    pub(crate) bundle_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
}

impl InstalledExtension {
    /// Resolves the absolute server executable path and positional arguments for this host's
    /// `<os>-<arch>` platform target.
    pub(crate) fn resolve_launch(&self) -> std::result::Result<(PathBuf, Vec<String>), String> {
        let platform = current_platform_target();
        let (cmd_rel, args) = self.manifest.runtime.resolve_server_command(&platform)?;
        Ok((self.bundle_dir.join(cmd_rel), args.to_vec()))
    }
}

/// Extracted and pre-validated extension bundle staged in `.staging-*` prior to stopping the old
/// process or modifying `<id>/bundle/`. Auto-cleans its staging directory on `Drop` unless committed.
pub(crate) struct StagedBundle {
    pub(crate) id: ExtensionId,
    pub(crate) manifest: ExtensionManifest,
    pub(crate) existed: bool,
    staging_dir: PathBuf,
    committed: bool,
}

impl Drop for StagedBundle {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.staging_dir);
        }
    }
}

/// Preserved previous bundle backup (`.rollback-*`) kept on disk until the upgraded process passes
/// its readiness probe, enabling instant atomic restoration on boot failure.
pub(crate) struct RollbackBackup {
    id: ExtensionId,
    target_dir: PathBuf,
    backup_bundle: PathBuf,
    prev_manifest_raw: Option<Vec<u8>>,
    prev_state: ExtensionDiskState,
    resolved: bool,
}

impl RollbackBackup {
    /// Permanently removes the rollback backup once the upgraded extension is verified ready.
    pub(crate) fn commit(mut self) {
        self.resolved = true;
        if let Err(err) = fs::remove_dir_all(&self.backup_bundle) {
            warn!(
                extension_id = %self.id,
                backup = %self.backup_bundle.display(),
                error = %err,
                "failed to remove committed extension rollback backup"
            );
        }
    }

    /// Atomically restores the previous healthy bundle, mirrored `extension.toml`, and `state.json`.
    pub(crate) fn restore(mut self, disk: &ExtensionDiskRegistry) -> Result<InstalledExtension> {
        self.resolved = true;
        let bundle_dir = self.target_dir.join(BUNDLE_DIR_NAME);
        if bundle_dir.exists() {
            fs::remove_dir_all(&bundle_dir)?;
        }
        fs::rename(&self.backup_bundle, &bundle_dir)?;

        let manifest_bytes = self
            .prev_manifest_raw
            .take()
            .or_else(|| fs::read(bundle_dir.join(EXTENSION_MANIFEST_FILE)).ok());
        if let Some(raw) = manifest_bytes {
            write_bytes_atomic(&self.target_dir.join(EXTENSION_MANIFEST_FILE), &raw)?;
        }
        write_json_atomic(&self.target_dir.join(STATE_FILE_NAME), &self.prev_state)?;
        disk.load_one(&self.id)
    }
}

impl Drop for RollbackBackup {
    fn drop(&mut self) {
        if !self.resolved {
            warn!(
                extension_id = %self.id,
                backup = %self.backup_bundle.display(),
                "extension rollback backup dropped unresolved; will be reconciled on next startup"
            );
        }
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

    pub(crate) fn ext_dir(&self, id: &ExtensionId) -> PathBuf {
        self.root.join(id.as_str())
    }

    /// Reconciles crash artifacts (`.staging-*` and `.rollback-*`) left behind by an unclean
    /// `oms` termination. Must be called ONLY during startup recovery before spawning supervisors.
    pub(crate) fn reconcile_startup_artifacts(&self) -> Result<()> {
        if !self.root.is_dir() {
            return Ok(());
        }
        let mut dirs: Vec<PathBuf> = fs::read_dir(&self.root)?
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        for dir in dirs {
            let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with(STAGING_PREFIX) {
                let _ = fs::remove_dir_all(&dir);
                continue;
            }
            if !name.starts_with('.')
                && is_valid_extension_id(name)
                && let Ok(ext_id) = ExtensionId::new(name)
            {
                reconcile_extension_rollbacks(&ext_id, &dir);
            }
        }
        Ok(())
    }

    /// Scans all installed extensions under `<data-dir>/extensions/<id>/` in sorted ID order
    /// without mutating active `.staging-*` or `.rollback-*` directories.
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
            let Ok(ext_id) = ExtensionId::new(name) else {
                continue;
            };
            match self.load_one(&ext_id) {
                Ok(installed) => out.push(installed),
                Err(err) => {
                    warn!(
                        extension_id = %ext_id,
                        error = %err,
                        "skipping invalid installed extension directory during recovery"
                    );
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn load_one(&self, id: &ExtensionId) -> Result<InstalledExtension> {
        let dir = self.ext_dir(id);
        let bundle_dir = dir.join(BUNDLE_DIR_NAME);
        let data_dir = dir.join(DATA_DIR_NAME);
        let manifest = load_extension_manifest_from_dir(&bundle_dir)?;
        if &manifest.extension.id != id {
            return Err(ServerError::Validation(format!(
                "extension directory '{id}' mismatches manifest id '{}'",
                manifest.extension.id
            )));
        }
        let state = read_disk_state(&dir.join(STATE_FILE_NAME))?;
        ensure_secure_dir(&data_dir)?;
        Ok(InstalledExtension {
            id: id.clone(),
            manifest,
            state,
            bundle_dir,
            data_dir,
        })
    }

    /// Phase 1: safely extracts and validates a `.tar.gz` archive into `.staging-*` WITHOUT
    /// touching any running extension's `bundle/` directory.
    pub(crate) fn stage_from_tar_gz(
        &self,
        archive_bytes: &[u8],
        expected_manifest_sha256: Option<&str>,
        replace: bool,
    ) -> Result<StagedBundle> {
        self.stage_from_tar_gz_reader(
            std::io::Cursor::new(archive_bytes),
            expected_manifest_sha256,
            replace,
        )
    }

    /// Streaming reader variant of [`Self::stage_from_tar_gz`] avoiding full-archive RAM copies.
    pub(crate) fn stage_from_tar_gz_reader<R: std::io::Read>(
        &self,
        reader: R,
        expected_manifest_sha256: Option<&str>,
        replace: bool,
    ) -> Result<StagedBundle> {
        ensure_secure_dir(&self.root)?;
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging_dir = self
            .root
            .join(format!("{STAGING_PREFIX}{}-{seq}", std::process::id()));

        let extract_res =
            extract_extension_bundle_tar_gz_reader(reader, &staging_dir, BundleLimits::default());
        let (manifest, actual_sha256) = match extract_res {
            Ok(pair) => pair,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(ServerError::Host(err));
            }
        };

        if let Some(expected) = expected_manifest_sha256
            && !actual_sha256.eq_ignore_ascii_case(expected.trim())
        {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ServerError::Validation(format!(
                "extension manifest SHA-256 mismatch (expected '{}', extracted '{actual_sha256}')",
                expected.trim()
            )));
        }

        let id = manifest.extension.id.clone();
        if let Err(err) = self.check_namespace_conflicts(&id, &manifest) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err);
        }

        let existed = self.ext_dir(&id).exists();
        if existed && !replace {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ServerError::InvalidArgument(format!(
                "extension '{id}' is already installed (pass replace=true to upgrade)"
            )));
        }

        Ok(StagedBundle {
            id,
            manifest,
            existed,
            staging_dir,
            committed: false,
        })
    }

    /// Phase 2 (called strictly AFTER stopping any previous extension process): swaps `staged`
    /// into `<root>/<id>/bundle/` while preserving any prior bundle in `.rollback-*`.
    pub(crate) fn commit_staged_with_backup(
        &self,
        mut staged: StagedBundle,
        enable: bool,
        now_ms: i64,
        prev_state: Option<ExtensionDiskState>,
    ) -> Result<(InstalledExtension, Option<RollbackBackup>)> {
        let id = staged.id.clone();
        let target_dir = self.ext_dir(&id);
        ensure_secure_dir(&target_dir)?;
        let bundle_dir = target_dir.join(BUNDLE_DIR_NAME);
        let data_dir = target_dir.join(DATA_DIR_NAME);
        ensure_secure_dir(&data_dir)?;

        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let backup = if bundle_dir.exists() {
            let backup_bundle = target_dir.join(format!("{ROLLBACK_PREFIX}{seq}"));
            let prev_manifest_raw = fs::read(target_dir.join(EXTENSION_MANIFEST_FILE))
                .ok()
                .or_else(|| fs::read(bundle_dir.join(EXTENSION_MANIFEST_FILE)).ok());
            let saved_state = match prev_state {
                Some(state) => state,
                None => read_disk_state(&target_dir.join(STATE_FILE_NAME))?,
            };
            fs::rename(&bundle_dir, &backup_bundle)?;
            Some(RollbackBackup {
                id: id.clone(),
                target_dir: target_dir.clone(),
                backup_bundle,
                prev_manifest_raw,
                prev_state: saved_state,
                resolved: false,
            })
        } else {
            None
        };

        if let Err(err) = fs::rename(&staged.staging_dir, &bundle_dir) {
            if let Some(mut b) = backup {
                b.resolved = true;
                let _ = fs::rename(&b.backup_bundle, &bundle_dir);
            }
            return Err(ServerError::Io(err));
        }
        staged.committed = true;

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
                manifest: staged.manifest.clone(),
                state,
                bundle_dir,
                data_dir,
            },
            backup,
        ))
    }

    fn check_namespace_conflicts(
        &self,
        installing_id: &ExtensionId,
        manifest: &ExtensionManifest,
    ) -> Result<()> {
        if manifest.permissions.control_provide.is_empty()
            && manifest.permissions.signal_emit.is_empty()
        {
            return Ok(());
        }
        let installed = self.load_all()?;
        for existing in installed {
            if &existing.id == installing_id {
                continue;
            }
            for ns in &manifest.permissions.control_provide {
                if existing.manifest.permissions.control_provide.contains(ns) {
                    return Err(ServerError::InvalidArgument(format!(
                        "control namespace '{ns}' conflicts with already-installed extension '{}'",
                        existing.id
                    )));
                }
            }
            for ns in &manifest.permissions.signal_emit {
                if existing.manifest.permissions.signal_emit.contains(ns) {
                    return Err(ServerError::InvalidArgument(format!(
                        "signal emit namespace '{ns}' conflicts with already-installed extension '{}'",
                        existing.id
                    )));
                }
            }
        }
        Ok(())
    }

    /// Atomically updates `<root>/<id>/state.json`.
    pub(crate) fn save_state(&self, id: &ExtensionId, state: &ExtensionDiskState) -> Result<()> {
        let dir = self.ext_dir(id);
        write_json_atomic(&dir.join(STATE_FILE_NAME), state)?;
        Ok(())
    }

    /// Permanently removes `<root>/<id>/` from disk, returning `true` if it existed.
    pub(crate) fn remove_dir(&self, id: &ExtensionId) -> Result<bool> {
        let dir = self.ext_dir(id);
        if !dir.exists() {
            return Ok(false);
        }
        fs::remove_dir_all(&dir)?;
        Ok(true)
    }
}

fn read_disk_state(state_path: &Path) -> Result<ExtensionDiskState> {
    if !state_path.is_file() {
        return Ok(ExtensionDiskState {
            enabled: true,
            installed_at_ms: 0,
        });
    }
    let raw = fs::read_to_string(state_path)?;
    serde_json::from_str(&raw).map_err(|err| {
        ServerError::Config(format!(
            "corrupt extension state '{}': {err}",
            state_path.display()
        ))
    })
}

fn reconcile_extension_rollbacks(id: &ExtensionId, ext_dir: &Path) {
    let Ok(entries) = fs::read_dir(ext_dir) else {
        return;
    };
    let mut rollbacks: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(ROLLBACK_PREFIX))
        })
        .collect();
    if rollbacks.is_empty() {
        return;
    }
    rollbacks.sort();

    let bundle_dir = ext_dir.join(BUNDLE_DIR_NAME);
    if !bundle_dir.exists()
        && let Some(latest) = rollbacks.pop()
    {
        match fs::rename(&latest, &bundle_dir) {
            Ok(()) => {
                warn!(
                    extension_id = %id,
                    restored_from = %latest.display(),
                    "recovered interrupted extension upgrade from rollback backup"
                );
            }
            Err(err) => {
                warn!(
                    extension_id = %id,
                    error = %err,
                    "failed to recover interrupted extension rollback backup"
                );
            }
        }
    }
    for stale in rollbacks {
        let _ = fs::remove_dir_all(&stale);
    }
}
