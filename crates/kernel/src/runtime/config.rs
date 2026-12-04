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

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::capability::RunBudget;
use crate::error::{KernelError, Result};
use crate::runtime::StaticSlot;

/// Three-state hot-reload patch for optional model overrides (`bot_model`, `utility_model`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ModelOverridePatch {
    /// Leave the current override untouched (omitted in JSON).
    #[default]
    Unchanged,
    /// Clear the override so this tier falls back to `default_model` (`null` in JSON).
    Clear,
    /// Set an explicit model route/ID (non-empty string in JSON).
    Set(String),
}

impl ModelOverridePatch {
    fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }
}

impl Serialize for ModelOverridePatch {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Unchanged | Self::Clear => serializer.serialize_none(),
            Self::Set(model) => serializer.serialize_str(model),
        }
    }
}

impl<'de> Deserialize<'de> for ModelOverridePatch {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match Option::<String>::deserialize(deserializer)? {
            Some(model) => Ok(Self::Set(model)),
            None => Ok(Self::Clear),
        }
    }
}

/// Serializable read-only snapshot of all hot-reloadable runtime settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeConfigView {
    /// Primary model route/ID used by Foreground inference and Foreground compaction.
    pub default_model: String,
    /// Optional dedicated model route/ID for specialist Bot execution and Bot compaction (`None` = `default_model`).
    pub bot_model: Option<String>,
    /// Optional low-cost auxiliary model route/ID for Bot `status_note` distillation (`None` = `default_model`).
    pub utility_model: Option<String>,
    /// Deterministically sorted `Zone 0C` / `Zone B0D` static prompt slots.
    pub static_slots: Vec<StaticSlot>,
    /// Maximum total UTF-8 bytes rendered from `static_slots`.
    pub max_static_slot_bytes: usize,
    /// Maximum per-turn UTF-8 bytes accepted from dynamic `ContextHook`s.
    pub max_dynamic_hook_bytes: usize,
    /// Sliding liveness timeout in milliseconds for capability calls without `Heartbeat` progress.
    pub capability_idle_timeout_ms: u64,
    /// Repetitive capability calls before injecting a corrective warning.
    pub stuck_warn_threshold: usize,
    /// Repetitive capability calls before aborting the run.
    pub stuck_abort_threshold: usize,
    /// Maximum inline output bytes before offloading to `BlobStore` (and `read_blob` slice cap).
    pub max_inline_result_bytes: usize,
    /// Context window percentage triggering post-turn async Foreground compaction (`0` disables).
    pub foreground_compaction_watermark_pct: u8,
    /// Minimum complete `User` turn groups retained uncompressed on `Timeline::Foreground`.
    pub foreground_min_recent_groups: usize,
    /// Retention horizon in milliseconds for unpinned ephemeral blobs.
    pub ephemeral_blob_ttl_ms: u64,
    /// Maximum non-`Closed` `BotSummary` entries cached for Foreground's `Zone 3B`.
    pub bot_roster_size: usize,
    /// Bounded `PriorityInbox` depth for newly awakened `Bot`s.
    pub bot_inbox_capacity: usize,
    /// Maximum peer-to-peer `Bot -> Bot` `talk` hops.
    pub bot_max_hops: u8,
    /// Optional per-run duration/token/cost guardrails for specialist `Bot`s.
    pub bot_default_budget: RunBudget,
    /// Context window percentage triggering step-synchronous Bot compaction (`0` disables).
    pub bot_compaction_watermark_pct: u8,
    /// Minimum trailing atomic step units retained uncompressed when compacting a `Bot`.
    pub bot_min_recent_steps: usize,
    /// Maximum UTF-8 bytes stored in `BotRecord::status_note` (`0` disables).
    pub bot_max_status_note_bytes: usize,
}

/// Partial hot-reload patch applied atomically via `Kernel::update_runtime_config` or Control Plane `"config.patch"`.
///
/// Omitted fields remain unchanged. On optional model overrides (`bot_model`, `utility_model`),
/// JSON `null` (`ModelOverridePatch::Clear`) resets the override back to `default_model`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeConfigPatch {
    /// Replaces primary Foreground model route/ID.
    pub default_model: Option<String>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the specialist `Bot` model override.
    #[serde(default, skip_serializing_if = "ModelOverridePatch::is_unchanged")]
    pub bot_model: ModelOverridePatch,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the auxiliary utility model override.
    #[serde(default, skip_serializing_if = "ModelOverridePatch::is_unchanged")]
    pub utility_model: ModelOverridePatch,
    /// Replaces the entire sorted `static_slots` list.
    pub static_slots: Option<Vec<StaticSlot>>,
    /// Updates static slot byte budget.
    pub max_static_slot_bytes: Option<usize>,
    /// Updates dynamic hook byte budget.
    pub max_dynamic_hook_bytes: Option<usize>,
    /// Updates sliding capability idle timeout in milliseconds (`0` disables).
    pub capability_idle_timeout_ms: Option<u64>,
    /// Updates behavioral `StuckDetector` warning threshold.
    pub stuck_warn_threshold: Option<usize>,
    /// Updates behavioral `StuckDetector` abort threshold.
    pub stuck_abort_threshold: Option<usize>,
    /// Updates inline output offload threshold and `read_blob` slice ceiling.
    pub max_inline_result_bytes: Option<usize>,
    /// Updates Foreground compaction watermark percentage (`0..=100`).
    pub foreground_compaction_watermark_pct: Option<u8>,
    /// Updates minimum recent Foreground `User` groups kept uncompressed.
    pub foreground_min_recent_groups: Option<usize>,
    /// Updates ephemeral blob retention TTL in milliseconds.
    pub ephemeral_blob_ttl_ms: Option<u64>,
    /// Updates cached active `Bot` roster size.
    pub bot_roster_size: Option<usize>,
    /// Updates `PriorityInbox` depth for newly awakened `Bot`s.
    pub bot_inbox_capacity: Option<usize>,
    /// Updates maximum `Bot -> Bot` `talk` hop count.
    pub bot_max_hops: Option<u8>,
    /// Replaces default per-run `Bot` budget guardrails.
    pub bot_default_budget: Option<RunBudget>,
    /// Updates `Bot` compaction watermark percentage (`0..=100`).
    pub bot_compaction_watermark_pct: Option<u8>,
    /// Updates minimum recent `Bot` step units kept uncompressed.
    pub bot_min_recent_steps: Option<usize>,
    /// Updates `BotRecord::status_note` byte cap (`0` disables).
    pub bot_max_status_note_bytes: Option<usize>,
}

impl RuntimeConfigPatch {
    /// Merges every explicitly populated field from `next` into `self` for durable override layering.
    pub(crate) fn merge_from(&mut self, next: &Self) {
        if let Some(v) = &next.default_model {
            self.default_model = Some(v.trim().to_owned());
        }
        if !next.bot_model.is_unchanged() {
            self.bot_model = match &next.bot_model {
                ModelOverridePatch::Set(v) => ModelOverridePatch::Set(v.trim().to_owned()),
                other => other.clone(),
            };
        }
        if !next.utility_model.is_unchanged() {
            self.utility_model = match &next.utility_model {
                ModelOverridePatch::Set(v) => ModelOverridePatch::Set(v.trim().to_owned()),
                other => other.clone(),
            };
        }
        if let Some(slots) = &next.static_slots {
            self.static_slots = Some(slots.clone());
        }
        if let Some(v) = next.max_static_slot_bytes {
            self.max_static_slot_bytes = Some(v);
        }
        if let Some(v) = next.max_dynamic_hook_bytes {
            self.max_dynamic_hook_bytes = Some(v);
        }
        if let Some(v) = next.capability_idle_timeout_ms {
            self.capability_idle_timeout_ms = Some(v);
        }
        if let Some(v) = next.stuck_warn_threshold {
            self.stuck_warn_threshold = Some(v);
        }
        if let Some(v) = next.stuck_abort_threshold {
            self.stuck_abort_threshold = Some(v);
        }
        if let Some(v) = next.max_inline_result_bytes {
            self.max_inline_result_bytes = Some(v);
        }
        if let Some(v) = next.foreground_compaction_watermark_pct {
            self.foreground_compaction_watermark_pct = Some(v);
        }
        if let Some(v) = next.foreground_min_recent_groups {
            self.foreground_min_recent_groups = Some(v);
        }
        if let Some(v) = next.ephemeral_blob_ttl_ms {
            self.ephemeral_blob_ttl_ms = Some(v);
        }
        if let Some(v) = next.bot_roster_size {
            self.bot_roster_size = Some(v);
        }
        if let Some(v) = next.bot_inbox_capacity {
            self.bot_inbox_capacity = Some(v);
        }
        if let Some(v) = next.bot_max_hops {
            self.bot_max_hops = Some(v);
        }
        if let Some(v) = &next.bot_default_budget {
            self.bot_default_budget = Some(v.clone());
        }
        if let Some(v) = next.bot_compaction_watermark_pct {
            self.bot_compaction_watermark_pct = Some(v);
        }
        if let Some(v) = next.bot_min_recent_steps {
            self.bot_min_recent_steps = Some(v);
        }
        if let Some(v) = next.bot_max_status_note_bytes {
            self.bot_max_status_note_bytes = Some(v);
        }
    }
}

/// Immutable point-in-time snapshot shared cheaply (`Arc::clone`) across a turn or operation.
#[derive(Debug, Clone)]
pub(crate) struct LiveConfigSnapshot {
    pub(crate) default_model: String,
    pub(crate) bot_model: Option<String>,
    pub(crate) utility_model: Option<String>,
    pub(crate) static_slots: Arc<[StaticSlot]>,
    pub(crate) max_static_slot_bytes: usize,
    pub(crate) max_dynamic_hook_bytes: usize,
    pub(crate) capability_idle_timeout: Duration,
    pub(crate) stuck_warn_threshold: usize,
    pub(crate) stuck_abort_threshold: usize,
    pub(crate) max_inline_result_bytes: usize,
    pub(crate) foreground_compaction_watermark_pct: u8,
    pub(crate) foreground_min_recent_groups: usize,
    pub(crate) ephemeral_blob_ttl: Duration,
    pub(crate) bot_roster_size: usize,
    pub(crate) bot_inbox_capacity: usize,
    pub(crate) bot_max_hops: u8,
    pub(crate) bot_default_budget: RunBudget,
    pub(crate) bot_compaction_watermark_pct: u8,
    pub(crate) bot_min_recent_steps: usize,
    pub(crate) bot_max_status_note_bytes: usize,
}

impl LiveConfigSnapshot {
    /// Returns the resolved specialist `Bot` model route/ID (falling back to `default_model`).
    #[inline]
    pub(crate) fn resolved_bot_model(&self) -> &str {
        self.bot_model.as_deref().unwrap_or(&self.default_model)
    }

    /// Returns the resolved auxiliary utility model route/ID (falling back to `default_model`).
    #[inline]
    pub(crate) fn resolved_utility_model(&self) -> &str {
        self.utility_model.as_deref().unwrap_or(&self.default_model)
    }

    /// Projects this snapshot into a serializable [`RuntimeConfigView`].
    pub(crate) fn to_view(&self) -> RuntimeConfigView {
        RuntimeConfigView {
            default_model: self.default_model.clone(),
            bot_model: self.bot_model.clone(),
            utility_model: self.utility_model.clone(),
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
            ephemeral_blob_ttl_ms: u64::try_from(self.ephemeral_blob_ttl.as_millis())
                .unwrap_or(u64::MAX),
            bot_roster_size: self.bot_roster_size,
            bot_inbox_capacity: self.bot_inbox_capacity,
            bot_max_hops: self.bot_max_hops,
            bot_default_budget: self.bot_default_budget.clone(),
            bot_compaction_watermark_pct: self.bot_compaction_watermark_pct,
            bot_min_recent_steps: self.bot_min_recent_steps,
            bot_max_status_note_bytes: self.bot_max_status_note_bytes,
        }
    }
}

/// Thread-safe hot-reloadable configuration cell shared across `Kernel`, `ForegroundDriver`,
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

    /// Validates `patch` against the active snapshot without mutating live state.
    pub(crate) fn validate_patch(&self, patch: &RuntimeConfigPatch) -> Result<()> {
        let mut preview = (*self.snapshot()).clone();
        apply_model_and_slot_patch(&mut preview, patch)?;
        apply_guardrail_and_bot_patch(&mut preview, patch)?;
        Ok(())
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
    match &patch.bot_model {
        ModelOverridePatch::Unchanged => {}
        ModelOverridePatch::Clear => next.bot_model = None,
        ModelOverridePatch::Set(m) => {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'bot_model' must not be empty (pass null to clear)".to_owned(),
                ));
            }
            next.bot_model = Some(trimmed.to_owned());
        }
    }
    match &patch.utility_model {
        ModelOverridePatch::Unchanged => {}
        ModelOverridePatch::Clear => next.utility_model = None,
        ModelOverridePatch::Set(m) => {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'utility_model' must not be empty (pass null to clear)".to_owned(),
                ));
            }
            next.utility_model = Some(trimmed.to_owned());
        }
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
    if let Some(ms) = patch.ephemeral_blob_ttl_ms {
        next.ephemeral_blob_ttl = Duration::from_millis(ms);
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
    Ok(())
}

fn validate_and_sort_slots(slots: Vec<StaticSlot>) -> Result<Arc<[StaticSlot]>> {
    let mut by_id = BTreeMap::new();
    for slot in slots {
        let id = slot.slot_id.trim();
        if id.is_empty() {
            return Err(KernelError::InvalidArgument(
                "static slot 'slot_id' must not be empty".to_owned(),
            ));
        }
        by_id.insert(id.to_owned(), StaticSlot::new(id, slot.content));
    }
    let sorted: Vec<StaticSlot> = by_id.into_values().collect();
    Ok(Arc::from(sorted))
}

fn sort_and_dedup_slots(slots: Vec<StaticSlot>) -> Arc<[StaticSlot]> {
    let mut by_id = BTreeMap::new();
    for slot in slots {
        let id = slot.slot_id.trim();
        if !id.is_empty() {
            by_id.insert(id.to_owned(), StaticSlot::new(id, slot.content));
        }
    }
    let sorted: Vec<StaticSlot> = by_id.into_values().collect();
    Arc::from(sorted)
}
