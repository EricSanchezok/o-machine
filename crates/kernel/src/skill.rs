// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cloud-authoritative `SkillRegistry` backing O-Machine's flat `Skill` primitive:
//! `StateStore` (`kernel:skill:<name>`) metadata + Git-style content-addressed `BlobStore` file
//! trees pinned per skill (`kernel:skill:<name>`) + lock-free `Arc<[SkillSummary]>` snapshots and
//! `Signal::SkillsChanged` invalidation notices.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::{Arc, RwLock};

use proto::event::BlobData;
use proto::policy::BotPolicy;
use proto::signal::Signal;
use proto::skill::{
    MAX_REMOTE_SKILLS_PER_EXTENSION, MAX_SKILL_DESCRIPTION_CHARS, MAX_SKILL_FILES,
    MAX_SKILL_TOTAL_BYTES, RemoteSkillSpec, SKILL_DIGEST_PREFIX, SKILL_ENTRY_FILE, SkillFile,
    SkillListResponse, SkillPutFile, SkillPutRequest, SkillRecord, SkillSummary,
    is_valid_skill_file_path, is_valid_skill_name,
};
use proto::{BlobId, SourceId};
use sha2::{Digest as _, Sha256};

use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::signal::SignalBus;
use crate::store::{
    BLOB_PIN_OWNER_REMOTE_SKILL_PREFIX, BLOB_PIN_OWNER_SKILL_PREFIX, BlobStore, StateStore,
};

const SKILL_STATE_PREFIX: &str = "kernel:skill:";
const DOMAIN_SKILL_TREE: &[u8] = b"omachine.skill.tree.v1\0";
const DOMAIN_SKILL_ROOT: &[u8] = b"omachine.skill.root.v1\0";

/// Result of reading a single UTF-8 file from a registered [`SkillRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFileContent {
    /// Target skill name.
    pub skill: String,
    /// Relative `POSIX` file path within the skill tree (e.g. `"SKILL.md"`).
    pub path: String,
    /// Content-addressed [`BlobId`] backing this file (usable with `read_blob` when truncated).
    pub blob_id: BlobId,
    /// Authoritative full file byte length.
    pub size_bytes: u64,
    /// Decoded UTF-8 slice (up to requested `max_bytes`).
    pub content: String,
    /// `true` when `size_bytes` exceeded `max_bytes` and only a prefix was returned.
    pub truncated: bool,
    /// Complete sorted file manifest of this skill for progressive follow-up reads.
    pub files: Vec<SkillFile>,
}

/// Validated remote skill prepared off-lock for atomic [`SkillRegistry::replace_remote_skills`].
#[derive(Debug, Clone)]
pub struct ResolvedRemoteSkill {
    name: String,
    description: String,
    requires: Vec<proto::InterfaceRequirement>,
    tree_sha256: String,
    files: Vec<SkillFile>,
}

/// Summary returned by [`SkillRegistry::replace_remote_skills`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSkillSyncOutcome {
    /// Number of ephemeral remote skills mounted for this `(source_id, epoch)`.
    pub mounted: usize,
    /// Skill names skipped because they collided with an existing cloud or peer-extension skill.
    pub skipped_conflicts: Vec<String>,
}

enum RemoteSkillSwapOutcome {
    StaleEpoch,
    Committed { changed_root: Option<String> },
}

struct SkillCache {
    by_name: BTreeMap<String, SkillRecord>,
    remote_epochs: HashMap<String, u64>,
    summaries: Arc<[SkillSummary]>,
    root_sha256: String,
}

impl SkillCache {
    fn empty() -> Self {
        let by_name = BTreeMap::new();
        let root_sha256 = compute_skill_root_sha256(&by_name);
        Self {
            by_name,
            remote_epochs: HashMap::new(),
            summaries: Arc::from([]),
            root_sha256,
        }
    }

    fn rebuild(&mut self) {
        let summaries: Vec<SkillSummary> =
            self.by_name.values().map(SkillRecord::to_summary).collect();
        self.summaries = Arc::from(summaries);
        self.root_sha256 = compute_skill_root_sha256(&self.by_name);
    }
}

/// Thread-safe, cloud-authoritative `Skill` registry owned by `Kernel`.
///
/// Persists durable cloud skills under `StateStore["kernel:skill:<name>"]` with per-skill
/// `BlobStore` ownership pins (`"kernel:skill:<name>"`), keeps a lock-free `Arc<[SkillSummary]>`
/// snapshot for zero-I/O `Zone 0B` / `Zone B0C` / `skill.list` reads, and publishes
/// [`Signal::SkillsChanged`] on every mutation.
pub struct SkillRegistry {
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    signals: Arc<SignalBus>,
    clock: Arc<dyn Clock>,
    write_lock: tokio::sync::Mutex<()>,
    cache: RwLock<SkillCache>,
}

impl std::fmt::Debug for SkillRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self
            .cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("SkillRegistry")
            .field("skills", &guard.by_name.len())
            .field("root_sha256", &guard.root_sha256)
            .finish_non_exhaustive()
    }
}

impl SkillRegistry {
    /// Creates an empty [`SkillRegistry`] backed by `(state, blobs, signals, clock)`.
    #[must_use]
    pub fn new(
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        signals: Arc<SignalBus>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            state,
            blobs,
            signals,
            clock,
            write_lock: tokio::sync::Mutex::new(()),
            cache: RwLock::new(SkillCache::empty()),
        }
    }

    /// Returns the canonical `"sha256:<64-hex>"` root digest over the sorted skill catalog.
    #[must_use]
    pub fn root_sha256(&self) -> String {
        self.cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .root_sha256
            .clone()
    }

    /// Returns an `O(1)` sorted snapshot of all [`SkillSummary`] entries.
    #[must_use]
    pub fn list_summaries(&self) -> Arc<[SkillSummary]> {
        Arc::clone(
            &self
                .cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .summaries,
        )
    }

    /// Returns sorted [`SkillSummary`] entries permitted by `policy` (`None` = unrestricted).
    #[must_use]
    pub fn summaries_for_policy(&self, policy: Option<&BotPolicy>) -> Vec<SkillSummary> {
        let summaries = self.list_summaries();
        match policy {
            None => summaries.to_vec(),
            Some(p) if p.is_unrestricted_skills() => summaries.to_vec(),
            Some(p) => summaries
                .iter()
                .filter(|s| p.allows_skill(&s.name, s.source.as_ref()))
                .cloned()
                .collect(),
        }
    }

    /// Builds a Control Plane [`SkillListResponse`], short-circuiting with `unchanged = true`
    /// when `if_none_match` equals the current `root_sha256`.
    #[must_use]
    pub fn list(&self, if_none_match: Option<&str>) -> SkillListResponse {
        let guard = self
            .cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if if_none_match
            .map(str::trim)
            .is_some_and(|tag| tag == guard.root_sha256)
        {
            return SkillListResponse {
                root_sha256: guard.root_sha256.clone(),
                unchanged: true,
                skills: Vec::new(),
            };
        }
        SkillListResponse {
            root_sha256: guard.root_sha256.clone(),
            unchanged: false,
            skills: guard.summaries.to_vec(),
        }
    }

    /// Looks up one full [`SkillRecord`] by exact skill `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<SkillRecord> {
        self.cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_name
            .get(name.trim())
            .cloned()
    }

    /// Reloads all durable cloud skills from `StateStore["kernel:skill:*"]` into memory,
    /// clears any orphaned `"kernel:remote_skill:*"` pins leaked by a prior hard crash on cold
    /// boot, and reconciles durable `"kernel:skill:<name>"` `BlobStore` pins on startup recovery.
    pub async fn reload_from_state(&self) -> Result<usize> {
        let _guard = self.write_lock.lock().await;
        let has_live_remote = !self
            .cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remote_epochs
            .is_empty();
        if !has_live_remote {
            match self
                .blobs
                .clear_pins_by_prefix(BLOB_PIN_OWNER_REMOTE_SKILL_PREFIX)
                .await
            {
                Ok(cleared) if cleared > 0 => {
                    tracing::info!(
                        cleared,
                        "reclaimed stale remote skill blob pins from previous crash"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to reclaim stale remote skill blob pins during startup recovery"
                    );
                }
            }
        }

        let rows = self.state.scan_all(SKILL_STATE_PREFIX).await?;
        let mut loaded = Vec::with_capacity(rows.len());

        for (key, value) in rows {
            let record: SkillRecord = match serde_json::from_value(value) {
                Ok(rec) => rec,
                Err(err) => {
                    tracing::warn!(key = %key, error = %err, "skipping corrupt persisted skill record");
                    continue;
                }
            };
            if let Err(reason) = record.validate() {
                tracing::warn!(key = %key, error = %reason, "skipping invalid persisted skill record");
                continue;
            }
            if record.source.is_some() {
                continue;
            }
            let ids: Vec<BlobId> = record.files.iter().map(|f| f.blob_id.clone()).collect();
            if let Err(err) = self.blobs.pin(&skill_pin_owner(&record.name), &ids).await {
                tracing::warn!(
                    skill = %record.name,
                    error = %err,
                    "failed to reconcile blob pins for persisted skill during recovery"
                );
            }
            loaded.push(record);
        }

        let count = loaded.len();
        {
            let mut cache = self
                .cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.by_name.retain(|_, rec| rec.source.is_some());
            for rec in loaded {
                cache.by_name.insert(rec.name.clone(), rec);
            }
            cache.rebuild();
        }
        Ok(count)
    }

    /// Validates, pins, persists, and publishes a durable cloud skill upsert (`put`), emitting
    /// [`Signal::SkillsChanged`] and unpinning obsolete blobs from any superseded version.
    pub async fn put(&self, req: SkillPutRequest) -> Result<SkillRecord> {
        let name = validate_skill_name(&req.name)?;
        let description = validate_skill_description(&req.description)?;
        proto::validate_interface_requirements(&req.requires).map_err(|reason| {
            KernelError::InvalidArgument(format!(
                "invalid interface requirements for skill '{name}': {reason}"
            ))
        })?;
        let files = self.resolve_put_files(req.content, req.files).await?;
        let tree_sha256 = compute_skill_tree_sha256(&name, &description, &req.requires, &files);

        let _guard = self.write_lock.lock().await;
        let previous = {
            let cache = self
                .cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = cache.by_name.get(&name)
                && existing.source.is_some()
            {
                return Err(KernelError::InvalidArgument(format!(
                    "cannot overwrite remote skill '{name}' owned by another source"
                )));
            }
            cache.by_name.get(&name).cloned()
        };

        let record = SkillRecord {
            name: name.clone(),
            description,
            source: None,
            requires: req.requires,
            tree_sha256,
            files,
            updated_at: self.clock.now_ms(),
        };
        record.validate().map_err(KernelError::InvalidArgument)?;

        let owner = skill_pin_owner(&name);
        let new_set: BTreeSet<BlobId> = record.files.iter().map(|f| f.blob_id.clone()).collect();
        let new_ids: Vec<BlobId> = new_set.iter().cloned().collect();

        // Crash-safe commit order: pin-before-write -> persist StateStore -> unpin obsolete blobs.
        self.blobs.pin(&owner, &new_ids).await?;
        self.state
            .set_typed(&skill_state_key(&name), &record)
            .await?;

        let root_sha256 = {
            let mut cache = self
                .cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.by_name.insert(name.clone(), record.clone());
            cache.rebuild();
            cache.root_sha256.clone()
        };

        if let Some(old) = previous {
            let removed: Vec<BlobId> = old
                .files
                .iter()
                .map(|f| f.blob_id.clone())
                .filter(|id| !new_set.contains(id))
                .collect();
            if !removed.is_empty()
                && let Err(err) = self.blobs.unpin(&owner, &removed).await
            {
                tracing::warn!(
                    skill = %name,
                    error = %err,
                    "failed to unpin superseded skill blobs after update"
                );
            }
        }

        self.signals.publish_fact_with(|| Signal::SkillsChanged {
            root_sha256: root_sha256.clone(),
        });
        Ok(record)
    }

    /// Removes a durable cloud skill by `name`, clearing its `BlobStore` pins and emitting
    /// [`Signal::SkillsChanged`]. Returns `Ok(false)` when absent.
    pub async fn delete(&self, name: &str) -> Result<bool> {
        let name = validate_skill_name(name)?;
        let _guard = self.write_lock.lock().await;
        {
            let cache = self
                .cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match cache.by_name.get(&name) {
                None => return Ok(false),
                Some(existing) if existing.source.is_some() => {
                    return Err(KernelError::InvalidArgument(format!(
                        "cannot delete remote skill '{name}' owned by another source"
                    )));
                }
                Some(_) => {}
            }
        }

        self.state.delete(&skill_state_key(&name)).await?;
        let root_sha256 = {
            let mut cache = self
                .cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.by_name.remove(&name);
            cache.rebuild();
            cache.root_sha256.clone()
        };

        if let Err(err) = self.blobs.clear_pins(&skill_pin_owner(&name)).await {
            tracing::warn!(
                skill = %name,
                error = %err,
                "failed to clear blob pins after deleting skill"
            );
        }

        self.signals.publish_fact_with(|| Signal::SkillsChanged {
            root_sha256: root_sha256.clone(),
        });
        Ok(true)
    }

    /// Reads one UTF-8 file from a registered skill (`path = None` defaults to `"SKILL.md"`),
    /// bounded to `max_bytes` via `O(1)` [`BlobStore::get_range`].
    pub async fn read_file(
        &self,
        name: &str,
        path: Option<&str>,
        max_bytes: usize,
    ) -> Result<SkillFileContent> {
        let clean_name = validate_skill_name(name)?;
        let rel_path = match path.map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => {
                if !is_valid_skill_file_path(p) {
                    return Err(KernelError::InvalidArgument(format!(
                        "invalid skill file path '{p}'"
                    )));
                }
                p
            }
            None => SKILL_ENTRY_FILE,
        };

        let record = self.get(&clean_name).ok_or_else(|| {
            KernelError::InvalidArgument(format!("skill '{clean_name}' not found"))
        })?;
        let idx = record
            .files
            .binary_search_by(|f| f.path.as_str().cmp(rel_path))
            .map_err(|_| {
                KernelError::InvalidArgument(format!(
                    "file '{rel_path}' not found inside skill '{clean_name}'"
                ))
            })?;
        let file = &record.files[idx];
        let limit = max_bytes.max(1);
        let raw = self.blobs.get_range(&file.blob_id, 0, limit).await?;
        let truncated = file.size_bytes > u64::try_from(raw.len()).unwrap_or(u64::MAX);
        let content = decode_utf8_prefix(&raw, truncated).ok_or_else(|| {
            KernelError::InvalidArgument(format!(
                "file '{rel_path}' inside skill '{clean_name}' is binary (non-UTF-8); use blob_id '{}'",
                file.blob_id
            ))
        })?;

        Ok(SkillFileContent {
            skill: record.name,
            path: file.path.clone(),
            blob_id: file.blob_id.clone(),
            size_bytes: file.size_bytes,
            content,
            truncated,
            files: record.files,
        })
    }

    /// Validates a batch of [`RemoteSkillSpec`] entries off-lock (names, descriptions, duplicate
    /// batch names, file manifests, `BlobStore::head` existence, and size bounds) prior to
    /// [`Self::replace_remote_skills`].
    pub async fn prepare_remote_skills(
        &self,
        specs: Vec<RemoteSkillSpec>,
    ) -> Result<Vec<ResolvedRemoteSkill>> {
        if specs.len() > MAX_REMOTE_SKILLS_PER_EXTENSION {
            return Err(KernelError::InvalidArgument(format!(
                "extension declared {} remote skills (maximum is {MAX_REMOTE_SKILLS_PER_EXTENSION})",
                specs.len()
            )));
        }
        let mut seen_names = BTreeSet::new();
        let mut prepared = Vec::with_capacity(specs.len());
        for spec in specs {
            let name = validate_skill_name(&spec.name)?;
            if !seen_names.insert(name.clone()) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate remote skill name '{name}' in skills_sync payload"
                )));
            }
            let description = validate_skill_description(&spec.description)?;
            if spec.files.is_empty() {
                return Err(KernelError::InvalidArgument(format!(
                    "remote skill '{name}' must provide a non-empty 'files' manifest"
                )));
            }
            proto::validate_interface_requirements(&spec.requires).map_err(|reason| {
                KernelError::InvalidArgument(format!(
                    "invalid interface requirements for skill '{name}': {reason}"
                ))
            })?;
            let files = self.resolve_multifile_tree(spec.files).await?;
            let tree_sha256 =
                compute_skill_tree_sha256(&name, &description, &spec.requires, &files);
            prepared.push(ResolvedRemoteSkill {
                name,
                description,
                requires: spec.requires,
                tree_sha256,
                files,
            });
        }
        Ok(prepared)
    }

    /// Atomically replaces all ephemeral remote skills mounted by `(source_id, epoch)`.
    ///
    /// - Enforces cloud-authoritative and first-owner precedence: any remote skill colliding with
    ///   a durable cloud skill (`source: None`) or another extension's active skill is skipped
    ///   with a warning instead of tearing down the caller's session.
    /// - Pins new blobs under `"kernel:remote_skill:<source_id>:<epoch>"` before publishing, and
    ///   re-verifies `is_epoch_active()` after pinning to eliminate disconnect races.
    /// - Emits [`Signal::SkillsChanged`] only when `root_sha256` actually changes.
    pub async fn replace_remote_skills<F>(
        &self,
        source_id: &SourceId,
        epoch: u64,
        prepared: Vec<ResolvedRemoteSkill>,
        is_epoch_active: F,
    ) -> Result<RemoteSkillSyncOutcome>
    where
        F: Fn() -> bool,
    {
        let _guard = self.write_lock.lock().await;
        if !is_epoch_active() {
            return Ok(RemoteSkillSyncOutcome {
                mounted: 0,
                skipped_conflicts: Vec::new(),
            });
        }

        let (old_blob_ids, accepted, skipped_conflicts) =
            self.partition_remote_skills(source_id, epoch, prepared);
        let owner = remote_skill_pin_owner(source_id, epoch);
        let new_blob_ids: BTreeSet<BlobId> = accepted
            .iter()
            .flat_map(|item| item.files.iter().map(|f| f.blob_id.clone()))
            .collect();

        if !new_blob_ids.is_empty() {
            let new_ids: Vec<BlobId> = new_blob_ids.iter().cloned().collect();
            self.blobs.pin(&owner, &new_ids).await?;
        }

        let mounted = accepted.len();
        let changed_root =
            match self.swap_remote_skills_cache(source_id, epoch, accepted, is_epoch_active) {
                RemoteSkillSwapOutcome::Committed { changed_root } => changed_root,
                RemoteSkillSwapOutcome::StaleEpoch => {
                    if !new_blob_ids.is_empty() {
                        self.clear_remote_skill_pins(&owner).await;
                    }
                    return Ok(RemoteSkillSyncOutcome {
                        mounted: 0,
                        skipped_conflicts,
                    });
                }
            };
        self.reconcile_remote_skill_pins(source_id, epoch, &owner, &old_blob_ids, &new_blob_ids)
            .await;

        if let Some(root_sha256) = changed_root {
            self.signals.publish_fact_with(|| Signal::SkillsChanged {
                root_sha256: root_sha256.clone(),
            });
        }

        Ok(RemoteSkillSyncOutcome {
            mounted,
            skipped_conflicts,
        })
    }

    fn partition_remote_skills(
        &self,
        source_id: &SourceId,
        epoch: u64,
        prepared: Vec<ResolvedRemoteSkill>,
    ) -> (BTreeSet<BlobId>, Vec<ResolvedRemoteSkill>, Vec<String>) {
        let cache = self
            .cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old_blob_ids: BTreeSet<BlobId> = cache
            .by_name
            .iter()
            .filter(|(name, rec)| {
                rec.source.as_ref() == Some(source_id)
                    && cache.remote_epochs.get(*name) == Some(&epoch)
            })
            .flat_map(|(_, rec)| rec.files.iter().map(|f| f.blob_id.clone()))
            .collect();

        let mut accepted = Vec::with_capacity(prepared.len());
        let mut skipped = Vec::new();
        for item in prepared {
            if let Some(existing) = cache.by_name.get(&item.name)
                && existing.source.as_ref() != Some(source_id)
            {
                tracing::warn!(
                    source_id = %source_id,
                    epoch,
                    skill = %item.name,
                    existing_owner = ?existing.source,
                    "skipping remote skill due to name collision with existing skill"
                );
                skipped.push(item.name);
                continue;
            }
            accepted.push(item);
        }
        (old_blob_ids, accepted, skipped)
    }

    /// Atomically replaces `source_id`'s cached remote skills while holding `cache.write()`,
    /// returning `StaleEpoch` if `is_epoch_active()` is false (closing the disconnect/supersede
    /// TOCTOU window).
    fn swap_remote_skills_cache(
        &self,
        source_id: &SourceId,
        epoch: u64,
        accepted: Vec<ResolvedRemoteSkill>,
        is_epoch_active: impl Fn() -> bool,
    ) -> RemoteSkillSwapOutcome {
        let now_ms = self.clock.now_ms();
        let mut cache = self
            .cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !is_epoch_active() {
            return RemoteSkillSwapOutcome::StaleEpoch;
        }
        let prev_root = cache.root_sha256.clone();

        let existing_keys: Vec<String> = cache
            .by_name
            .iter()
            .filter(|(_, rec)| rec.source.as_ref() == Some(source_id))
            .map(|(name, _)| name.clone())
            .collect();
        for key in existing_keys {
            cache.by_name.remove(&key);
            cache.remote_epochs.remove(&key);
        }

        for item in accepted {
            let record = SkillRecord {
                name: item.name.clone(),
                description: item.description,
                source: Some(source_id.clone()),
                requires: item.requires,
                tree_sha256: item.tree_sha256,
                files: item.files,
                updated_at: now_ms,
            };
            cache.remote_epochs.insert(item.name.clone(), epoch);
            cache.by_name.insert(item.name, record);
        }
        cache.rebuild();
        RemoteSkillSwapOutcome::Committed {
            changed_root: (cache.root_sha256 != prev_root).then(|| cache.root_sha256.clone()),
        }
    }

    async fn reconcile_remote_skill_pins(
        &self,
        source_id: &SourceId,
        epoch: u64,
        owner: &str,
        old_blob_ids: &BTreeSet<BlobId>,
        new_blob_ids: &BTreeSet<BlobId>,
    ) {
        if new_blob_ids.is_empty() {
            if !old_blob_ids.is_empty() {
                self.clear_remote_skill_pins(owner).await;
            }
            return;
        }
        let removed: Vec<BlobId> = old_blob_ids.difference(new_blob_ids).cloned().collect();
        if !removed.is_empty()
            && let Err(err) = self.blobs.unpin(owner, &removed).await
        {
            tracing::warn!(
                source_id = %source_id,
                epoch,
                error = %err,
                "failed to unpin superseded remote skill blobs"
            );
        }
    }

    /// Synchronously unmounts every remote skill belonging to `(source_id, epoch)` from the live
    /// snapshot, emits [`Signal::SkillsChanged`] if anything was removed, and returns the
    /// epoch's pin owner key for asynchronous `BlobStore` pin cleanup.
    #[must_use]
    pub fn unregister_remote_epoch_sync(&self, source_id: &SourceId, epoch: u64) -> Option<String> {
        let changed_root = {
            let mut cache = self
                .cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stale_keys: Vec<String> = cache
                .by_name
                .iter()
                .filter(|(name, rec)| {
                    rec.source.as_ref() == Some(source_id)
                        && cache.remote_epochs.get(*name) == Some(&epoch)
                })
                .map(|(name, _)| name.clone())
                .collect();
            if stale_keys.is_empty() {
                return None;
            }
            for key in stale_keys {
                cache.by_name.remove(&key);
                cache.remote_epochs.remove(&key);
            }
            cache.rebuild();
            cache.root_sha256.clone()
        };

        self.signals.publish_fact_with(|| Signal::SkillsChanged {
            root_sha256: changed_root.clone(),
        });
        Some(remote_skill_pin_owner(source_id, epoch))
    }

    /// Asynchronously releases all `BlobStore` pins held under a remote skill epoch `owner`.
    pub async fn clear_remote_skill_pins(&self, owner: &str) {
        if let Err(err) = self.blobs.clear_pins(owner).await {
            tracing::warn!(
                owner,
                error = %err,
                "failed to clear remote skill blob pins after disconnect"
            );
        }
    }

    async fn resolve_put_files(
        &self,
        content: Option<String>,
        raw_files: Vec<SkillPutFile>,
    ) -> Result<Vec<SkillFile>> {
        match (content, raw_files.is_empty()) {
            (Some(_), false) => Err(KernelError::InvalidArgument(
                "provide either 'content' or 'files', not both".to_owned(),
            )),
            (None, true) => Err(KernelError::InvalidArgument(
                "provide either 'content' or a non-empty 'files' manifest".to_owned(),
            )),
            (Some(text), true) => {
                if text.trim().is_empty() {
                    return Err(KernelError::InvalidArgument(
                        "skill 'content' must not be empty".to_owned(),
                    ));
                }
                let size_bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
                if size_bytes > MAX_SKILL_TOTAL_BYTES {
                    return Err(KernelError::InvalidArgument(format!(
                        "skill content exceeds maximum size of {MAX_SKILL_TOTAL_BYTES} bytes"
                    )));
                }
                let blob_id = self
                    .blobs
                    .put(BlobData::new(
                        "text/markdown",
                        Some(SKILL_ENTRY_FILE.to_owned()),
                        text.into_bytes(),
                    ))
                    .await?;
                Ok(vec![SkillFile {
                    path: SKILL_ENTRY_FILE.to_owned(),
                    blob_id,
                    size_bytes,
                    executable: false,
                }])
            }
            (None, false) => self.resolve_multifile_tree(raw_files).await,
        }
    }

    async fn resolve_multifile_tree(&self, raw_files: Vec<SkillPutFile>) -> Result<Vec<SkillFile>> {
        if raw_files.len() > MAX_SKILL_FILES {
            return Err(KernelError::InvalidArgument(format!(
                "skill exceeds maximum of {MAX_SKILL_FILES} files (got {})",
                raw_files.len()
            )));
        }
        let mut by_path: BTreeMap<String, SkillPutFile> = BTreeMap::new();
        for item in raw_files {
            let trimmed = item.path.trim();
            if !is_valid_skill_file_path(trimmed) {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid skill file path '{}'",
                    item.path
                )));
            }
            if by_path.contains_key(trimmed) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate skill file path '{trimmed}'"
                )));
            }
            by_path.insert(
                trimmed.to_owned(),
                SkillPutFile {
                    path: trimmed.to_owned(),
                    blob_id: item.blob_id,
                    executable: item.executable,
                },
            );
        }
        if !by_path.contains_key(SKILL_ENTRY_FILE) {
            return Err(KernelError::InvalidArgument(format!(
                "skill files must include required entry file '{SKILL_ENTRY_FILE}'"
            )));
        }

        let mut resolved = Vec::with_capacity(by_path.len());
        let mut total_bytes: u64 = 0;
        for (_, item) in by_path {
            let meta = self.blobs.head(&item.blob_id).await?;
            total_bytes = total_bytes.saturating_add(meta.size_bytes);
            if total_bytes > MAX_SKILL_TOTAL_BYTES {
                return Err(KernelError::InvalidArgument(format!(
                    "skill total size exceeds maximum of {MAX_SKILL_TOTAL_BYTES} bytes"
                )));
            }
            resolved.push(SkillFile {
                path: item.path,
                blob_id: item.blob_id,
                size_bytes: meta.size_bytes,
                executable: item.executable,
            });
        }
        Ok(resolved)
    }
}

fn validate_skill_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if !is_valid_skill_name(trimmed) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid skill name '{raw}'"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_skill_description(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_SKILL_DESCRIPTION_CHARS {
        return Err(KernelError::InvalidArgument(format!(
            "skill description must be 1..={MAX_SKILL_DESCRIPTION_CHARS} characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn skill_state_key(name: &str) -> String {
    format!("{SKILL_STATE_PREFIX}{name}")
}

fn skill_pin_owner(name: &str) -> String {
    format!("{BLOB_PIN_OWNER_SKILL_PREFIX}{name}")
}

fn remote_skill_pin_owner(source_id: &SourceId, epoch: u64) -> String {
    format!("{BLOB_PIN_OWNER_REMOTE_SKILL_PREFIX}{source_id}:{epoch}")
}

/// Computes the deterministic `"sha256:<64-hex>"` tree digest over a skill's metadata,
/// declared interface requirements, and sorted files.
#[must_use]
pub fn compute_skill_tree_sha256(
    name: &str,
    description: &str,
    requires: &[proto::InterfaceRequirement],
    files: &[SkillFile],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_SKILL_TREE);
    hash_len_str(&mut hasher, name);
    hash_len_str(&mut hasher, description);
    hasher.update((u64::try_from(files.len()).unwrap_or(u64::MAX)).to_be_bytes());
    for file in files {
        hash_len_str(&mut hasher, &file.path);
        hash_len_str(&mut hasher, file.blob_id.as_str());
        hasher.update(file.size_bytes.to_be_bytes());
        hasher.update([u8::from(file.executable)]);
    }
    if !requires.is_empty() {
        let mut canonical: Vec<(String, Vec<&str>)> = requires
            .iter()
            .map(|requirement| {
                let mut ops: Vec<&str> =
                    requirement.operations.iter().map(String::as_str).collect();
                ops.sort_unstable();
                (requirement.interface.to_string(), ops)
            })
            .collect();
        canonical.sort_unstable();
        hasher.update(b"requires\0");
        hasher.update((u64::try_from(canonical.len()).unwrap_or(u64::MAX)).to_be_bytes());
        for (interface, ops) in canonical {
            hash_len_str(&mut hasher, &interface);
            hasher.update((u64::try_from(ops.len()).unwrap_or(u64::MAX)).to_be_bytes());
            for op in ops {
                hash_len_str(&mut hasher, op);
            }
        }
    }
    format_sha256_digest(&hasher.finalize())
}

fn compute_skill_root_sha256(by_name: &BTreeMap<String, SkillRecord>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_SKILL_ROOT);
    hasher.update((u64::try_from(by_name.len()).unwrap_or(u64::MAX)).to_be_bytes());
    for (name, rec) in by_name {
        hash_len_str(&mut hasher, name);
        hash_len_str(&mut hasher, &rec.tree_sha256);
    }
    format_sha256_digest(&hasher.finalize())
}

fn hash_len_str(hasher: &mut Sha256, value: &str) {
    hasher.update((u64::try_from(value.len()).unwrap_or(u64::MAX)).to_be_bytes());
    hasher.update(value.as_bytes());
}

fn format_sha256_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(SKILL_DIGEST_PREFIX.len() + bytes.len() * 2);
    out.push_str(SKILL_DIGEST_PREFIX);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_utf8_prefix(bytes: &[u8], truncated: bool) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(valid) => Some(valid.to_owned()),
        Err(err) if truncated && err.error_len().is_none() => {
            std::str::from_utf8(&bytes[..err.valid_up_to()])
                .ok()
                .map(str::to_owned)
        }
        Err(_) => None,
    }
}
