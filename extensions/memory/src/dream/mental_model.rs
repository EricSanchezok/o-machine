// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stage 3 of Cold Path `Dreamer`: diff-gated Mental Model Markdown compilation and
//! KV-cache-safe kernel `StaticSlot` projection (`<= 16,384 B` total per extension).

use async_trait::async_trait;
use proto::event::Part;
use proto::oracle::{InferenceGenerateRequest, InferenceTarget};
use proto::runtime::{MAX_SLOT_BYTES_PER_EXTENSION, StaticSlot};
use sdk::{CancelToken, OMachineClient};
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::backend::MemoryBackend;
use crate::contract::{MemoryError, MemoryRecord, MentalModelRecord, Result};
use crate::dream::race_cancel;
use crate::observer::TextGenerator;
use crate::util::{format_utc_date, sha256_hex, strip_markdown_fence, truncate_utf8_bytes};

const MAX_MEMORIES_PER_MODEL: usize = 80;

/// Async boundary projecting compiled mental models onto kernel `StaticSlot`s (`SyscallScope::Prompt`).
#[async_trait]
pub trait SlotPublisher: Send + Sync {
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
    /// Wraps an authenticated [`OMachineClient`] for `slot.put` / `slot.delete` syscalls.
    #[must_use]
    pub const fn new(omachine: OMachineClient) -> Self {
        Self { omachine }
    }
}

#[async_trait]
impl SlotPublisher for GatewaySlotPublisher {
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
/// `force_compile == true`), honoring each model's persisted `max_bytes` within the kernel's
/// `MAX_SLOT_BYTES_PER_EXTENSION` (`16,384 B`) aggregate ceiling and issuing `slot.put` only when
/// `content_sha256` changes or `force_compile` is `true`.
///
/// When `model_sync_lock` is supplied, slow LLM generation executes unlocked while the brief
/// post-generation check, `StaticSlot` update, and SQLite commit run serialized against concurrent
/// `memory.model.{set,delete}` mutations so deleted or reconfigured models are never overwritten
/// with stale compiled output.
#[allow(clippy::too_many_arguments)]
pub async fn run_mental_model_compilation(
    backend: &dyn MemoryBackend,
    generator: &dyn TextGenerator,
    slots: &dyn SlotPublisher,
    target: &InferenceTarget,
    force_compile: bool,
    now_ms: i64,
    cancel: &CancelToken,
    model_sync_lock: Option<&Mutex<()>>,
) -> Result<MentalModelStageStats> {
    if cancel.is_cancelled() {
        return Err(MemoryError::Cancelled);
    }
    let models = backend.list_mental_models().await?;
    let mut stats = MentalModelStageStats::default();

    // Reserve bytes already consumed by clean models that will NOT be recompiled this pass.
    let mut used_bytes: usize = models
        .iter()
        .filter(|m| !m.dirty && !force_compile)
        .map(|m| m.compiled_md.len())
        .sum();

    for model in models {
        if cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        if !model.dirty && !force_compile {
            continue;
        }
        let memories = backend
            .list_memories_for_bank_pattern(&model.bank_pattern, false, MAX_MEMORIES_PER_MODEL)
            .await?;

        if memories.is_empty() {
            handle_empty_bank_model(
                backend,
                slots,
                &model,
                now_ms,
                cancel,
                model_sync_lock,
                &mut used_bytes,
                &mut stats,
            )
            .await?;
            continue;
        }

        let remaining_quota = MAX_SLOT_BYTES_PER_EXTENSION.saturating_sub(used_bytes);
        let budget = model.max_bytes.min(remaining_quota);
        if budget == 0 {
            clear_budget_exhausted_dirty_flag(backend, &model, used_bytes, model_sync_lock).await?;
            continue;
        }

        let req = build_mental_model_request(&model, &memories, budget, target);
        let raw_md = race_cancel(cancel, generator.generate(req)).await?;
        let compiled_md = clamp_markdown_bytes(&raw_md, budget);
        let source_ids: Vec<String> = memories.into_iter().map(|m| m.id).collect();
        commit_compiled_mental_model(
            backend,
            slots,
            &model,
            compiled_md,
            source_ids,
            force_compile,
            now_ms,
            cancel,
            model_sync_lock,
            &mut used_bytes,
            &mut stats,
        )
        .await?;
    }

    Ok(stats)
}

#[allow(clippy::too_many_arguments)]
async fn handle_empty_bank_model(
    backend: &dyn MemoryBackend,
    slots: &dyn SlotPublisher,
    model: &MentalModelRecord,
    now_ms: i64,
    cancel: &CancelToken,
    model_sync_lock: Option<&Mutex<()>>,
    used_bytes: &mut usize,
    stats: &mut MentalModelStageStats,
) -> Result<()> {
    let _guard = acquire_optional_lock(model_sync_lock).await;
    let Some(current) = backend.get_mental_model(&model.slug).await? else {
        return Ok(());
    };
    if !same_model_definition(&current, model) {
        *used_bytes = used_bytes.saturating_add(current.compiled_md.len());
        return Ok(());
    }
    match clear_empty_mental_model(backend, slots, current, now_ms, cancel).await? {
        EmptyModelOutcome::AlreadyEmpty => {}
        EmptyModelOutcome::Cleared { slot_deleted } => {
            if slot_deleted {
                stats.slots_deleted += 1;
            }
            stats.models_recompiled += 1;
        }
    }
    Ok(())
}

async fn clear_budget_exhausted_dirty_flag(
    backend: &dyn MemoryBackend,
    model: &MentalModelRecord,
    used_bytes: usize,
    model_sync_lock: Option<&Mutex<()>>,
) -> Result<()> {
    warn!(
        slug = %model.slug,
        used_bytes,
        max_slot_bytes = MAX_SLOT_BYTES_PER_EXTENSION,
        "skipping mental model compilation: StaticSlot byte quota exhausted; clearing dirty flag"
    );
    let _guard = acquire_optional_lock(model_sync_lock).await;
    if let Some(current) = backend.get_mental_model(&model.slug).await?
        && same_model_definition(&current, model)
        && current.dirty
    {
        backend
            .save_mental_model(&MentalModelRecord {
                dirty: false,
                ..current
            })
            .await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn commit_compiled_mental_model(
    backend: &dyn MemoryBackend,
    slots: &dyn SlotPublisher,
    model: &MentalModelRecord,
    compiled_md: String,
    source_ids: Vec<String>,
    force_compile: bool,
    now_ms: i64,
    cancel: &CancelToken,
    model_sync_lock: Option<&Mutex<()>>,
    used_bytes: &mut usize,
    stats: &mut MentalModelStageStats,
) -> Result<()> {
    let new_sha = if compiled_md.is_empty() {
        String::new()
    } else {
        sha256_hex(compiled_md.as_bytes())
    };
    let _guard = acquire_optional_lock(model_sync_lock).await;
    let Some(current) = backend.get_mental_model(&model.slug).await? else {
        debug!(
            slug = %model.slug,
            "mental model deleted during compilation; discarding stale output"
        );
        return Ok(());
    };
    if !same_model_definition(&current, model) {
        debug!(
            slug = %model.slug,
            "mental model reconfigured during compilation; discarding stale output"
        );
        *used_bytes = used_bytes.saturating_add(current.compiled_md.len());
        return Ok(());
    }

    if compiled_md.is_empty() {
        if !current.content_sha256.is_empty() {
            let _ = race_cancel(cancel, slots.delete_slot(&current.slug)).await?;
            stats.slots_deleted += 1;
        }
    } else if force_compile || new_sha != current.content_sha256 {
        let slot = StaticSlot::new(&current.slug, &compiled_md).with_exposure(current.exposure);
        race_cancel(cancel, slots.put_slot(&slot)).await?;
        stats.slots_updated += 1;
    }

    *used_bytes = used_bytes.saturating_add(compiled_md.len());
    let updated = MentalModelRecord {
        compiled_md,
        content_sha256: new_sha,
        source_ids,
        dirty: false,
        updated_at_ms: now_ms,
        ..current
    };
    backend.save_mental_model(&updated).await?;
    stats.models_recompiled += 1;
    Ok(())
}

enum EmptyModelOutcome {
    AlreadyEmpty,
    Cleared { slot_deleted: bool },
}

async fn acquire_optional_lock(
    lock: Option<&Mutex<()>>,
) -> Option<tokio::sync::MutexGuard<'_, ()>> {
    match lock {
        Some(m) => Some(m.lock().await),
        None => None,
    }
}

fn same_model_definition(a: &MentalModelRecord, b: &MentalModelRecord) -> bool {
    a.bank_pattern == b.bank_pattern
        && a.exposure == b.exposure
        && a.query_prompt == b.query_prompt
        && a.max_bytes == b.max_bytes
}

async fn clear_empty_mental_model(
    backend: &dyn MemoryBackend,
    slots: &dyn SlotPublisher,
    model: MentalModelRecord,
    now_ms: i64,
    cancel: &CancelToken,
) -> Result<EmptyModelOutcome> {
    if model.compiled_md.is_empty() && model.content_sha256.is_empty() {
        if model.dirty {
            backend
                .save_mental_model(&MentalModelRecord {
                    dirty: false,
                    ..model
                })
                .await?;
        }
        return Ok(EmptyModelOutcome::AlreadyEmpty);
    }

    let mut slot_deleted = false;
    if !model.content_sha256.is_empty() {
        let _ = race_cancel(cancel, slots.delete_slot(&model.slug)).await?;
        slot_deleted = true;
    }
    let cleared = MentalModelRecord {
        compiled_md: String::new(),
        content_sha256: String::new(),
        source_ids: Vec::new(),
        dirty: false,
        updated_at_ms: now_ms,
        ..model
    };
    backend.save_mental_model(&cleared).await?;
    Ok(EmptyModelOutcome::Cleared { slot_deleted })
}
