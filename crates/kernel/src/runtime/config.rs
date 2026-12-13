// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hot-reloadable runtime configuration store (`LiveConfig`) backing live updates to persona
//! `StaticSlot`s, three-tier model routes, compaction watermarks, and execution guardrails
//! without restarting `Kernel` or interrupting running `Bot`s.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::identity::FieldPatch;
use proto::runtime::{
    ExtensionInferenceGuardrails, ForegroundConcurrencyConfig, RuntimeConfigPatch,
    RuntimeConfigView,
};
use proto::{ModelSlot, ReasoningEffort};

use crate::capability::RunBudget;
use crate::error::{KernelError, Result};
use crate::runtime::StaticSlot;

/// Immutable point-in-time snapshot shared cheaply (`Arc::clone`) across a turn or operation.
#[derive(Debug, Clone)]
pub(crate) struct LiveConfigSnapshot {
    pub(crate) default_model: String,
    pub(crate) default_reasoning_effort: Option<ReasoningEffort>,
    pub(crate) bot_model: Option<String>,
    pub(crate) bot_reasoning_effort: Option<ReasoningEffort>,
    pub(crate) utility_model: Option<String>,
    pub(crate) utility_reasoning_effort: Option<ReasoningEffort>,
    pub(crate) arbiter_model: Option<String>,
    pub(crate) arbiter_reasoning_effort: Option<ReasoningEffort>,
    pub(crate) static_slots: Arc<[StaticSlot]>,
    pub(crate) max_static_slot_bytes: usize,
    pub(crate) max_dynamic_hook_bytes: usize,
    pub(crate) capability_idle_timeout: Duration,
    pub(crate) stuck_warn_threshold: usize,
    pub(crate) stuck_abort_threshold: usize,
    pub(crate) max_inline_result_bytes: usize,
    pub(crate) foreground_compaction_watermark_pct: u8,
    pub(crate) foreground_min_recent_groups: usize,
    pub(crate) foreground_concurrency: ForegroundConcurrencyConfig,
    pub(crate) ephemeral_blob_ttl: Duration,
    pub(crate) media_cache_ttl: Duration,
    pub(crate) media_keep_recent_turns: usize,
    pub(crate) bot_roster_size: usize,
    pub(crate) bot_inbox_capacity: usize,
    pub(crate) bot_max_hops: u8,
    pub(crate) control_max_hops: u8,
    pub(crate) signal_max_hops: u8,
    pub(crate) signal_max_emits_per_minute: u32,
    pub(crate) bot_default_budget: RunBudget,
    pub(crate) bot_compaction_watermark_pct: u8,
    pub(crate) bot_min_recent_steps: usize,
    pub(crate) bot_max_status_note_bytes: usize,
    pub(crate) extension_inference: ExtensionInferenceGuardrails,
}

impl LiveConfigSnapshot {
    /// Resolves `(effective_model, slot_reasoning_effort)` for `slot` via [`ModelSlot::fallback_slot`]
    /// with strictly independent per-slot reasoning effort.
    #[inline]
    #[must_use]
    pub(crate) fn resolve_slot(&self, slot: ModelSlot) -> (&str, Option<ReasoningEffort>) {
        let model = slot.resolve_model(&self.default_model, |s| match s {
            ModelSlot::Default => None,
            ModelSlot::Bot => self.bot_model.as_deref(),
            ModelSlot::Utility => self.utility_model.as_deref(),
            ModelSlot::Arbiter => self.arbiter_model.as_deref(),
        });
        let effort = match slot {
            ModelSlot::Default => self.default_reasoning_effort,
            ModelSlot::Bot => self.bot_reasoning_effort,
            ModelSlot::Utility => self.utility_reasoning_effort,
            ModelSlot::Arbiter => self.arbiter_reasoning_effort,
        };
        (model, effort)
    }

    /// Projects this snapshot into a serializable [`RuntimeConfigView`].
    pub(crate) fn to_view(&self) -> RuntimeConfigView {
        RuntimeConfigView {
            default_model: self.default_model.clone(),
            default_reasoning_effort: self.default_reasoning_effort,
            bot_model: self.bot_model.clone(),
            bot_reasoning_effort: self.bot_reasoning_effort,
            utility_model: self.utility_model.clone(),
            utility_reasoning_effort: self.utility_reasoning_effort,
            arbiter_model: self.arbiter_model.clone(),
            arbiter_reasoning_effort: self.arbiter_reasoning_effort,
            static_slots: self.static_slots.to_vec(),
            max_static_slot_bytes: self.max_static_slot_bytes,
            max_dynamic_hook_bytes: self.max_dynamic_hook_bytes,
            capability_idle_timeout_ms: u64::try_from(self.capability_idle_timeout.as_millis())
                .unwrap_or(u64::MAX),
            stuck_warn_threshold: self.stuck_warn_threshold,
            stuck_abort_threshold: self.stuck_abort_threshold,
            max_inline_result_bytes: self.max_inline_result_bytes,
            foreground_compaction_watermark_pct: self.foreground_compaction_watermark_pct,
            foreground_min_recent_groups: self.foreground_min_recent_groups,
            foreground_concurrency: self.foreground_concurrency,
            ephemeral_blob_ttl_ms: u64::try_from(self.ephemeral_blob_ttl.as_millis())
                .unwrap_or(u64::MAX),
            media_cache_ttl_ms: u64::try_from(self.media_cache_ttl.as_millis()).unwrap_or(u64::MAX),
            media_keep_recent_turns: self.media_keep_recent_turns,
            bot_roster_size: self.bot_roster_size,
            bot_inbox_capacity: self.bot_inbox_capacity,
            bot_max_hops: self.bot_max_hops,
            control_max_hops: self.control_max_hops,
            signal_max_hops: self.signal_max_hops,
            signal_max_emits_per_minute: self.signal_max_emits_per_minute,
            bot_default_budget: self.bot_default_budget.clone(),
            bot_compaction_watermark_pct: self.bot_compaction_watermark_pct,
            bot_min_recent_steps: self.bot_min_recent_steps,
            bot_max_status_note_bytes: self.bot_max_status_note_bytes,
            extension_inference: self.extension_inference.clone(),
        }
    }
}

/// Thread-safe hot-reloadable configuration cell shared across `Kernel`, `TrajectoryCoordinator`,
/// `ForegroundCompactor`, `BotPool`, `Gateway`, and `ReadBlobCapability`.
#[derive(Debug)]
pub(crate) struct LiveConfig {
    current: RwLock<Arc<LiveConfigSnapshot>>,
    max_inline_atomic: Arc<AtomicUsize>,
}

impl LiveConfig {
    /// Initializes [`LiveConfig`] from a boot snapshot, sorting static slots deterministically.
    pub(crate) fn new(mut initial: LiveConfigSnapshot) -> Self {
        initial.static_slots = sort_and_dedup_slots(initial.static_slots.to_vec());
        let max_inline_atomic =
            Arc::new(AtomicUsize::new(initial.max_inline_result_bytes.max(256)));
        Self {
            current: RwLock::new(Arc::new(initial)),
            max_inline_atomic,
        }
    }

    /// Returns a cheap `O(1)` snapshot handle (`Arc::clone`) of the active runtime configuration.
    #[inline]
    pub(crate) fn snapshot(&self) -> Arc<LiveConfigSnapshot> {
        Arc::clone(
            &self
                .current
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Returns the live atomic ceiling mirrored to `ReadBlobCapability`.
    #[inline]
    pub(crate) fn max_inline_atomic(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.max_inline_atomic)
    }

    /// Returns a serializable [`RuntimeConfigView`] of the active runtime configuration.
    pub(crate) fn view(&self) -> RuntimeConfigView {
        self.snapshot().to_view()
    }

    /// Atomically replaces the entire `static_slots` list after validating and sorting by `slot_id`.
    pub(crate) fn replace_static_slots(&self, slots: Vec<StaticSlot>) -> Result<()> {
        let normalized = validate_and_sort_slots(slots)?;
        let mut guard = self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();
        next.static_slots = normalized;
        *guard = Arc::new(next);
        Ok(())
    }

    /// Validates `patch` against the active snapshot without mutating live state, returning the
    /// resulting preview snapshot for downstream cross-subsystem checks (such as Oracle validation).
    pub(crate) fn validate_patch(&self, patch: &RuntimeConfigPatch) -> Result<LiveConfigSnapshot> {
        let mut preview = (*self.snapshot()).clone();
        apply_model_and_slot_patch(&mut preview, patch)?;
        apply_guardrail_and_bot_patch(&mut preview, patch)?;
        Ok(preview)
    }

    /// Validates and atomically applies a [`RuntimeConfigPatch`], returning the updated view.
    pub(crate) fn apply_patch(&self, patch: &RuntimeConfigPatch) -> Result<RuntimeConfigView> {
        let mut guard = self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = (**guard).clone();

        apply_model_and_slot_patch(&mut next, patch)?;
        apply_guardrail_and_bot_patch(&mut next, patch)?;

        self.max_inline_atomic
            .store(next.max_inline_result_bytes.max(256), Ordering::Release);
        let view = next.to_view();
        *guard = Arc::new(next);
        Ok(view)
    }
}

fn apply_model_and_slot_patch(
    next: &mut LiveConfigSnapshot,
    patch: &RuntimeConfigPatch,
) -> Result<()> {
    if let Some(model) = &patch.default_model {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err(KernelError::InvalidArgument(
                "'default_model' must not be empty".to_owned(),
            ));
        }
        trimmed.clone_into(&mut next.default_model);
    }
    match patch.default_reasoning_effort {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => next.default_reasoning_effort = None,
        FieldPatch::Set(effort) => next.default_reasoning_effort = Some(effort),
    }
    match &patch.bot_model {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => next.bot_model = None,
        FieldPatch::Set(m) => {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'bot_model' must not be empty (pass null to clear)".to_owned(),
                ));
            }
            next.bot_model = Some(trimmed.to_owned());
        }
    }
    match patch.bot_reasoning_effort {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => next.bot_reasoning_effort = None,
        FieldPatch::Set(effort) => next.bot_reasoning_effort = Some(effort),
    }
    match &patch.utility_model {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => next.utility_model = None,
        FieldPatch::Set(m) => {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'utility_model' must not be empty (pass null to clear)".to_owned(),
                ));
            }
            next.utility_model = Some(trimmed.to_owned());
        }
    }
    match patch.utility_reasoning_effort {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => next.utility_reasoning_effort = None,
        FieldPatch::Set(effort) => next.utility_reasoning_effort = Some(effort),
    }
    match &patch.arbiter_model {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => next.arbiter_model = None,
        FieldPatch::Set(m) => {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'arbiter_model' must not be empty (pass null to clear)".to_owned(),
                ));
            }
            next.arbiter_model = Some(trimmed.to_owned());
        }
    }
    match patch.arbiter_reasoning_effort {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => next.arbiter_reasoning_effort = None,
        FieldPatch::Set(effort) => next.arbiter_reasoning_effort = Some(effort),
    }
    if let Some(slots) = &patch.static_slots {
        next.static_slots = validate_and_sort_slots(slots.clone())?;
    }
    if let Some(bytes) = patch.max_static_slot_bytes {
        next.max_static_slot_bytes = bytes;
    }
    if let Some(bytes) = patch.max_dynamic_hook_bytes {
        next.max_dynamic_hook_bytes = bytes;
    }
    Ok(())
}

fn apply_guardrail_and_bot_patch(
    next: &mut LiveConfigSnapshot,
    patch: &RuntimeConfigPatch,
) -> Result<()> {
    if let Some(pct) = patch.foreground_compaction_watermark_pct {
        if pct > 100 {
            return Err(KernelError::InvalidArgument(
                "'foreground_compaction_watermark_pct' must be <= 100".to_owned(),
            ));
        }
        next.foreground_compaction_watermark_pct = pct;
    }
    if let Some(pct) = patch.bot_compaction_watermark_pct {
        if pct > 100 {
            return Err(KernelError::InvalidArgument(
                "'bot_compaction_watermark_pct' must be <= 100".to_owned(),
            ));
        }
        next.bot_compaction_watermark_pct = pct;
    }
    if let Some(ms) = patch.capability_idle_timeout_ms {
        next.capability_idle_timeout = Duration::from_millis(ms);
    }
    if let Some(v) = patch.stuck_warn_threshold {
        next.stuck_warn_threshold = v;
    }
    if let Some(v) = patch.stuck_abort_threshold {
        next.stuck_abort_threshold = v;
    }
    if let Some(v) = patch.max_inline_result_bytes {
        next.max_inline_result_bytes = v.max(256);
    }
    if let Some(v) = patch.foreground_min_recent_groups {
        next.foreground_min_recent_groups = v;
    }
    if let Some(conc_patch) = &patch.foreground_concurrency {
        conc_patch
            .apply_to(&mut next.foreground_concurrency)
            .map_err(KernelError::InvalidArgument)?;
    }
    if let Some(ms) = patch.ephemeral_blob_ttl_ms {
        next.ephemeral_blob_ttl = Duration::from_millis(ms);
    }
    if let Some(ms) = patch.media_cache_ttl_ms {
        next.media_cache_ttl = Duration::from_millis(ms);
    }
    if let Some(v) = patch.media_keep_recent_turns {
        next.media_keep_recent_turns = v;
    }
    if let Some(v) = patch.bot_roster_size {
        next.bot_roster_size = v;
    }
    if let Some(v) = patch.bot_inbox_capacity {
        next.bot_inbox_capacity = v;
    }
    if let Some(v) = patch.bot_max_hops {
        next.bot_max_hops = v;
    }
    if let Some(v) = patch.control_max_hops {
        if v == 0 || v > 32 {
            return Err(KernelError::InvalidArgument(
                "'control_max_hops' must be within 1..=32".to_owned(),
            ));
        }
        next.control_max_hops = v;
    }
    if let Some(v) = patch.signal_max_hops {
        if v == 0 || v > 32 {
            return Err(KernelError::InvalidArgument(
                "'signal_max_hops' must be within 1..=32".to_owned(),
            ));
        }
        next.signal_max_hops = v;
    }
    if let Some(v) = patch.signal_max_emits_per_minute {
        next.signal_max_emits_per_minute = v;
    }
    if let Some(budget) = &patch.bot_default_budget {
        if let Some(max_cost) = budget.max_cost_usd
            && (!max_cost.is_finite() || max_cost < 0.0)
        {
            return Err(KernelError::InvalidArgument(
                "'bot_default_budget.max_cost_usd' must be finite and >= 0.0".to_owned(),
            ));
        }
        next.bot_default_budget = budget.clone();
    }
    if let Some(v) = patch.bot_min_recent_steps {
        next.bot_min_recent_steps = v;
    }
    if let Some(v) = patch.bot_max_status_note_bytes {
        next.bot_max_status_note_bytes = v;
    }
    if let Some(guardrails) = &patch.extension_inference {
        if let Some(max_cost) = guardrails.max_daily_cost_usd
            && (!max_cost.is_finite() || max_cost < 0.0)
        {
            return Err(KernelError::InvalidArgument(
                "'extension_inference.max_daily_cost_usd' must be finite and >= 0.0".to_owned(),
            ));
        }
        next.extension_inference = guardrails.clone();
    }
    Ok(())
}

fn validate_and_sort_slots(slots: Vec<StaticSlot>) -> Result<Arc<[StaticSlot]>> {
    let mut by_id = BTreeMap::new();
    for slot in slots {
        let id = slot.slot_id.trim();
        if id.is_empty() || id.len() > proto::policy::MAX_SLOT_ID_LEN {
            return Err(KernelError::InvalidArgument(format!(
                "static slot 'slot_id' must be 1..={} bytes",
                proto::policy::MAX_SLOT_ID_LEN
            )));
        }
        by_id.insert(
            id.to_owned(),
            StaticSlot::new(id, slot.content).with_exposure(slot.exposure),
        );
    }
    let sorted: Vec<StaticSlot> = by_id.into_values().collect();
    Ok(Arc::from(sorted))
}

fn sort_and_dedup_slots(slots: Vec<StaticSlot>) -> Arc<[StaticSlot]> {
    let mut by_id = BTreeMap::new();
    for slot in slots {
        let id = slot.slot_id.trim();
        if !id.is_empty() {
            by_id.insert(
                id.to_owned(),
                StaticSlot::new(id, slot.content).with_exposure(slot.exposure),
            );
        }
    }
    let sorted: Vec<StaticSlot> = by_id.into_values().collect();
    Arc::from(sorted)
}
