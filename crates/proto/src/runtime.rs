// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable hot-reloadable runtime configuration, prompt slot, and run-budget contracts.

use serde::{Deserialize, Serialize};

use crate::capability::AgentExposure;
use crate::identity::FieldPatch;
use crate::oracle::{ModelSlot, ReasoningEffort};

/// Default maximum cross-extension Control Plane RPC relay hops (`4`).
pub const DEFAULT_CONTROL_MAX_HOPS: u8 = 4;

/// Default maximum causal relay hops across custom `signal.emit` chains (`4`).
pub const DEFAULT_SIGNAL_MAX_HOPS: u8 = 4;

/// Default sliding 60-second custom `signal.emit` cap per extension (`600` = 10/sec; `0` disables).
pub const DEFAULT_SIGNAL_MAX_EMITS_PER_MINUTE: u32 = 600;

/// Default prompt-cache TTL horizon in milliseconds before cold-cache historical media pruning activates (`5 mins`; `0` disables).
pub const DEFAULT_MEDIA_CACHE_TTL_MS: u64 = 300_000;

/// Default number of recent completed turns protected from cold-cache historical media pruning (`2`).
pub const DEFAULT_MEDIA_KEEP_RECENT_TURNS: usize = 2;

/// Maximum number of `ext:<id>:*` static prompt slots a single extension may maintain.
pub const MAX_SLOTS_PER_EXTENSION: usize = 16;

/// Legacy per-extension `StaticSlot` aggregate UTF-8 byte quota enforced by `oms <= v0.1.6`
/// hosts that do not advertise [`crate::contract::ExtensionFeature::SlotQuota16k`] (`8 KiB`).
pub const LEGACY_MAX_SLOT_BYTES_PER_EXTENSION: usize = 8_192;

/// Maximum aggregate UTF-8 byte length across all `ext:<id>:*` static prompt slots of one extension (`16 KiB`).
pub const MAX_SLOT_BYTES_PER_EXTENSION: usize = 16_384;

/// Resolves the live host per-extension `StaticSlot` byte quota from the negotiated
/// Extension Plane feature set: `16 KiB` when [`crate::contract::ExtensionFeature::SlotQuota16k`]
/// is present, falling back to `8 KiB` for legacy `oms <= v0.1.6` hosts.
#[must_use]
pub fn effective_slot_bytes_quota(
    negotiated_features: &std::collections::BTreeSet<String>,
) -> usize {
    if negotiated_features.contains(crate::contract::ExtensionFeature::SlotQuota16k.as_str()) {
        MAX_SLOT_BYTES_PER_EXTENSION
    } else {
        LEGACY_MAX_SLOT_BYTES_PER_EXTENSION
    }
}

/// Default maximum number of concurrent speculative Foreground trajectories (`4`).
pub const DEFAULT_FOREGROUND_MAX_CONCURRENT_TRAJECTORIES: usize = 4;

/// Hard upper ceiling for concurrent speculative Foreground trajectories (`32`).
pub const MAX_FOREGROUND_CONCURRENT_TRAJECTORIES: usize = 32;

/// Default maximum validation rebase retries (`r_max`) before acquiring the exclusive lease (`3`).
pub const DEFAULT_FOREGROUND_MAX_REBASE_RETRIES: u32 = 3;

/// Hard upper ceiling for validation rebase retries (`16`).
pub const MAX_FOREGROUND_REBASE_RETRIES: u32 = 16;

/// Default relaxed Tier-2 semantic conflict threshold (`theta_arr`) used during `OnArrive` (`0.80`).
pub const DEFAULT_FOREGROUND_ARRIVAL_CONFLICT_THRESHOLD: f64 = 0.80;

/// Default strict fail-closed Tier-2 semantic conflict threshold (`theta_val`) used during validation (`0.05`).
pub const DEFAULT_FOREGROUND_VALIDATION_CONFLICT_THRESHOLD: f64 = 0.05;

const fn default_control_max_hops() -> u8 {
    DEFAULT_CONTROL_MAX_HOPS
}

const fn default_signal_max_hops() -> u8 {
    DEFAULT_SIGNAL_MAX_HOPS
}

const fn default_signal_max_emits_per_minute() -> u32 {
    DEFAULT_SIGNAL_MAX_EMITS_PER_MINUTE
}

const fn default_media_cache_ttl_ms() -> u64 {
    DEFAULT_MEDIA_CACHE_TTL_MS
}

const fn default_media_keep_recent_turns() -> usize {
    DEFAULT_MEDIA_KEEP_RECENT_TURNS
}

const fn default_foreground_max_concurrent_trajectories() -> usize {
    DEFAULT_FOREGROUND_MAX_CONCURRENT_TRAJECTORIES
}

const fn default_foreground_max_rebase_retries() -> u32 {
    DEFAULT_FOREGROUND_MAX_REBASE_RETRIES
}

const fn default_foreground_arrival_conflict_threshold() -> f64 {
    DEFAULT_FOREGROUND_ARRIVAL_CONFLICT_THRESHOLD
}

const fn default_foreground_validation_conflict_threshold() -> f64 {
    DEFAULT_FOREGROUND_VALIDATION_CONFLICT_THRESHOLD
}

/// Hot-reloadable numeric concurrency parameters for speculative Foreground execution (Algorithm 1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForegroundConcurrencyConfig {
    /// Maximum active speculative Foreground trajectories (`1..=32`, default `4`; `1` serializes cleanly).
    #[serde(default = "default_foreground_max_concurrent_trajectories")]
    pub max_concurrent_trajectories: usize,
    /// Maximum validation rebase retries (`r_max`) before acquiring the exclusive serialization lease
    /// (`1..=16`, default `3`).
    #[serde(default = "default_foreground_max_rebase_retries")]
    pub max_rebase_retries: u32,
    /// Relaxed Tier-2 semantic conflict threshold (`theta_arr`) used during `OnArrive`
    /// (`(0.0, 1.0]`, default `0.80`).
    #[serde(default = "default_foreground_arrival_conflict_threshold")]
    pub arrival_conflict_threshold: f64,
    /// Strict fail-closed Tier-2 semantic conflict threshold (`theta_val`) used during `TryCommit`
    /// and Early Semantic Barriers (`(0.0, 1.0]`, default `0.05`).
    #[serde(default = "default_foreground_validation_conflict_threshold")]
    pub validation_conflict_threshold: f64,
}

impl Default for ForegroundConcurrencyConfig {
    #[inline]
    fn default() -> Self {
        Self {
            max_concurrent_trajectories: DEFAULT_FOREGROUND_MAX_CONCURRENT_TRAJECTORIES,
            max_rebase_retries: DEFAULT_FOREGROUND_MAX_REBASE_RETRIES,
            arrival_conflict_threshold: DEFAULT_FOREGROUND_ARRIVAL_CONFLICT_THRESHOLD,
            validation_conflict_threshold: DEFAULT_FOREGROUND_VALIDATION_CONFLICT_THRESHOLD,
        }
    }
}

impl ForegroundConcurrencyConfig {
    /// Validates every concurrency bound and threshold range (shared across `kernel` and `server`).
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_FOREGROUND_CONCURRENT_TRAJECTORIES).contains(&self.max_concurrent_trajectories)
        {
            return Err(format!(
                "'foreground_concurrency.max_concurrent_trajectories' ({}) must be within 1..={MAX_FOREGROUND_CONCURRENT_TRAJECTORIES}",
                self.max_concurrent_trajectories
            ));
        }
        if !(1..=MAX_FOREGROUND_REBASE_RETRIES).contains(&self.max_rebase_retries) {
            return Err(format!(
                "'foreground_concurrency.max_rebase_retries' ({}) must be within 1..={MAX_FOREGROUND_REBASE_RETRIES}",
                self.max_rebase_retries
            ));
        }
        if !self.arrival_conflict_threshold.is_finite()
            || self.arrival_conflict_threshold <= 0.0
            || self.arrival_conflict_threshold > 1.0
        {
            return Err(format!(
                "'foreground_concurrency.arrival_conflict_threshold' ({}) must be finite and within (0.0, 1.0]",
                self.arrival_conflict_threshold
            ));
        }
        if !self.validation_conflict_threshold.is_finite()
            || self.validation_conflict_threshold <= 0.0
            || self.validation_conflict_threshold > 1.0
        {
            return Err(format!(
                "'foreground_concurrency.validation_conflict_threshold' ({}) must be finite and within (0.0, 1.0]",
                self.validation_conflict_threshold
            ));
        }
        Ok(())
    }
}

/// Partial hot-reload patch for [`ForegroundConcurrencyConfig`] preserving omitted fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForegroundConcurrencyPatch {
    /// Updates maximum active speculative Foreground trajectories (`1..=32`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_trajectories: Option<usize>,
    /// Updates maximum validation rebase retries (`1..=16`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rebase_retries: Option<u32>,
    /// Updates relaxed Tier-2 arrival conflict threshold (`(0.0, 1.0]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrival_conflict_threshold: Option<f64>,
    /// Updates strict fail-closed Tier-2 validation conflict threshold (`(0.0, 1.0]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_conflict_threshold: Option<f64>,
}

impl ForegroundConcurrencyPatch {
    /// Returns `true` when no fields are set in this patch.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.max_concurrent_trajectories.is_none()
            && self.max_rebase_retries.is_none()
            && self.arrival_conflict_threshold.is_none()
            && self.validation_conflict_threshold.is_none()
    }

    /// Merges explicitly populated fields from `next` into `self` for durable override layering.
    pub const fn merge_from(&mut self, next: &Self) {
        if let Some(v) = next.max_concurrent_trajectories {
            self.max_concurrent_trajectories = Some(v);
        }
        if let Some(v) = next.max_rebase_retries {
            self.max_rebase_retries = Some(v);
        }
        if let Some(v) = next.arrival_conflict_threshold {
            self.arrival_conflict_threshold = Some(v);
        }
        if let Some(v) = next.validation_conflict_threshold {
            self.validation_conflict_threshold = Some(v);
        }
    }

    /// Validates and applies this partial patch onto `target` atomically (unchanged on error).
    pub fn apply_to(&self, target: &mut ForegroundConcurrencyConfig) -> Result<(), String> {
        let mut next = *target;
        if let Some(v) = self.max_concurrent_trajectories {
            next.max_concurrent_trajectories = v;
        }
        if let Some(v) = self.max_rebase_retries {
            next.max_rebase_retries = v;
        }
        if let Some(v) = self.arrival_conflict_threshold {
            next.arrival_conflict_threshold = v;
        }
        if let Some(v) = self.validation_conflict_threshold {
            next.validation_conflict_threshold = v;
        }
        next.validate()?;
        *target = next;
        Ok(())
    }
}

/// Host- or extension-configured static system-prompt block rendered in `Zone 0C` / `Zone B0D`
/// in deterministic `slot_id` lexicographical order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticSlot {
    /// Stable identifier controlling deterministic ordering in `Zone 0`.
    pub slot_id: String,
    /// Static Markdown/text content.
    pub content: String,
    /// Stage-1 mounting domain (`Foreground`, `Bot`, or `Both`; defaults to `Both`).
    #[serde(default = "AgentExposure::both")]
    pub exposure: AgentExposure,
}

impl StaticSlot {
    /// Constructs a [`StaticSlot`] mounted on both Foreground and Bots (`AgentExposure::Both`).
    #[must_use]
    pub fn new(slot_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            slot_id: slot_id.into(),
            content: content.into(),
            exposure: AgentExposure::Both,
        }
    }

    /// Sets the [`AgentExposure`] gate for this [`StaticSlot`].
    #[must_use]
    pub const fn with_exposure(mut self, exposure: AgentExposure) -> Self {
        self.exposure = exposure;
        self
    }
}

/// Optional host-configured resource ceilings per turn run (zero arbitrary `max_steps` cliffs).
///
/// All fields default to `None` so healthy long-horizon turns are governed by `Heartbeat` liveness
/// and `StuckDetector` rather than static step counters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunBudget {
    /// Optional wall-clock execution limit in milliseconds (`None` = no wall-clock ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_ms: Option<u64>,
    /// Optional cumulative token budget (`total_input_tokens + total_output_tokens`) per turn run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Optional cumulative USD cost ceiling per turn run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
}

/// Default per-call `max_tokens` ceiling applied to extension `inference.generate` calls (`0` = unlimited).
pub const DEFAULT_EXT_INFER_MAX_OUTPUT_TOKENS: u32 = 0;
/// Default concurrent in-flight `inference.generate` limit per extension (`4`; `0` = unlimited).
pub const DEFAULT_EXT_INFER_MAX_CONCURRENCY: usize = 4;
/// Default sliding 60-second request rate limit per extension (`0` = unlimited).
pub const DEFAULT_EXT_INFER_MAX_RPM: u32 = 0;
/// Default sliding 60-second total token budget per extension (`0` = unlimited).
pub const DEFAULT_EXT_INFER_MAX_TPM: u64 = 0;

/// Host-enforced rate, concurrency, output-size, and daily budget guardrails for extension
/// `inference.generate` Syscalls (hot-reloadable via `config.patch`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionInferenceGuardrails {
    /// Maximum `max_tokens` per extension call (`0` = unlimited default; when > 0, also applied when omitted).
    #[serde(default = "default_ext_infer_max_output_tokens")]
    pub max_output_tokens: u32,
    /// Maximum concurrent in-flight `inference.generate` calls per extension (`4` default; `0` = unlimited).
    #[serde(default = "default_ext_infer_max_concurrency")]
    pub max_concurrency: usize,
    /// Sliding 60-second request cap per extension (`0` = unlimited default).
    #[serde(default = "default_ext_infer_max_rpm")]
    pub max_requests_per_minute: u32,
    /// Sliding 60-second cumulative token cap per extension (`0` = unlimited default).
    #[serde(default = "default_ext_infer_max_tpm")]
    pub max_tokens_per_minute: u64,
    /// Optional rolling 24-hour cumulative token ceiling per extension (`None` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_tokens: Option<u64>,
    /// Optional rolling 24-hour cumulative USD cost ceiling per extension (`None` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_cost_usd: Option<f64>,
}

impl Default for ExtensionInferenceGuardrails {
    fn default() -> Self {
        Self {
            max_output_tokens: DEFAULT_EXT_INFER_MAX_OUTPUT_TOKENS,
            max_concurrency: DEFAULT_EXT_INFER_MAX_CONCURRENCY,
            max_requests_per_minute: DEFAULT_EXT_INFER_MAX_RPM,
            max_tokens_per_minute: DEFAULT_EXT_INFER_MAX_TPM,
            max_daily_tokens: None,
            max_daily_cost_usd: None,
        }
    }
}

const fn default_ext_infer_max_output_tokens() -> u32 {
    DEFAULT_EXT_INFER_MAX_OUTPUT_TOKENS
}

const fn default_ext_infer_max_concurrency() -> usize {
    DEFAULT_EXT_INFER_MAX_CONCURRENCY
}

const fn default_ext_infer_max_rpm() -> u32 {
    DEFAULT_EXT_INFER_MAX_RPM
}

const fn default_ext_infer_max_tpm() -> u64 {
    DEFAULT_EXT_INFER_MAX_TPM
}

/// Serializable read-only snapshot of all hot-reloadable runtime settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeConfigView {
    /// Primary model route/ID used by Foreground inference and Foreground compaction.
    pub default_model: String,
    /// Optional default reasoning effort for Foreground inference (`None` = provider default;
    /// never inherited by Bots or background compaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<ReasoningEffort>,
    /// Optional dedicated model route/ID for specialist Bot execution and Bot compaction (`None` = `default_model`).
    pub bot_model: Option<String>,
    /// Optional default reasoning effort for specialist Bot inference (`None` = provider default;
    /// never applied to Bot compaction or `status_note` distillation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_reasoning_effort: Option<ReasoningEffort>,
    /// Optional low-cost auxiliary model route/ID for Bot `status_note` distillation and
    /// `ModelSlot::Utility` extension calls (`None` = `default_model`).
    pub utility_model: Option<String>,
    /// Optional independent reasoning effort for `ModelSlot::Utility` (`None` = provider default;
    /// never inherited from `default_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utility_reasoning_effort: Option<ReasoningEffort>,
    /// Optional dedicated lightweight model route/ID for Tier-2 semantic commutativity arbitration
    /// (`None` falls back to `utility_model`, then `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arbiter_model: Option<String>,
    /// Optional independent reasoning effort for `ModelSlot::Arbiter` (`None` = provider default;
    /// never inherited from `utility_reasoning_effort` or `default_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arbiter_reasoning_effort: Option<ReasoningEffort>,
    /// Deterministically sorted `Zone 0C` / `Zone B0D` static prompt slots.
    pub static_slots: Vec<StaticSlot>,
    /// Maximum total UTF-8 bytes rendered from `static_slots`.
    pub max_static_slot_bytes: usize,
    /// Maximum per-turn UTF-8 bytes accepted from dynamic `BeforeInfer` hooks.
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
    /// Speculative concurrent Foreground trajectory limits and asymmetric Tier-2 conflict thresholds.
    #[serde(default)]
    pub foreground_concurrency: ForegroundConcurrencyConfig,
    /// Retention horizon in milliseconds for unpinned ephemeral blobs.
    pub ephemeral_blob_ttl_ms: u64,
    /// Prompt-cache TTL horizon in milliseconds before cold-cache historical media pruning activates (`0` disables).
    #[serde(default = "default_media_cache_ttl_ms")]
    pub media_cache_ttl_ms: u64,
    /// Number of recent completed turns whose media stay inline during cold-cache pruning.
    #[serde(default = "default_media_keep_recent_turns")]
    pub media_keep_recent_turns: usize,
    /// Maximum non-`Closed` `BotSummary` entries cached for Foreground's `Zone 3B`.
    pub bot_roster_size: usize,
    /// Bounded `PriorityInbox` depth for newly awakened `Bot`s.
    pub bot_inbox_capacity: usize,
    /// Maximum peer-to-peer `Bot -> Bot` `talk` hops.
    pub bot_max_hops: u8,
    /// Maximum cross-extension Control Plane RPC relay hops.
    #[serde(default = "default_control_max_hops")]
    pub control_max_hops: u8,
    /// Maximum causal relay hops across custom `signal.emit` chains.
    #[serde(default = "default_signal_max_hops")]
    pub signal_max_hops: u8,
    /// Maximum custom `signal.emit` calls per sliding 60-second window per extension (`0` disables).
    #[serde(default = "default_signal_max_emits_per_minute")]
    pub signal_max_emits_per_minute: u32,
    /// Optional per-run duration/token/cost guardrails for specialist `Bot`s.
    pub bot_default_budget: RunBudget,
    /// Context window percentage triggering step-synchronous Bot compaction (`0` disables).
    pub bot_compaction_watermark_pct: u8,
    /// Minimum trailing atomic step units retained uncompressed when compacting a `Bot`.
    pub bot_min_recent_steps: usize,
    /// Maximum UTF-8 bytes stored in `BotRecord::status_note` (`0` disables).
    pub bot_max_status_note_bytes: usize,
    /// Host-enforced guardrails for extension `inference.generate` Syscalls.
    #[serde(default)]
    pub extension_inference: ExtensionInferenceGuardrails,
}

impl RuntimeConfigView {
    /// Returns the explicit model override configured for `slot` (`None` on `Default` or unset).
    #[inline]
    #[must_use]
    pub fn slot_model_override(&self, slot: ModelSlot) -> Option<&str> {
        match slot {
            ModelSlot::Default => None,
            ModelSlot::Bot => self.bot_model.as_deref(),
            ModelSlot::Utility => self.utility_model.as_deref(),
            ModelSlot::Arbiter => self.arbiter_model.as_deref(),
        }
    }

    /// Returns the strictly independent reasoning effort configured for `slot`.
    #[inline]
    #[must_use]
    pub const fn slot_reasoning_effort(&self, slot: ModelSlot) -> Option<ReasoningEffort> {
        match slot {
            ModelSlot::Default => self.default_reasoning_effort,
            ModelSlot::Bot => self.bot_reasoning_effort,
            ModelSlot::Utility => self.utility_reasoning_effort,
            ModelSlot::Arbiter => self.arbiter_reasoning_effort,
        }
    }

    /// Resolves `(effective_model, slot_reasoning_effort)` for `slot` using [`ModelSlot::fallback_slot`].
    #[inline]
    #[must_use]
    pub fn resolve_slot(&self, slot: ModelSlot) -> (&str, Option<ReasoningEffort>) {
        let model = slot.resolve_model(&self.default_model, |s| self.slot_model_override(s));
        (model, self.slot_reasoning_effort(slot))
    }
}

/// Partial hot-reload patch applied atomically via `Kernel::update_runtime_config` or Control Plane `"config.patch"`.
///
/// Omitted fields remain unchanged. On optional model overrides (`bot_model`, `utility_model`,
/// `arbiter_model`), JSON `null` (`FieldPatch::Clear`) resets the override back to its fallback chain.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeConfigPatch {
    /// Replaces primary Foreground model route/ID.
    pub default_model: Option<String>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the Foreground reasoning effort default.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub default_reasoning_effort: FieldPatch<ReasoningEffort>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the specialist `Bot` model override.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub bot_model: FieldPatch<String>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the specialist `Bot` reasoning effort default.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub bot_reasoning_effort: FieldPatch<ReasoningEffort>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the auxiliary utility model override.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub utility_model: FieldPatch<String>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the auxiliary utility reasoning effort.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub utility_reasoning_effort: FieldPatch<ReasoningEffort>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the Tier-2 semantic arbiter model override.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub arbiter_model: FieldPatch<String>,
    /// Sets (`Set(...)`) or clears (`Clear` / JSON `null`) the Tier-2 semantic arbiter reasoning effort.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub arbiter_reasoning_effort: FieldPatch<ReasoningEffort>,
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
    /// Partially updates concurrent Foreground trajectory limits and Tier-2 conflict thresholds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_concurrency: Option<ForegroundConcurrencyPatch>,
    /// Updates ephemeral blob retention TTL in milliseconds.
    pub ephemeral_blob_ttl_ms: Option<u64>,
    /// Updates prompt-cache TTL horizon in milliseconds for cold-cache historical media pruning (`0` disables).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_cache_ttl_ms: Option<u64>,
    /// Updates number of recent completed turns whose media stay inline during cold-cache pruning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_keep_recent_turns: Option<usize>,
    /// Updates cached active `Bot` roster size.
    pub bot_roster_size: Option<usize>,
    /// Updates `PriorityInbox` depth for newly awakened `Bot`s.
    pub bot_inbox_capacity: Option<usize>,
    /// Updates maximum `Bot -> Bot` `talk` hop count.
    pub bot_max_hops: Option<u8>,
    /// Updates maximum cross-extension Control Plane RPC relay hop count (`1..=32`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_max_hops: Option<u8>,
    /// Updates maximum causal relay hop count across custom `signal.emit` chains (`1..=32`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_max_hops: Option<u8>,
    /// Updates sliding 60-second custom `signal.emit` cap per extension (`0` disables).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_max_emits_per_minute: Option<u32>,
    /// Replaces default per-run `Bot` budget guardrails.
    pub bot_default_budget: Option<RunBudget>,
    /// Updates `Bot` compaction watermark percentage (`0..=100`).
    pub bot_compaction_watermark_pct: Option<u8>,
    /// Updates minimum recent `Bot` step units kept uncompressed.
    pub bot_min_recent_steps: Option<usize>,
    /// Updates `BotRecord::status_note` byte cap (`0` disables).
    pub bot_max_status_note_bytes: Option<usize>,
    /// Replaces host-enforced extension `inference.generate` guardrails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_inference: Option<ExtensionInferenceGuardrails>,
}

impl RuntimeConfigPatch {
    /// Merges every explicitly populated field from `next` into `self` for durable override layering.
    pub fn merge_from(&mut self, next: &Self) {
        self.merge_model_and_slot_fields(next);
        self.merge_guardrail_and_bot_fields(next);
    }

    fn merge_model_and_slot_fields(&mut self, next: &Self) {
        if let Some(v) = &next.default_model {
            self.default_model = Some(v.trim().to_owned());
        }
        if !next.default_reasoning_effort.is_unchanged() {
            self.default_reasoning_effort = next.default_reasoning_effort.clone();
        }
        merge_trimmed_model_patch(&mut self.bot_model, &next.bot_model);
        if !next.bot_reasoning_effort.is_unchanged() {
            self.bot_reasoning_effort = next.bot_reasoning_effort.clone();
        }
        merge_trimmed_model_patch(&mut self.utility_model, &next.utility_model);
        if !next.utility_reasoning_effort.is_unchanged() {
            self.utility_reasoning_effort = next.utility_reasoning_effort.clone();
        }
        merge_trimmed_model_patch(&mut self.arbiter_model, &next.arbiter_model);
        if !next.arbiter_reasoning_effort.is_unchanged() {
            self.arbiter_reasoning_effort = next.arbiter_reasoning_effort.clone();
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
    }

    fn merge_guardrail_and_bot_fields(&mut self, next: &Self) {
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
        if let Some(incoming) = &next.foreground_concurrency
            && !incoming.is_empty()
        {
            self.foreground_concurrency
                .get_or_insert_with(ForegroundConcurrencyPatch::default)
                .merge_from(incoming);
        }
        if let Some(v) = next.ephemeral_blob_ttl_ms {
            self.ephemeral_blob_ttl_ms = Some(v);
        }
        if let Some(v) = next.media_cache_ttl_ms {
            self.media_cache_ttl_ms = Some(v);
        }
        if let Some(v) = next.media_keep_recent_turns {
            self.media_keep_recent_turns = Some(v);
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
        if let Some(v) = next.control_max_hops {
            self.control_max_hops = Some(v);
        }
        if let Some(v) = next.signal_max_hops {
            self.signal_max_hops = Some(v);
        }
        if let Some(v) = next.signal_max_emits_per_minute {
            self.signal_max_emits_per_minute = Some(v);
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
        if let Some(v) = &next.extension_inference {
            self.extension_inference = Some(v.clone());
        }
    }
}

fn merge_trimmed_model_patch(target: &mut FieldPatch<String>, next: &FieldPatch<String>) {
    if !next.is_unchanged() {
        *target = match next {
            FieldPatch::Set(v) => FieldPatch::Set(v.trim().to_owned()),
            other => other.clone(),
        };
    }
}
