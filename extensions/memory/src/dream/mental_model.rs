// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stage 3 of Cold Path `Dreamer`: diff-gated Mental Model Markdown compilation and
//! KV-cache-safe kernel `StaticSlot` projection bounded to the live negotiated host quota
//! (`8 KiB` on legacy `oms <= v0.1.6` hosts, `16 KiB` when `ExtensionFeature::SlotQuota16k` is
//! negotiated).

use std::collections::BTreeMap;

use async_trait::async_trait;
use proto::event::Part;
use proto::oracle::{InferenceGenerateRequest, InferenceTarget};
use proto::runtime::{MAX_SLOT_BYTES_PER_EXTENSION, StaticSlot};
use sdk::{CancelToken, OMachineClient};
use tracing::{debug, warn};

use crate::backend::{CommitMentalModelOutcome, MemoryBackend, VersionedMentalModel};
use crate::contract::{MemoryError, MemoryRecord, MentalModelRecord, Result};
use crate::dream::race_cancel;
use crate::observer::TextGenerator;
use crate::util::{format_utc_date, sha256_hex, strip_markdown_fence, truncate_utf8_bytes};

const MAX_MEMORIES_PER_MODEL: usize = 80;
const MAX_SLOT_CONVERGE_ATTEMPTS: usize = 3;

/// Async boundary projecting compiled mental models onto kernel `StaticSlot`s (`SyscallScope::Prompt`).
#[async_trait]
pub trait SlotPublisher: Send + Sync {
    /// Lists currently mounted `ext:memory:*` slots (returning relative slugs without prefix).
    async fn list_slots(&self) -> Result<Vec<StaticSlot>> {
        Ok(Vec::new())
    }

    /// Creates or updates a `StaticSlot` using its relative slug (kernel prepends `ext:memory:`).
    async fn put_slot(&self, slot: &StaticSlot) -> Result<()>;

    /// Deletes a `StaticSlot` by relative slug when its backing bank has zero active memories.
    async fn delete_slot(&self, slot_id: &str) -> Result<bool>;
}

/// Production [`SlotPublisher`] backed by `OMachineClient::slots()`.
#[derive(Clone)]
pub struct GatewaySlotPublisher {
    omachine: OMachineClient,
}

impl std::fmt::Debug for GatewaySlotPublisher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewaySlotPublisher")
            .finish_non_exhaustive()
    }
}

impl GatewaySlotPublisher {
    /// Wraps an authenticated [`OMachineClient`] for `slot.{list,put,delete}` syscalls.
    #[must_use]
    pub const fn new(omachine: OMachineClient) -> Self {
        Self { omachine }
    }
}

#[async_trait]
impl SlotPublisher for GatewaySlotPublisher {
    async fn list_slots(&self) -> Result<Vec<StaticSlot>> {
        self.omachine
            .slots()
            .list()
            .await
            .map_err(|err| MemoryError::Transport(format!("slot.list: {err}")))
    }

    async fn put_slot(&self, slot: &StaticSlot) -> Result<()> {
        self.omachine
            .slots()
            .put_slot(slot)
            .await
            .map(|_| ())
            .map_err(|err| MemoryError::Transport(format!("slot.put '{}': {err}", slot.slot_id)))
    }

    async fn delete_slot(&self, slot_id: &str) -> Result<bool> {
        self.omachine
            .slots()
            .delete(slot_id)
            .await
            .map_err(|err| MemoryError::Transport(format!("slot.delete '{slot_id}': {err}")))
    }
}

/// Counters produced by Stage 3 diff-gated Mental Model compilation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MentalModelStageStats {
    /// Number of standing models evaluated/recompiled.
    pub models_recompiled: u64,
    /// Number of `slot.put` RPCs actually issued (when SHA-256 changed or `force_compile` is set).
    pub slots_updated: u64,
    /// Number of `slot.delete` RPCs issued when active bank memories became empty.
    pub slots_deleted: u64,
}

/// Execution parameters controlling a Stage 3 mental model compilation pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MentalModelCompileOptions {
    /// Live host per-extension `StaticSlot` aggregate byte quota (`8_192` on legacy `oms <= v0.1.6`
    /// hosts, `16_384` when `ExtensionFeature::SlotQuota16k` is negotiated).
    pub host_slot_quota: usize,
    /// When `true`, recompiles every standing mental model even if `dirty == false`.
    pub force_compile: bool,
    /// Authoritative Unix epoch ms timestamp stamped on compiled records.
    pub now_ms: i64,
}

impl MentalModelCompileOptions {
    /// Constructs compilation options for `now_ms` with the full `16 KiB` host quota and
    /// `force_compile = false`.
    #[must_use]
    pub const fn new(now_ms: i64) -> Self {
        Self {
            host_slot_quota: MAX_SLOT_BYTES_PER_EXTENSION,
            force_compile: false,
            now_ms,
        }
    }

    /// Overrides the live host per-extension `StaticSlot` byte quota.
    #[must_use]
    pub const fn with_host_slot_quota(mut self, host_slot_quota: usize) -> Self {
        self.host_slot_quota = host_slot_quota;
        self
    }

    /// Sets whether all models should be recompiled regardless of their `dirty` flag.
    #[must_use]
    pub const fn with_force_compile(mut self, force_compile: bool) -> Self {
        self.force_compile = force_compile;
        self
    }
}

/// Builds a concise Markdown mental-model compilation prompt bounded to `max_bytes`.
#[must_use]
pub fn build_mental_model_request(
    model: &MentalModelRecord,
    memories: &[MemoryRecord],
    max_bytes: usize,
    target: &InferenceTarget,
) -> InferenceGenerateRequest {
    let system = format!(
        "You are compiling a standing mental model Markdown card for O-Machine's static prompt prefix.\n\
         Goal: {}\n\
         Rules:\n\
         1. Output ONLY clean, factual Markdown (concise headings and bullet points; no surrounding code fences or preamble).\n\
         2. Keep total output strictly under {max_bytes} UTF-8 bytes (CJK characters use 3 UTF-8 bytes each).\n\
         3. Prioritize `observation` syntheses and `explicit` facts; merge overlapping bullets and preserve concrete dates/names.\n\
         4. Do NOT speculate or add details absent from ACTIVE_MEMORIES.",
        model.query_prompt
    );

    let mut lines = Vec::with_capacity(memories.len());
    for mem in memories {
        let date = format_utc_date(mem.valid_from_ms.unwrap_or(mem.ingested_at_ms));
        lines.push(format!(
            "- [{date} | {} | {} | {}] {}",
            mem.bank, mem.kind, mem.origin, mem.content
        ));
    }
    let user = format!(
        "MODEL_SLUG: {}\nBANK_PATTERN: {}\nACTIVE_MEMORIES:\n{}",
        model.slug,
        model.bank_pattern,
        lines.join("\n")
    );

    InferenceGenerateRequest {
        target: target.clone(),
        system: vec![Part::text(system)],
        parts: vec![Part::text(user)],
        temperature: Some(0.1),
        max_tokens: None,
        extra: None,
    }
}

/// Truncates compiled Markdown safely within `max_bytes` UTF-8 bytes, preferring line boundaries.
#[must_use]
pub fn clamp_markdown_bytes(raw: &str, max_bytes: usize) -> String {
    let cleaned = strip_markdown_fence(raw.trim()).trim();
    if cleaned.len() <= max_bytes {
        return cleaned.to_owned();
    }
    let clipped = truncate_utf8_bytes(cleaned, max_bytes);
    if let Some(last_nl) = clipped.rfind('\n')
        && last_nl >= max_bytes / 2
    {
        return clipped[..last_nl].trim_end().to_owned();
    }
    clipped.trim_end().to_owned()
}

/// Executes Stage 3 diff-gated mental model compilation across dirty models (or all models when
/// `opts.force_compile == true`), honoring each model's persisted `max_bytes` within the live
/// negotiated `opts.host_slot_quota` ceiling.
///
/// Uses SQLite-first optimistic concurrency (`mental_models.revision`) so slow unlocked LLM
/// compilation can never publish forgotten memories to `Zone 0`, clear `dirty = 1` set by a
/// concurrent `remember`/`forget`, resurrect a deleted model, or hold any lock across RPC awaits.
pub async fn run_mental_model_compilation(
    backend: &dyn MemoryBackend,
    generator: &dyn TextGenerator,
    slots: &dyn SlotPublisher,
    target: &InferenceTarget,
    opts: MentalModelCompileOptions,
    cancel: &CancelToken,
) -> Result<MentalModelStageStats> {
    if cancel.is_cancelled() {
        return Err(MemoryError::Cancelled);
    }
    let mut run = ModelCompilationRun {
        backend,
        generator,
        slots,
        target,
        host_slot_quota: opts.host_slot_quota.min(MAX_SLOT_BYTES_PER_EXTENSION),
        force_compile: opts.force_compile,
        now_ms: opts.now_ms,
        cancel,
        used_bytes: 0,
        stats: MentalModelStageStats::default(),
    };
    run.execute().await?;
    Ok(run.stats)
}

struct PendingModelCandidate {
    entry: VersionedMentalModel,
    memories: Vec<MemoryRecord>,
}

struct ModelCompilationRun<'a> {
    backend: &'a dyn MemoryBackend,
    generator: &'a dyn TextGenerator,
    slots: &'a dyn SlotPublisher,
    target: &'a InferenceTarget,
    host_slot_quota: usize,
    force_compile: bool,
    now_ms: i64,
    cancel: &'a CancelToken,
    used_bytes: usize,
    stats: MentalModelStageStats,
}

impl ModelCompilationRun<'_> {
    async fn execute(&mut self) -> Result<()> {
        // Snapshot models + revisions strictly BEFORE querying memories so any concurrent
        // `remember`, `forget`, `model.set`, or `model.delete` advances `revision` and causes
        // conditional commit to discard stale compilation output cleanly.
        let entries = self.backend.list_mental_models_with_revision().await?;

        self.used_bytes = entries
            .iter()
            .filter(|e| !e.model.dirty && !self.force_compile)
            .map(|e| e.model.compiled_md.len())
            .sum();

        let mut pending: Vec<PendingModelCandidate> = Vec::new();
        for entry in entries {
            if self.cancel.is_cancelled() {
                return Err(MemoryError::Cancelled);
            }
            if !entry.model.dirty && !self.force_compile {
                continue;
            }
            let memories = self
                .backend
                .list_memories_for_bank_pattern(
                    &entry.model.bank_pattern,
                    false,
                    true,
                    MAX_MEMORIES_PER_MODEL,
                )
                .await?;
            if memories.is_empty() {
                self.handle_empty_bank_model(&entry).await?;
            } else {
                pending.push(PendingModelCandidate { entry, memories });
            }
        }

        if pending.is_empty() {
            return Ok(());
        }

        // Compute fair per-model budgets when active models' configured budgets exceed a legacy
        // host quota (e.g. `14 KiB` seeded defaults connected to an `8 KiB` `oms <= v0.1.6` host)
        // so `peer_profiles` never starves `self_private`.
        let initial_available = self.host_slot_quota.saturating_sub(self.used_bytes);
        let requested_sum: usize = pending.iter().map(|p| p.entry.model.max_bytes).sum();
        let needs_proportional_scaling = requested_sum > initial_available && initial_available > 0;

        for candidate in pending {
            if self.cancel.is_cancelled() {
                return Err(MemoryError::Cancelled);
            }
            let remaining_quota = self.host_slot_quota.saturating_sub(self.used_bytes);
            let target_budget = if needs_proportional_scaling {
                scale_budget_proportionally(
                    candidate.entry.model.max_bytes,
                    initial_available,
                    requested_sum,
                )
                .min(remaining_quota)
            } else {
                candidate.entry.model.max_bytes.min(remaining_quota)
            };

            if target_budget == 0 {
                self.clear_budget_exhausted_dirty_flag(&candidate.entry)
                    .await?;
                continue;
            }

            self.compile_and_commit_model(candidate, target_budget)
                .await?;
        }
        Ok(())
    }

    async fn handle_empty_bank_model(&mut self, entry: &VersionedMentalModel) -> Result<()> {
        let model = &entry.model;
        if model.compiled_md.is_empty() && model.content_sha256.is_empty() {
            if model.dirty {
                let _ = self
                    .backend
                    .clear_mental_model_dirty_if_revision(&model.slug, entry.revision)
                    .await?;
            }
            return Ok(());
        }

        let prev_had_slot = !model.content_sha256.is_empty();
        let cleared = MentalModelRecord {
            compiled_md: String::new(),
            content_sha256: String::new(),
            source_ids: Vec::new(),
            dirty: false,
            updated_at_ms: self.now_ms,
            ..model.clone()
        };
        let CommitMentalModelOutcome::Committed { new_revision } = self
            .backend
            .commit_mental_model_compilation(&cleared, entry.revision)
            .await?
        else {
            debug!(
                slug = %model.slug,
                "mental model changed before empty-bank clear; skipping stale clear"
            );
            self.account_current_bytes(&model.slug).await?;
            return Ok(());
        };

        if prev_had_slot {
            if let Err(err) = race_cancel(self.cancel, self.slots.delete_slot(&model.slug)).await {
                let _ = self
                    .backend
                    .mark_mental_model_dirty_if_revision(&model.slug, new_revision)
                    .await;
                return Err(err);
            }
            self.stats.slots_deleted += 1;
            self.converge_if_advanced(&model.slug, new_revision).await;
        }
        self.stats.models_recompiled += 1;
        Ok(())
    }

    async fn clear_budget_exhausted_dirty_flag(
        &mut self,
        entry: &VersionedMentalModel,
    ) -> Result<()> {
        warn!(
            slug = %entry.model.slug,
            used_bytes = self.used_bytes,
            max_slot_bytes = self.host_slot_quota,
            "skipping mental model compilation: StaticSlot byte quota exhausted; clearing dirty flag"
        );
        if entry.model.dirty {
            let _ = self
                .backend
                .clear_mental_model_dirty_if_revision(&entry.model.slug, entry.revision)
                .await?;
        }
        Ok(())
    }

    async fn compile_and_commit_model(
        &mut self,
        candidate: PendingModelCandidate,
        budget: usize,
    ) -> Result<()> {
        let model = &candidate.entry.model;
        let req = build_mental_model_request(model, &candidate.memories, budget, self.target);
        let raw_md = race_cancel(self.cancel, self.generator.generate(req)).await?;
        let compiled_md = clamp_markdown_bytes(&raw_md, budget);
        let new_sha = if compiled_md.is_empty() {
            String::new()
        } else {
            sha256_hex(compiled_md.as_bytes())
        };
        let source_ids: Vec<String> = candidate.memories.into_iter().map(|m| m.id).collect();
        let prev_sha = model.content_sha256.clone();

        let updated = MentalModelRecord {
            compiled_md: compiled_md.clone(),
            content_sha256: new_sha.clone(),
            source_ids,
            dirty: false,
            updated_at_ms: self.now_ms,
            ..model.clone()
        };

        let CommitMentalModelOutcome::Committed { new_revision } = self
            .backend
            .commit_mental_model_compilation(&updated, candidate.entry.revision)
            .await?
        else {
            debug!(
                slug = %model.slug,
                "mental model modified, marked dirty, or deleted during compilation; discarding stale output"
            );
            self.account_current_bytes(&model.slug).await?;
            return Ok(());
        };

        let rpc_res = if compiled_md.is_empty() {
            if prev_sha.is_empty() {
                Ok(false)
            } else {
                race_cancel(self.cancel, self.slots.delete_slot(&model.slug))
                    .await
                    .map(|_| {
                        self.stats.slots_deleted += 1;
                        true
                    })
            }
        } else if self.force_compile || new_sha != prev_sha {
            let slot = StaticSlot::new(&model.slug, &compiled_md).with_exposure(model.exposure);
            race_cancel(self.cancel, self.slots.put_slot(&slot))
                .await
                .map(|()| {
                    self.stats.slots_updated += 1;
                    true
                })
        } else {
            Ok(false)
        };

        match rpc_res {
            Ok(did_rpc) => {
                if did_rpc {
                    self.converge_if_advanced(&model.slug, new_revision).await;
                }
            }
            Err(err) => {
                let _ = self
                    .backend
                    .mark_mental_model_dirty_if_revision(&model.slug, new_revision)
                    .await;
                return Err(err);
            }
        }

        self.used_bytes = self.used_bytes.saturating_add(compiled_md.len());
        self.stats.models_recompiled += 1;
        Ok(())
    }

    async fn account_current_bytes(&mut self, slug: &str) -> Result<()> {
        if let Some(current) = self.backend.get_mental_model(slug).await? {
            self.used_bytes = self.used_bytes.saturating_add(current.compiled_md.len());
        }
        Ok(())
    }

    async fn converge_if_advanced(&self, slug: &str, committed_revision: u64) {
        let changed = match self.backend.get_mental_model_with_revision(slug).await {
            Ok(Some(latest)) => latest.revision != committed_revision,
            Ok(None) => true,
            Err(_) => false,
        };
        if changed {
            let _ =
                converge_slot_for_slug(self.backend, self.slots, slug, self.host_slot_quota).await;
        }
    }
}

/// Projects the full persisted SQLite `mental_models` table onto the kernel's `ext:memory:*`
/// `StaticSlot` set strictly within `host_slot_quota` in three quota-safe phases:
/// 1. Delete orphan or empty slots (frees slots & bytes).
/// 2. Update shrinking slots (frees bytes before any growth).
/// 3. Create, grow, or update exposure on remaining drifted slots.
pub(crate) async fn reconcile_mental_model_slots(
    backend: &dyn MemoryBackend,
    slots: &dyn SlotPublisher,
    host_slot_quota: usize,
) -> Result<()> {
    let models = backend.list_mental_models().await?;
    let live_slots = slots.list_slots().await?;
    let live_map: BTreeMap<String, StaticSlot> = live_slots
        .into_iter()
        .map(|s| (s.slot_id.clone(), s))
        .collect();

    let desired_map = build_desired_slot_map(&models, host_slot_quota);

    // Phase 1: delete slots absent from desired map (orphans / cleared / deleted models).
    for slug in live_map.keys() {
        if !desired_map.contains_key(slug) {
            let _ = slots.delete_slot(slug).await?;
        }
    }

    // Phase 2: put slots that shrink in byte size first so intermediate aggregate bytes never
    // exceed `host_slot_quota`.
    for (slug, desired) in &desired_map {
        if let Some(live) = live_map.get(slug)
            && desired.content.len() < live.content.len()
        {
            slots.put_slot(desired).await?;
        }
    }

    // Phase 3: put remaining missing, grown, content-changed, or exposure-changed slots.
    for (slug, desired) in &desired_map {
        let needs_put = match live_map.get(slug) {
            None => true,
            Some(live) => {
                desired.content.len() >= live.content.len()
                    && (live.content != desired.content || live.exposure != desired.exposure)
            }
        };
        if needs_put {
            slots.put_slot(desired).await?;
        }
    }

    Ok(())
}

/// Converges one `StaticSlot` slug to match the latest committed SQLite state without holding any
/// lock across network RPC awaits (re-checks monotonic `revision` after each RPC up to a small
/// bounded number of retries).
pub(crate) async fn converge_slot_for_slug(
    backend: &dyn MemoryBackend,
    slots: &dyn SlotPublisher,
    slug: &str,
    host_slot_quota: usize,
) -> Result<()> {
    let effective_quota = host_slot_quota.min(MAX_SLOT_BYTES_PER_EXTENSION);
    for _ in 0..MAX_SLOT_CONVERGE_ATTEMPTS {
        let snapshot = backend.get_mental_model_with_revision(slug).await?;
        let snap_rev = snapshot.as_ref().map(|e| e.revision);
        match snapshot {
            None => {
                let _ = slots.delete_slot(slug).await?;
            }
            Some(entry) if entry.model.compiled_md.is_empty() => {
                let _ = slots.delete_slot(slug).await?;
            }
            Some(entry) => {
                let budget = entry.model.max_bytes.min(effective_quota);
                let content = clamp_markdown_bytes(&entry.model.compiled_md, budget);
                if content.is_empty() {
                    let _ = slots.delete_slot(slug).await?;
                } else {
                    let slot = StaticSlot::new(slug, content).with_exposure(entry.model.exposure);
                    slots.put_slot(&slot).await?;
                }
            }
        }
        let after_rev = backend
            .get_mental_model_with_revision(slug)
            .await?
            .map(|e| e.revision);
        if after_rev == snap_rev {
            return Ok(());
        }
    }
    Ok(())
}

fn build_desired_slot_map(
    models: &[MentalModelRecord],
    host_slot_quota: usize,
) -> BTreeMap<String, StaticSlot> {
    let effective_quota = host_slot_quota.min(MAX_SLOT_BYTES_PER_EXTENSION);
    let non_empty: Vec<&MentalModelRecord> = models
        .iter()
        .filter(|m| !m.compiled_md.is_empty())
        .collect();
    let total_bytes: usize = non_empty.iter().map(|m| m.compiled_md.len()).sum();
    let needs_scaling = total_bytes > effective_quota && effective_quota > 0;

    let mut desired = BTreeMap::new();
    let mut remaining = effective_quota;
    for model in non_empty {
        if remaining == 0 {
            break;
        }
        let cap = if needs_scaling {
            scale_budget_proportionally(model.compiled_md.len(), effective_quota, total_bytes)
                .min(remaining)
        } else {
            model.max_bytes.min(remaining)
        };
        if cap == 0 {
            continue;
        }
        let content = clamp_markdown_bytes(&model.compiled_md, cap);
        if content.is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(content.len());
        desired.insert(
            model.slug.clone(),
            StaticSlot::new(&model.slug, content).with_exposure(model.exposure),
        );
    }
    desired
}

fn scale_budget_proportionally(weight: usize, total_budget: usize, total_weight: usize) -> usize {
    if total_weight == 0 || total_budget == 0 || weight == 0 {
        return 0;
    }
    let scaled = (u128::try_from(weight).unwrap_or(0) * u128::try_from(total_budget).unwrap_or(0))
        / u128::try_from(total_weight).unwrap_or(1);
    usize::try_from(scaled).unwrap_or(total_budget)
}
