// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Event-driven, zero-polling, single-flight incremental cloud-skill mirror (`$OMACHINE_SKILLS_DIR`).
//!
//! Synchronizes the OMS skill catalog into a dedicated read-only skills directory strictly
//! outside user workdirs:
//! - Triggered by `on_registered`, `Signal::SkillsChanged`, `SignalLagged(Fact)`, and
//!   direct `sync_now()` calls after local `install_skill` / `delete_skill` mutations.
//! - Uses `skill.list(if_none_match = root_sha256)` for `O(1)` unchanged short-circuits,
//!   skips unchanged `tree_sha256` skill directories, reuses unchanged file blobs locally when
//!   only a subset of files within a skill changed, downloads only missing blobs with bounded
//!   8-way concurrency, and atomically swaps staged directories on the same filesystem.
//! - Keeps sync metadata (`.om-skills-state-<slug>.json`) and staging directories
//!   (`.om-skills-staging-<slug>/`) in the **parent** directory of `skills_dir` so `$OMACHINE_SKILLS_DIR`
//!   contains exclusively `<skill-name>/` directories with zero hidden files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{self, StreamExt as _};
use proto::BlobId;
use proto::skill::{SkillRecord, SkillSummary, is_valid_skill_file_path, is_valid_skill_name};
use rand::RngExt as _;
use sdk::{CancelToken, OMachineClient};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, watch};
use tracing::{debug, info, warn};

use crate::contract::{
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, Result, SIGNAL_SUFFIX_SKILLS_SYNCED, WorkspaceError,
};

const MAX_CONCURRENT_BLOB_DOWNLOADS: usize = 8;
const RETRY_BACKOFFS: &[Duration] = &[
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Immutable point-in-time snapshot of [`SkillSyncer`] state surfaced by `workspace.status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSyncSnapshot {
    /// Canonical directory exposed to child processes as `$OMACHINE_SKILLS_DIR`.
    pub skills_dir: PathBuf,
    /// Last fully reconciled cloud catalog `root_sha256`, if any.
    pub root_sha256: Option<String>,
    /// Number of skills currently materialized under `skills_dir`.
    pub synced_skills: usize,
    /// Most recent sync error, cleared automatically on the next successful reconcile.
    pub last_error: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct LocalSyncState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_sha256: Option<String>,
    #[serde(default)]
    skills: BTreeMap<String, LocalSkillState>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct LocalSkillState {
    tree_sha256: String,
    #[serde(default)]
    files: BTreeMap<String, String>,
}

/// Event-driven, single-flight incremental mirror of OMS skills to `$OMACHINE_SKILLS_DIR`.
pub struct SkillSyncer {
    skills_dir: PathBuf,
    state_path: PathBuf,
    staging_dir: PathBuf,
    omachine: OMachineClient,
    signal_namespace: Option<String>,
    state_lock: Mutex<LocalSyncState>,
    dirty: AtomicBool,
    notify: Notify,
    shutdown: CancelToken,
    snapshot_tx: watch::Sender<SkillSyncSnapshot>,
    worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for SkillSyncer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillSyncer")
            .field("skills_dir", &self.skills_dir)
            .field("snapshot", &*self.snapshot_tx.borrow())
            .finish_non_exhaustive()
    }
}

impl SkillSyncer {
    /// Initializes `skills_dir`, loads persisted sync state from its parent directory, and spawns
    /// the background single-flight reconcile worker using the default `"workspace"` signal namespace.
    pub fn start(skills_dir: &Path, omachine: OMachineClient) -> Result<Arc<Self>> {
        Self::start_with_signal_namespace(
            skills_dir,
            omachine,
            Some(DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned()),
        )
    }

    /// Initializes `skills_dir` with an explicit optional custom signal namespace (`None` disables
    /// custom `*.skills.synced` emits for capability-only nodes).
    pub fn start_with_signal_namespace(
        skills_dir: &Path,
        omachine: OMachineClient,
        signal_namespace: Option<String>,
    ) -> Result<Arc<Self>> {
        std::fs::create_dir_all(skills_dir)?;
        let canonical = skills_dir.canonicalize()?;
        if !canonical.is_dir() {
            return Err(WorkspaceError::InvalidArgument(format!(
                "skills_dir '{}' is not a directory",
                canonical.display()
            )));
        }
        let parent = canonical
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                WorkspaceError::InvalidArgument(format!(
                    "skills_dir '{}' must not be a filesystem root",
                    canonical.display()
                ))
            })?;
        let slug = sanitize_slug(
            canonical
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("skills"),
        );
        let state_path = parent.join(format!(".om-skills-state-{slug}.json"));
        let staging_dir = parent.join(format!(".om-skills-staging-{slug}"));
        let _ = std::fs::remove_dir_all(&staging_dir);

        let initial_state = load_local_state(&state_path, &canonical);
        let initial_snapshot = SkillSyncSnapshot {
            skills_dir: canonical.clone(),
            root_sha256: initial_state.root_sha256.clone(),
            synced_skills: initial_state.skills.len(),
            last_error: None,
        };
        let (snapshot_tx, _) = watch::channel(initial_snapshot);

        let syncer = Arc::new(Self {
            skills_dir: canonical,
            state_path,
            staging_dir,
            omachine,
            signal_namespace,
            state_lock: Mutex::new(initial_state),
            dirty: AtomicBool::new(false),
            notify: Notify::new(),
            shutdown: CancelToken::new(),
            snapshot_tx,
            worker: Mutex::new(None),
        });

        let handle = tokio::spawn(run_sync_worker(Arc::clone(&syncer)));
        if let Ok(mut guard) = syncer.worker.try_lock() {
            *guard = Some(handle);
        }
        Ok(syncer)
    }

    /// Returns the latest [`SkillSyncSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> SkillSyncSnapshot {
        self.snapshot_tx.borrow().clone()
    }

    /// Schedules a coalesced background reconcile unless `expected_root` already matches our
    /// healthy local `root_sha256`.
    pub fn request_sync(&self, expected_root: Option<&str>) {
        if let Some(expected) = expected_root {
            let current = self.snapshot_tx.borrow();
            if current.last_error.is_none() && current.root_sha256.as_deref() == Some(expected) {
                return;
            }
        }
        self.dirty.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    /// Executes an immediate single-flight reconcile (used for read-your-own-writes right after
    /// `install_skill` / `delete_skill` and in integration tests).
    pub async fn sync_now(&self, cancel: &CancelToken) -> Result<SkillSyncSnapshot> {
        let linked = CancelToken::new();
        let res = tokio::select! {
            () = cancel.cancelled() => {
                linked.cancel();
                return Err(WorkspaceError::Cancelled);
            }
            () = self.shutdown.cancelled() => {
                linked.cancel();
                return Err(WorkspaceError::Cancelled);
            }
            res = self.reconcile_with_cancel(&linked) => res,
        };
        match res {
            Ok(snap) => Ok(snap),
            Err(err) => {
                if !matches!(err, WorkspaceError::Cancelled) {
                    self.record_error(&err.to_string());
                }
                Err(err)
            }
        }
    }

    /// Cleanly cancels the background sync worker and awaits its termination.
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        self.notify.notify_waiters();
        let handle = self.worker.lock().await.take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    fn record_error(&self, message: &str) {
        let mut changed = false;
        let mut synced_skills = 0_usize;
        let mut root_sha256 = None;
        self.snapshot_tx.send_modify(|snap| {
            if snap.last_error.as_deref() != Some(message) {
                snap.last_error = Some(message.to_owned());
                changed = true;
            }
            synced_skills = snap.synced_skills;
            root_sha256.clone_from(&snap.root_sha256);
        });
        if changed {
            emit_skills_synced_signal(
                &self.omachine,
                self.signal_namespace.as_deref(),
                synced_skills,
                root_sha256.as_deref(),
                Some(message),
            );
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn reconcile_with_cancel(&self, cancel: &CancelToken) -> Result<SkillSyncSnapshot> {
        let mut state = cancel
            .run_until_cancelled(self.state_lock.lock())
            .await
            .ok_or(WorkspaceError::Cancelled)?;

        let self_healed = prune_missing_local_skills(&self.skills_dir, &mut state);
        let if_none_match = (!self_healed).then(|| state.root_sha256.clone()).flatten();

        // Clear dirty before querying OMS so any event arriving mid-reconcile schedules one more pass.
        self.dirty.store(false, Ordering::Release);

        let list_resp = cancel
            .run_until_cancelled(self.omachine.skills().list(if_none_match.as_deref()))
            .await
            .ok_or(WorkspaceError::Cancelled)?
            .map_err(|err| WorkspaceError::Transport(format!("skill.list failed: {err}")))?;

        if list_resp.unchanged {
            let snap = SkillSyncSnapshot {
                skills_dir: self.skills_dir.clone(),
                root_sha256: Some(list_resp.root_sha256),
                synced_skills: state.skills.len(),
                last_error: None,
            };
            self.snapshot_tx.send_replace(snap.clone());
            return Ok(snap);
        }

        let remote_by_name: BTreeMap<String, SkillSummary> = list_resp
            .skills
            .into_iter()
            .filter(|s| is_valid_skill_name(&s.name))
            .map(|s| (s.name.clone(), s))
            .collect();

        // Phase 1: Download and stage all new/updated skills BEFORE removing stale skill dirs or
        // mutating live state, so a network/download failure leaves existing local skills intact.
        let mut saw_concurrent_change = false;
        let mut staged_skills = Vec::new();
        let mut deleted_mid_sync = Vec::new();
        for (name, summary) in &remote_by_name {
            if cancel.is_cancelled() {
                return Err(WorkspaceError::Cancelled);
            }
            let up_to_date = state
                .skills
                .get(name)
                .is_some_and(|local| local.tree_sha256 == summary.tree_sha256)
                && self.skills_dir.join(name).is_dir();
            if up_to_date {
                continue;
            }

            let maybe_record = cancel
                .run_until_cancelled(self.omachine.skills().get(name))
                .await
                .ok_or(WorkspaceError::Cancelled)?
                .map_err(|err| {
                    WorkspaceError::Transport(format!("skill.get '{name}' failed: {err}"))
                })?;

            let Some(record) = maybe_record else {
                // Skill was deleted between `list` and `get`; remove during commit and re-reconcile.
                deleted_mid_sync.push(name.clone());
                saw_concurrent_change = true;
                continue;
            };
            if record.tree_sha256 != summary.tree_sha256 {
                saw_concurrent_change = true;
            }

            let prev_files = state.skills.get(name).map_or_default(|s| s.files.clone());
            let staged = stage_skill_dir(
                &self.skills_dir,
                &self.staging_dir,
                &self.omachine,
                &record,
                &prev_files,
                cancel,
            )
            .await?;
            staged_skills.push(staged);
        }

        // Phase 2: Commit staged directory swaps and prune stale skill directories, clearing
        // `state.root_sha256` immediately whenever `state.skills` mutates so a partial failure
        // can never later short-circuit `if_none_match` against a stale root hash.
        let commit_res: Result<()> = async {
            for staged in staged_skills {
                let (name, local_state) =
                    commit_staged_skill(&self.skills_dir, &self.staging_dir, staged).await?;
                state.root_sha256 = None;
                state.skills.insert(name, local_state);
            }
            for name in deleted_mid_sync {
                remove_skill_dir_if_present(&self.skills_dir.join(&name)).await?;
                if state.skills.remove(&name).is_some() {
                    state.root_sha256 = None;
                }
            }
            remove_stale_skill_dirs(&self.skills_dir, &remote_by_name, &mut state).await?;
            Ok(())
        }
        .await;
        if let Err(err) = commit_res {
            if state.root_sha256.is_none() {
                let _ = persist_local_state_atomic(&self.state_path, &state);
                self.snapshot_tx.send_modify(|snap| {
                    snap.root_sha256 = None;
                    snap.synced_skills = state.skills.len();
                });
            }
            return Err(err);
        }

        state.root_sha256 = (!saw_concurrent_change).then_some(list_resp.root_sha256);
        persist_local_state_atomic(&self.state_path, &state)?;

        let snap = SkillSyncSnapshot {
            skills_dir: self.skills_dir.clone(),
            root_sha256: state.root_sha256.clone(),
            synced_skills: state.skills.len(),
            last_error: None,
        };
        self.publish_snapshot_and_signal(&snap);
        info!(
            skills_dir = %self.skills_dir.display(),
            synced_skills = snap.synced_skills,
            root_sha256 = snap.root_sha256.as_deref().unwrap_or("<reconciling>"),
            "synchronized OMS skills catalog"
        );
        if saw_concurrent_change {
            self.dirty.store(true, Ordering::Release);
            self.notify.notify_one();
        }
        Ok(snap)
    }

    fn publish_snapshot_and_signal(&self, snap: &SkillSyncSnapshot) {
        let prev = self.snapshot_tx.borrow().clone();
        self.snapshot_tx.send_replace(snap.clone());
        if prev.root_sha256 != snap.root_sha256
            || prev.synced_skills != snap.synced_skills
            || prev.last_error.is_some()
        {
            emit_skills_synced_signal(
                &self.omachine,
                self.signal_namespace.as_deref(),
                snap.synced_skills,
                snap.root_sha256.as_deref(),
                None,
            );
        }
    }
}

fn emit_skills_synced_signal(
    omachine: &OMachineClient,
    signal_namespace: Option<&str>,
    synced_skills: usize,
    root_sha256: Option<&str>,
    error: Option<&str>,
) {
    let Some(ns) = signal_namespace else {
        return;
    };
    let signal_name = format!("{ns}.{SIGNAL_SUFFIX_SKILLS_SYNCED}");
    let client = omachine.clone();
    let payload = serde_json::json!({
        "synced_skills": synced_skills,
        "root_sha256": root_sha256,
        "error": error,
    });
    tokio::spawn(async move {
        if let Err(err) = client.signals().emit_simple(&signal_name, payload).await {
            debug!(signal = %signal_name, error = %err, "best-effort skill sync signal skipped");
        }
    });
}

async fn run_sync_worker(syncer: Arc<SkillSyncer>) {
    let mut retry_idx = 0_usize;
    loop {
        if !syncer.dirty.load(Ordering::Acquire) {
            if syncer
                .shutdown
                .run_until_cancelled(syncer.notify.notified())
                .await
                .is_none()
            {
                break;
            }
            if !syncer.dirty.load(Ordering::Acquire) {
                continue;
            }
        }
        if syncer.shutdown.is_cancelled() {
            break;
        }

        match syncer.reconcile_with_cancel(&syncer.shutdown).await {
            Ok(_) => {
                retry_idx = 0;
            }
            Err(WorkspaceError::Cancelled) => break,
            Err(err) => {
                let msg = err.to_string();
                warn!(error = %msg, retry_idx, "background OMS skill sync failed");
                syncer.record_error(&msg);

                let Some(&delay) = RETRY_BACKOFFS.get(retry_idx) else {
                    retry_idx = 0;
                    continue;
                };
                retry_idx += 1;
                tokio::select! {
                    () = syncer.shutdown.cancelled() => break,
                    () = syncer.notify.notified() => {
                        retry_idx = 0;
                    }
                    () = tokio::time::sleep(delay) => {
                        syncer.dirty.store(true, Ordering::Release);
                    }
                }
            }
        }
    }
    debug!("OMS skill sync worker exited cleanly");
}

fn load_local_state(state_path: &Path, skills_dir: &Path) -> LocalSyncState {
    let Ok(bytes) = std::fs::read(state_path) else {
        return LocalSyncState::default();
    };
    let Ok(mut state) = serde_json::from_slice::<LocalSyncState>(&bytes) else {
        return LocalSyncState::default();
    };
    if prune_missing_local_skills(skills_dir, &mut state) {
        state.root_sha256 = None;
    }
    state
}

fn prune_missing_local_skills(skills_dir: &Path, state: &mut LocalSyncState) -> bool {
    let mut pruned = false;
    state.skills.retain(|name, _| {
        let keep = is_valid_skill_name(name) && skills_dir.join(name).is_dir();
        if !keep {
            pruned = true;
        }
        keep
    });
    if pruned {
        state.root_sha256 = None;
    }
    pruned
}

async fn remove_stale_skill_dirs(
    skills_dir: &Path,
    remote: &BTreeMap<String, SkillSummary>,
    state: &mut LocalSyncState,
) -> Result<()> {
    let mut to_remove: HashSet<String> = state
        .skills
        .keys()
        .filter(|name| !remote.contains_key(*name))
        .cloned()
        .collect();

    if let Ok(mut entries) = tokio::fs::read_dir(skills_dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            if !remote.contains_key(name_str) {
                to_remove.insert(name_str.to_owned());
            }
        }
    }

    for name in to_remove {
        remove_skill_dir_if_present(&skills_dir.join(&name)).await?;
        if state.skills.remove(&name).is_some() {
            state.root_sha256 = None;
        }
    }
    Ok(())
}

struct StagedSkill {
    name: String,
    staging_dir: Option<PathBuf>,
    local_state: LocalSkillState,
}

impl Drop for StagedSkill {
    fn drop(&mut self) {
        if let Some(dir) = self.staging_dir.take() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

async fn remove_skill_dir_if_present(path: &Path) -> Result<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) => {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                tokio::fs::remove_dir_all(path).await?;
            } else {
                tokio::fs::remove_file(path).await?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(WorkspaceError::Io(err)),
    }
    Ok(())
}

async fn stage_skill_dir(
    skills_dir: &Path,
    staging_root: &Path,
    omachine: &OMachineClient,
    record: &SkillRecord,
    prev_files: &BTreeMap<String, String>,
    cancel: &CancelToken,
) -> Result<StagedSkill> {
    for file in &record.files {
        if !is_valid_skill_file_path(&file.path) {
            return Err(WorkspaceError::PathViolation(format!(
                "refusing invalid skill file path '{}' in skill '{}'",
                file.path, record.name
            )));
        }
    }

    let existing_dir = skills_dir.join(&record.name);
    let mut reusable_paths: HashMap<String, PathBuf> = HashMap::new();
    let mut blobs_to_download: Vec<BlobId> = Vec::new();
    let mut seen_downloads: HashSet<BlobId> = HashSet::new();

    for file in &record.files {
        let can_reuse = prev_files
            .get(&file.path)
            .is_some_and(|prev_blob| prev_blob == file.blob_id.as_str())
            && existing_file_matches(&existing_dir.join(&file.path), file.size_bytes);
        if can_reuse {
            reusable_paths.insert(file.path.clone(), existing_dir.join(&file.path));
        } else if seen_downloads.insert(file.blob_id.clone()) {
            blobs_to_download.push(file.blob_id.clone());
        }
    }

    let downloaded = download_blobs_concurrent(omachine, blobs_to_download, cancel).await?;
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let staging_dir = staging_root.join(format!(
        "{}-{:016x}",
        record.name,
        rand::rng().random::<u64>()
    ));
    let staging_dir_bg = staging_dir.clone();
    let record_files = record.files.clone();

    tokio::task::spawn_blocking(move || -> Result<()> {
        let stage_res = (|| -> Result<()> {
            std::fs::create_dir_all(&staging_dir_bg)?;
            for file in &record_files {
                let target = staging_dir_bg.join(&file.path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if let Some(src) = reusable_paths.get(&file.path) {
                    std::fs::copy(src, &target)?;
                } else if let Some(bytes) = downloaded.get(&file.blob_id) {
                    std::fs::write(&target, bytes)?;
                } else {
                    return Err(WorkspaceError::Transport(format!(
                        "missing downloaded payload for blob '{}'",
                        file.blob_id
                    )));
                }
                apply_skill_file_permissions(&target, file.executable)?;
            }
            Ok(())
        })();

        if stage_res.is_err() {
            let _ = std::fs::remove_dir_all(&staging_dir_bg);
        }
        stage_res
    })
    .await
    .map_err(|err| WorkspaceError::Process(format!("skill staging task panicked: {err}")))??;

    let files = record
        .files
        .iter()
        .map(|f| (f.path.clone(), f.blob_id.to_string()))
        .collect();
    Ok(StagedSkill {
        name: record.name.clone(),
        staging_dir: Some(staging_dir),
        local_state: LocalSkillState {
            tree_sha256: record.tree_sha256.clone(),
            files,
        },
    })
}

async fn commit_staged_skill(
    skills_dir: &Path,
    staging_root: &Path,
    mut staged: StagedSkill,
) -> Result<(String, LocalSkillState)> {
    let Some(staging_dir) = staged.staging_dir.take() else {
        return Err(WorkspaceError::Process(format!(
            "missing staged directory for skill '{}'",
            staged.name
        )));
    };
    let backup_dir = staging_root.join(format!(
        "{}-old-{:016x}",
        staged.name,
        rand::rng().random::<u64>()
    ));
    let dest_dir = skills_dir.join(&staged.name);
    tokio::task::spawn_blocking(move || -> Result<()> {
        let res = swap_directory_atomic(&staging_dir, &dest_dir, &backup_dir);
        if res.is_err() {
            let _ = std::fs::remove_dir_all(&staging_dir);
        }
        res
    })
    .await
    .map_err(|err| {
        WorkspaceError::Process(format!("skill materialization task panicked: {err}"))
    })??;

    Ok((staged.name.clone(), staged.local_state.clone()))
}

async fn download_blobs_concurrent(
    omachine: &OMachineClient,
    blob_ids: Vec<BlobId>,
    cancel: &CancelToken,
) -> Result<HashMap<BlobId, Bytes>> {
    if blob_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut downloads = stream::iter(blob_ids)
        .map(|blob_id| {
            let client = omachine.clone();
            let cancel = cancel.clone();
            async move {
                let downloaded = cancel
                    .run_until_cancelled(client.blobs().download(&blob_id))
                    .await
                    .ok_or(WorkspaceError::Cancelled)?
                    .map_err(|err| {
                        WorkspaceError::Transport(format!(
                            "blob download '{blob_id}' failed: {err}"
                        ))
                    })?;
                Ok::<(BlobId, Bytes), WorkspaceError>((blob_id, downloaded.bytes))
            }
        })
        .buffer_unordered(MAX_CONCURRENT_BLOB_DOWNLOADS);

    let mut out = HashMap::new();
    while let Some(res) = downloads.next().await {
        let (blob_id, bytes) = res?;
        out.insert(blob_id, bytes);
    }
    Ok(out)
}

fn existing_file_matches(path: &Path, expected_size: u64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_file() && !meta.file_type().is_symlink() && meta.len() == expected_size
    })
}

fn apply_skill_file_permissions(path: &Path, executable: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, executable);
    }
    Ok(())
}

fn swap_directory_atomic(staging_dir: &Path, dest_dir: &Path, backup_dir: &Path) -> Result<()> {
    let dest_exists = std::fs::symlink_metadata(dest_dir).is_ok();
    if dest_exists {
        std::fs::rename(dest_dir, backup_dir)?;
    }
    if let Err(err) = std::fs::rename(staging_dir, dest_dir) {
        if dest_exists {
            let _ = std::fs::rename(backup_dir, dest_dir);
        }
        return Err(WorkspaceError::Io(err));
    }
    if dest_exists {
        let _ = std::fs::remove_dir_all(backup_dir);
    }
    Ok(())
}

fn persist_local_state_atomic(state_path: &Path, state: &LocalSyncState) -> Result<()> {
    let encoded = serde_json::to_vec_pretty(state)
        .map_err(|err| WorkspaceError::Process(format!("encode skill sync state failed: {err}")))?;
    let parent = state_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            WorkspaceError::InvalidArgument(format!(
                "invalid skill state path '{}'",
                state_path.display()
            ))
        })?;
    let tmp_path = parent.join(format!(
        ".om-skills-state-{:016x}.tmp",
        rand::rng().random::<u64>()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(&encoded)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(WorkspaceError::Io(err));
    }
    if let Err(err) = std::fs::rename(&tmp_path, state_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(WorkspaceError::Io(err));
    }
    Ok(())
}

fn sanitize_slug(raw: &str) -> String {
    let slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if slug.is_empty() {
        "skills".to_owned()
    } else {
        slug
    }
}
