// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transactional on-disk extension registry under `<data-dir>/extensions/<id>/`:
//! - Two-phase streaming staging (`.staging-*`) with simultaneous archive SHA-256 computation
//! - 4-in-1 quiesced cold-state atomic snapshots (`.rollback-<seq>/` -> `.last-good/`):
//!   `bundle/`, CoW-preferred `data/`, `state_store.json` (`StateStore["ext:<id>:*"]`), and
//!   `extension.toml` + `state.json` + `snapshot.json` journal
//! - Unified crash recovery (`reconcile_startup_artifacts`) & manual rollback (`restore_last_good`)
//! - Atomic persistence of `<data-dir>/extensions/extensions.lock`

use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use host::extension::{
    BundleLimits, extract_extension_bundle_tar_gz_reader,
    load_extension_manifest_with_sha256_from_dir, read_bundle_signature_from_dir,
    snapshot_dir_cow_or_copy,
};
use host::fs::{ensure_secure_dir, write_bytes_atomic, write_json_atomic};
use proto::permissions::is_valid_extension_id;
use proto::{
    BundleSignature, EXTENSION_LOCKFILE_NAME, EXTENSION_MANIFEST_FILE, ExtensionId,
    ExtensionLockfile, ExtensionManifest, PackageId, Value, current_platform_target,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tracing::warn;

use crate::error::{Result, ServerError};

const STATE_FILE_NAME: &str = "state.json";
const BUNDLE_DIR_NAME: &str = "bundle";
const DATA_DIR_NAME: &str = "data";
const STAGING_PREFIX: &str = ".staging-";
const ROLLBACK_PREFIX: &str = ".rollback-";
const LAST_GOOD_DIR_NAME: &str = ".last-good";
const SNAPSHOT_JOURNAL_FILE: &str = "snapshot.json";
const STATE_STORE_SNAPSHOT_FILE: &str = "state_store.json";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// Host-owned durable lifecycle & provenance state persisted in `<data-dir>/extensions/<id>/state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExtensionDiskState {
    pub(crate) package: PackageId,
    pub(crate) enabled: bool,
    pub(crate) installed_at_ms: i64,
    #[serde(default)]
    pub(crate) manifest_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) archive_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) signature: Option<String>,
}

/// Complete installed extension descriptor loaded from `<data-dir>/extensions/<id>/`.
#[derive(Debug, Clone)]
pub(crate) struct InstalledExtension {
    pub(crate) id: ExtensionId,
    pub(crate) manifest: ExtensionManifest,
    pub(crate) state: ExtensionDiskState,
    pub(crate) bundle_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) rollback_available: bool,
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
    pub(crate) archive_sha256: String,
    pub(crate) manifest_sha256: String,
    pub(crate) embedded_signature: Option<BundleSignature>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SnapshotPhase {
    Pending,
    Committed,
}

/// Durable journal written inside `.rollback-<seq>/snapshot.json` and `.last-good/snapshot.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SnapshotJournal {
    pub(crate) phase: SnapshotPhase,
    pub(crate) from_package: PackageId,
    pub(crate) from_version: String,
    pub(crate) to_version: String,
    pub(crate) created_at_ms: i64,
    pub(crate) data_included: bool,
    pub(crate) data_bytes: u64,
    pub(crate) state_keys_count: usize,
}

/// Complete restored outcome returned by [`RollbackSnapshot::restore`] or
/// [`ExtensionDiskRegistry::restore_last_good`].
pub(crate) struct RestoredSnapshot {
    pub(crate) installed: InstalledExtension,
    pub(crate) state_entries: Vec<(String, Value)>,
    pub(crate) journal: SnapshotJournal,
}

/// Pending crash-recovery `StateStore` reconciliation discovered during startup.
pub(crate) struct CrashRecoveredState {
    pub(crate) id: ExtensionId,
    pub(crate) state_entries: Vec<(String, Value)>,
}

/// Parameters for committing a staged bundle with a 4-in-1 cold-state snapshot.
pub(crate) struct CommitStagedParams {
    pub(crate) enable: bool,
    pub(crate) now_ms: i64,
    pub(crate) source_url: Option<String>,
    pub(crate) key_id: Option<String>,
    pub(crate) signature: Option<String>,
    pub(crate) prev_state: Option<ExtensionDiskState>,
    pub(crate) prev_version: Option<String>,
    pub(crate) prev_state_entries: Vec<(String, Value)>,
    pub(crate) max_snapshot_bytes: u64,
    pub(crate) skip_data_snapshot: bool,
}

/// Active 4-in-1 pre-upgrade snapshot (`.rollback-<seq>/`) held until readiness succeeds (promoting
/// to `.last-good/`) or fails (atomically restoring `bundle/` + `data/` + `StateStore` + metadata).
pub(crate) struct RollbackSnapshot {
    id: ExtensionId,
    target_dir: PathBuf,
    snapshot_dir: PathBuf,
    journal: SnapshotJournal,
    resolved: bool,
}

impl RollbackSnapshot {
    /// Marks this snapshot as `Committed` and atomically promotes it to `<id>/.last-good/`,
    /// rotating out any older `.last-good/` so at most 1 prior version is retained for manual
    /// `om ext rollback <id>`.
    pub(crate) fn commit_to_last_good(mut self) {
        self.resolved = true;
        let mut committed_journal = self.journal.clone();
        committed_journal.phase = SnapshotPhase::Committed;
        if let Err(err) = write_json_atomic(
            &self.snapshot_dir.join(SNAPSHOT_JOURNAL_FILE),
            &committed_journal,
        ) {
            warn!(
                extension_id = %self.id,
                error = %err,
                "failed to mark extension snapshot committed; cleaning up rollback dir"
            );
            let _ = fs::remove_dir_all(&self.snapshot_dir);
            return;
        }
        let last_good = self.target_dir.join(LAST_GOOD_DIR_NAME);
        let discard = self.target_dir.join(format!(
            ".last-good-old-{}",
            STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let had_prev = last_good.exists();
        if had_prev && let Err(err) = fs::rename(&last_good, &discard) {
            warn!(
                extension_id = %self.id,
                error = %err,
                "failed to rotate previous .last-good snapshot"
            );
            let _ = fs::remove_dir_all(&self.snapshot_dir);
            return;
        }
        if let Err(err) = fs::rename(&self.snapshot_dir, &last_good) {
            warn!(
                extension_id = %self.id,
                error = %err,
                "failed to promote rollback snapshot to .last-good"
            );
            if had_prev {
                let _ = fs::rename(&discard, &last_good);
            }
            let _ = fs::remove_dir_all(&self.snapshot_dir);
            return;
        }
        if had_prev {
            let _ = fs::remove_dir_all(&discard);
        }
    }

    /// Atomically restores `bundle/`, `data/`, `extension.toml`, `state.json`, and returns the
    /// snapshotted `StateStore["ext:<id>:*"]` entries for async restoration by `ExtensionHost`.
    pub(crate) fn restore(mut self, disk: &ExtensionDiskRegistry) -> Result<RestoredSnapshot> {
        self.resolved = true;
        restore_snapshot_dir(disk, &self.id, &self.target_dir, &self.snapshot_dir)
    }
}

impl Drop for RollbackSnapshot {
    fn drop(&mut self) {
        if !self.resolved {
            warn!(
                extension_id = %self.id,
                snapshot = %self.snapshot_dir.display(),
                "extension 4-in-1 rollback snapshot dropped unresolved; will be recovered on next startup"
            );
        }
    }
}

struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
        }
    }

    fn finish_hex(self) -> String {
        let digest = self.hasher.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
        }
        Ok(n)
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

    pub(crate) fn last_good_dir(&self, id: &ExtensionId) -> PathBuf {
        self.ext_dir(id).join(LAST_GOOD_DIR_NAME)
    }

    /// Reconciles interrupted `.staging-*`, `.last-good-old-*`, `.data-discard-*`, and pending
    /// 4-in-1 `.rollback-*` crash artifacts left behind by an unclean `oms` termination.
    ///
    /// Returns any `StateStore["ext:<id>:*"]` dumps belonging to crash-restored upgrades so
    /// `ExtensionHost::recover()` completes async `StateStore` restoration before spawning supervisors.
    pub(crate) fn reconcile_startup_artifacts(&self) -> Result<Vec<CrashRecoveredState>> {
        if !self.root.is_dir() {
            return Ok(Vec::new());
        }
        let mut dirs: Vec<PathBuf> = fs::read_dir(&self.root)?
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        let mut recovered_states = Vec::new();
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
                && let Some(recovered) = self.reconcile_extension_rollbacks(&ext_id, &dir)
            {
                recovered_states.push(recovered);
            }
        }
        Ok(recovered_states)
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
        let (manifest, manifest_sha256) =
            load_extension_manifest_with_sha256_from_dir(&bundle_dir)?;
        let mut state = read_disk_state(&dir.join(STATE_FILE_NAME), &manifest, &manifest_sha256)?;
        if state.manifest_sha256.is_empty() {
            state.manifest_sha256 = manifest_sha256;
        }
        ensure_secure_dir(&data_dir)?;
        let rollback_available = dir
            .join(LAST_GOOD_DIR_NAME)
            .join(SNAPSHOT_JOURNAL_FILE)
            .is_file();
        Ok(InstalledExtension {
            id: id.clone(),
            manifest,
            state,
            bundle_dir,
            data_dir,
            rollback_available,
        })
    }

    /// Reads the committed `.last-good/` manifest and journal metadata for `id` (used to validate
    /// reverse-dependency safety before performing a manual `ext.rollback`).
    pub(crate) fn inspect_last_good(
        &self,
        id: &ExtensionId,
    ) -> Result<(ExtensionManifest, SnapshotJournal)> {
        let snap_dir = self.last_good_dir(id);
        let journal_path = snap_dir.join(SNAPSHOT_JOURNAL_FILE);
        if !journal_path.is_file() {
            return Err(ServerError::InvalidArgument(format!(
                "extension '{id}' has no committed .last-good rollback snapshot"
            )));
        }
        let journal: SnapshotJournal = serde_json::from_str(&fs::read_to_string(&journal_path)?)
            .map_err(|err| {
                ServerError::Config(format!("corrupt snapshot.json for '{id}': {err}"))
            })?;
        let (manifest, _) =
            load_extension_manifest_with_sha256_from_dir(&snap_dir.join(BUNDLE_DIR_NAME))?;
        Ok((manifest, journal))
    }

    /// Atomically restores `<id>/.last-good/` into active `bundle/` + `data/` + `state.json` +
    /// `extension.toml` and returns the snapshotted `StateStore["ext:<id>:*"]` entries.
    pub(crate) fn restore_last_good(&self, id: &ExtensionId) -> Result<RestoredSnapshot> {
        let target_dir = self.ext_dir(id);
        let snap_dir = self.last_good_dir(id);
        if !snap_dir.join(SNAPSHOT_JOURNAL_FILE).is_file() {
            return Err(ServerError::InvalidArgument(format!(
                "extension '{id}' has no committed .last-good rollback snapshot"
            )));
        }
        restore_snapshot_dir(self, id, &target_dir, &snap_dir)
    }

    /// Phase 1: streams and extracts a `.tar.gz` archive into `.staging-*` while computing both
    /// `archive_sha256` and `manifest_sha256` without touching any live extension directory.
    pub(crate) fn stage_from_tar_gz_reader<R: Read>(
        &self,
        reader: R,
        requested_id: Option<&ExtensionId>,
        expected_manifest_sha256: Option<&str>,
    ) -> Result<StagedBundle> {
        ensure_secure_dir(&self.root)?;
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging_dir = self
            .root
            .join(format!("{STAGING_PREFIX}{}-{seq}", std::process::id()));

        let mut hashing = HashingReader::new(reader);
        let extract_res = extract_extension_bundle_tar_gz_reader(
            &mut hashing,
            &staging_dir,
            BundleLimits::default(),
        );
        // Drain any trailing gzip padding bytes so archive_sha256 covers the exact archive stream.
        let mut sink = [0_u8; 4096];
        while let Ok(n) = hashing.read(&mut sink) {
            if n == 0 {
                break;
            }
        }
        let archive_sha256 = hashing.finish_hex();

        let (manifest, manifest_sha256) = match extract_res {
            Ok(pair) => pair,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(ServerError::Host(err));
            }
        };

        if let Some(expected) = expected_manifest_sha256
            && !manifest_sha256.eq_ignore_ascii_case(expected.trim())
        {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ServerError::Validation(format!(
                "extension manifest SHA-256 mismatch (expected '{}', extracted '{manifest_sha256}')",
                expected.trim()
            )));
        }

        let id = match requested_id {
            Some(explicit) => explicit.clone(),
            None => match manifest.default_extension_id() {
                Ok(derived) => derived,
                Err(msg) => {
                    let _ = fs::remove_dir_all(&staging_dir);
                    return Err(ServerError::Validation(msg));
                }
            },
        };

        let embedded_signature = match read_bundle_signature_from_dir(&staging_dir) {
            Ok(sig) => sig,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(ServerError::Host(err));
            }
        };

        let existed = self.ext_dir(&id).join(BUNDLE_DIR_NAME).exists();
        Ok(StagedBundle {
            id,
            manifest,
            archive_sha256,
            manifest_sha256,
            embedded_signature,
            existed,
            staging_dir,
            committed: false,
        })
    }

    /// Phase 2 (called strictly AFTER stopping any existing extension process): creates a 4-in-1
    /// cold-state snapshot in `.rollback-<seq>/` (when replacing) and atomically swaps `staged`
    /// into `<root>/<id>/bundle/`.
    pub(crate) fn commit_staged_with_snapshot(
        &self,
        mut staged: StagedBundle,
        params: CommitStagedParams,
    ) -> Result<(InstalledExtension, Option<RollbackSnapshot>)> {
        let id = staged.id.clone();
        let target_dir = self.ext_dir(&id);
        ensure_secure_dir(&target_dir)?;
        let bundle_dir = target_dir.join(BUNDLE_DIR_NAME);
        let data_dir = target_dir.join(DATA_DIR_NAME);
        ensure_secure_dir(&data_dir)?;

        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let snapshot = if bundle_dir.exists() {
            Some(capture_pre_upgrade_snapshot(
                &id,
                &target_dir,
                &bundle_dir,
                &data_dir,
                seq,
                &staged.manifest.extension.version,
                &params,
            )?)
        } else {
            None
        };

        if let Err(err) = fs::rename(&staged.staging_dir, &bundle_dir) {
            if let Some(mut snap) = snapshot {
                snap.resolved = true;
                let _ = fs::rename(snap.snapshot_dir.join(BUNDLE_DIR_NAME), &bundle_dir);
                let _ = fs::remove_dir_all(&snap.snapshot_dir);
            }
            return Err(ServerError::Io(err));
        }
        staged.committed = true;

        // Mirror validated extension.toml at `<id>/extension.toml`.
        let manifest_src = bundle_dir.join(EXTENSION_MANIFEST_FILE);
        if let Ok(raw_manifest) = fs::read(&manifest_src) {
            write_bytes_atomic(&target_dir.join(EXTENSION_MANIFEST_FILE), &raw_manifest)?;
        }

        let state = ExtensionDiskState {
            package: staged.manifest.extension.package.clone(),
            enabled: params.enable,
            installed_at_ms: params.now_ms,
            manifest_sha256: staged.manifest_sha256.clone(),
            archive_sha256: Some(staged.archive_sha256.clone()),
            source_url: params.source_url,
            key_id: params.key_id,
            signature: params.signature,
        };
        write_json_atomic(&target_dir.join(STATE_FILE_NAME), &state)?;

        let rollback_available = target_dir
            .join(LAST_GOOD_DIR_NAME)
            .join(SNAPSHOT_JOURNAL_FILE)
            .is_file();
        Ok((
            InstalledExtension {
                id,
                manifest: staged.manifest.clone(),
                state,
                bundle_dir,
                data_dir,
                rollback_available,
            },
            snapshot,
        ))
    }

    /// Atomically updates `<root>/<id>/state.json`.
    pub(crate) fn save_state(&self, id: &ExtensionId, state: &ExtensionDiskState) -> Result<()> {
        let dir = self.ext_dir(id);
        write_json_atomic(&dir.join(STATE_FILE_NAME), state)?;
        Ok(())
    }

    /// Atomically writes `<root>/extensions.lock`.
    pub(crate) fn write_lockfile(&self, lockfile: &ExtensionLockfile) -> Result<()> {
        ensure_secure_dir(&self.root)?;
        write_json_atomic(&self.root.join(EXTENSION_LOCKFILE_NAME), lockfile)?;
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

    fn reconcile_extension_rollbacks(
        &self,
        id: &ExtensionId,
        ext_dir: &Path,
    ) -> Option<CrashRecoveredState> {
        let Ok(entries) = fs::read_dir(ext_dir) else {
            return None;
        };
        let mut rollbacks: Vec<PathBuf> = Vec::new();
        for entry in entries.filter_map(std::result::Result::ok) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with(".data-discard-") || name.starts_with(".last-good-old-") {
                let _ = fs::remove_dir_all(&path);
            } else if name.starts_with(ROLLBACK_PREFIX) {
                rollbacks.push(path);
            }
        }
        if rollbacks.is_empty() {
            return None;
        }
        rollbacks.sort();

        // Any `.rollback-*` dir with `phase == Pending` means `oms` crashed during an upgrade
        // before readiness commit — restore all 4 components atomically!
        let mut recovered = None;
        if let Some(latest) = rollbacks.pop() {
            let journal_path = latest.join(SNAPSHOT_JOURNAL_FILE);
            let is_pending = fs::read_to_string(&journal_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<SnapshotJournal>(&raw).ok())
                .is_some_and(|j| j.phase == SnapshotPhase::Pending);
            let bundle_missing = !ext_dir.join(BUNDLE_DIR_NAME).exists();
            if is_pending || bundle_missing {
                match restore_snapshot_dir(self, id, ext_dir, &latest) {
                    Ok(restored) => {
                        warn!(
                            extension_id = %id,
                            restored_version = %restored.journal.from_version,
                            restored_state_keys = restored.state_entries.len(),
                            restored_data = restored.journal.data_included,
                            "recovered interrupted extension upgrade from 4-in-1 snapshot"
                        );
                        recovered = Some(CrashRecoveredState {
                            id: id.clone(),
                            state_entries: restored.state_entries,
                        });
                    }
                    Err(err) => {
                        warn!(
                            extension_id = %id,
                            error = %err,
                            "failed to recover interrupted extension 4-in-1 snapshot"
                        );
                    }
                }
            } else {
                let _ = fs::remove_dir_all(&latest);
            }
        }
        for stale in rollbacks {
            let _ = fs::remove_dir_all(&stale);
        }
        recovered
    }
}

fn restore_snapshot_dir(
    disk: &ExtensionDiskRegistry,
    id: &ExtensionId,
    target_dir: &Path,
    snapshot_dir: &Path,
) -> Result<RestoredSnapshot> {
    let journal_raw = fs::read_to_string(snapshot_dir.join(SNAPSHOT_JOURNAL_FILE))?;
    let journal: SnapshotJournal = serde_json::from_str(&journal_raw)
        .map_err(|err| ServerError::Config(format!("corrupt snapshot.json for '{id}': {err}")))?;
    let state_entries: Vec<(String, Value)> =
        match fs::read_to_string(snapshot_dir.join(STATE_STORE_SNAPSHOT_FILE)) {
            Ok(raw) => serde_json::from_str(&raw).map_err(|err| {
                ServerError::Config(format!("corrupt state_store.json for '{id}': {err}"))
            })?,
            Err(_) => Vec::new(),
        };

    // 1. Restore `bundle/` atomically.
    let bundle_dir = target_dir.join(BUNDLE_DIR_NAME);
    let snap_bundle = snapshot_dir.join(BUNDLE_DIR_NAME);
    if !snap_bundle.is_dir() {
        return Err(ServerError::Config(format!(
            "snapshot '{}' for '{id}' is missing bundle/",
            snapshot_dir.display()
        )));
    }
    if bundle_dir.exists() {
        fs::remove_dir_all(&bundle_dir)?;
    }
    fs::rename(&snap_bundle, &bundle_dir)?;

    // 2. Restore `data/` atomically if captured in snapshot.
    if journal.data_included {
        let data_dir = target_dir.join(DATA_DIR_NAME);
        let snap_data = snapshot_dir.join(DATA_DIR_NAME);
        if snap_data.is_dir() {
            let discard = target_dir.join(format!(
                ".data-discard-{}",
                STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let had_data = data_dir.exists();
            if had_data {
                fs::rename(&data_dir, &discard)?;
            }
            if let Err(err) = fs::rename(&snap_data, &data_dir) {
                if had_data {
                    let _ = fs::rename(&discard, &data_dir);
                }
                return Err(ServerError::Io(err));
            }
            if had_data {
                let _ = fs::remove_dir_all(&discard);
            }
        }
    }

    // 3. Restore mirrored `extension.toml` and `state.json`.
    let manifest_bytes = fs::read(snapshot_dir.join(EXTENSION_MANIFEST_FILE))
        .ok()
        .or_else(|| fs::read(bundle_dir.join(EXTENSION_MANIFEST_FILE)).ok());
    if let Some(raw) = manifest_bytes {
        write_bytes_atomic(&target_dir.join(EXTENSION_MANIFEST_FILE), &raw)?;
    }
    let state_bytes = fs::read(snapshot_dir.join(STATE_FILE_NAME))?;
    write_bytes_atomic(&target_dir.join(STATE_FILE_NAME), &state_bytes)?;

    // 4. Clean up consumed snapshot directory.
    let _ = fs::remove_dir_all(snapshot_dir);

    let installed = disk.load_one(id)?;
    Ok(RestoredSnapshot {
        installed,
        state_entries,
        journal,
    })
}

fn read_disk_state(
    state_path: &Path,
    manifest: &ExtensionManifest,
    manifest_sha256: &str,
) -> Result<ExtensionDiskState> {
    if !state_path.is_file() {
        return Ok(ExtensionDiskState {
            package: manifest.extension.package.clone(),
            enabled: true,
            installed_at_ms: 0,
            manifest_sha256: manifest_sha256.to_owned(),
            archive_sha256: None,
            source_url: None,
            key_id: None,
            signature: None,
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

fn capture_pre_upgrade_snapshot(
    id: &ExtensionId,
    target_dir: &Path,
    bundle_dir: &Path,
    data_dir: &Path,
    seq: u64,
    to_version: &str,
    params: &CommitStagedParams,
) -> Result<RollbackSnapshot> {
    let snap_dir = target_dir.join(format!("{ROLLBACK_PREFIX}{seq}"));
    ensure_secure_dir(&snap_dir)?;

    let prev_manifest_raw = fs::read(target_dir.join(EXTENSION_MANIFEST_FILE))
        .ok()
        .or_else(|| fs::read(bundle_dir.join(EXTENSION_MANIFEST_FILE)).ok());
    if let Some(raw) = &prev_manifest_raw {
        write_bytes_atomic(&snap_dir.join(EXTENSION_MANIFEST_FILE), raw)?;
    }
    let saved_state = if let Some(state) = &params.prev_state {
        state.clone()
    } else {
        let (old_manifest, old_sha) = load_extension_manifest_with_sha256_from_dir(bundle_dir)?;
        read_disk_state(&target_dir.join(STATE_FILE_NAME), &old_manifest, &old_sha)?
    };
    write_json_atomic(&snap_dir.join(STATE_FILE_NAME), &saved_state)?;

    let state_keys_count = params.prev_state_entries.len();
    write_json_atomic(
        &snap_dir.join(STATE_STORE_SNAPSHOT_FILE),
        &params.prev_state_entries,
    )?;

    let (data_included, data_bytes) = if params.skip_data_snapshot || !data_dir.exists() {
        (false, 0)
    } else {
        match snapshot_dir_cow_or_copy(
            data_dir,
            &snap_dir.join(DATA_DIR_NAME),
            params.max_snapshot_bytes,
        ) {
            Ok(stats) => (true, stats.total_bytes),
            Err(err) => {
                let _ = fs::remove_dir_all(&snap_dir);
                return Err(ServerError::Host(err));
            }
        }
    };

    let journal = SnapshotJournal {
        phase: SnapshotPhase::Pending,
        from_package: saved_state.package.clone(),
        from_version: params
            .prev_version
            .clone()
            .unwrap_or_else(|| "0.0.0".to_owned()),
        to_version: to_version.to_owned(),
        created_at_ms: params.now_ms,
        data_included,
        data_bytes,
        state_keys_count,
    };
    write_json_atomic(&snap_dir.join(SNAPSHOT_JOURNAL_FILE), &journal)?;

    if let Err(err) = fs::rename(bundle_dir, snap_dir.join(BUNDLE_DIR_NAME)) {
        let _ = fs::remove_dir_all(&snap_dir);
        return Err(ServerError::Io(err));
    }
    Ok(RollbackSnapshot {
        id: id.clone(),
        target_dir: target_dir.to_path_buf(),
        snapshot_dir: snap_dir,
        journal,
        resolved: false,
    })
}
