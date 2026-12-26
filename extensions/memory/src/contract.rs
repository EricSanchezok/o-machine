// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical constants, typed errors, epistemic/ACL enums, and wire/CLI DTOs for `om-ext-memory`.

use std::fmt;

use proto::{AgentExposure, BotId, SourceId};
#[cfg(feature = "host")]
use sdk::ExtensionHandlerError;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical extension identifier declared in `extension.toml`.
pub const MEMORY_EXTENSION_ID: &str = "memory";
/// Capability group name registered on the Extension Plane (`memory__<tool>`).
pub const MEMORY_CAPABILITY_GROUP: &str = "memory";
/// Control Plane namespace registered by this extension (`memory.*`).
pub const MEMORY_CONTROL_NAMESPACE: &str = "memory";
/// Versioned Control Plane & Capability interface contract provided by `om-ext-memory`.
pub const MEMORY_INTERFACE_CONTRACT: &str = "memory@1.1";

/// Capability name for deep ACL-scoped hybrid recall (`memory__recall`).
pub const TOOL_RECALL: &str = "recall";
/// Capability name for lossless tape drill-down via kernel `event.list` (`memory__drill_down`).
pub const TOOL_DRILL_DOWN: &str = "drill_down";
/// Capability name for explicit structured memory writes (`memory__remember`).
pub const TOOL_REMEMBER: &str = "remember";
/// Capability name for Foreground-only bi-temporal soft-invalidation (`memory__forget`).
pub const TOOL_FORGET: &str = "forget";

/// Named `BeforeInfer` hook recalling from `self/*` banks.
pub const HOOK_RECALL_SELF: &str = "recall_self";
/// Named `BeforeInfer` hook recalling from shared non-`self/*`, non-`bot/*` ACL-granted banks.
pub const HOOK_RECALL_SHARED: &str = "recall_shared";
/// Named `BeforeInfer` hook recalling from a specialist Bot's own `bot/<self>` bank.
pub const HOOK_RECALL_BOT: &str = "recall_bot";

/// Control Plane action returning live storage, cache, provider, and config diagnostics.
pub const CONTROL_STATUS: &str = "status";
/// Control Plane action backing `ext.config.test` (`memory.test_config`).
pub const CONTROL_TEST_CONFIG: &str = "test_config";
/// Control Plane action executing hybrid recall (with optional `explain` breakdown).
pub const CONTROL_SEARCH: &str = "search";
/// Control Plane action listing memories with bank/kind/tag filters and pagination.
pub const CONTROL_LIST: &str = "list";
/// Control Plane action inspecting one memory with linked entities, edges, and evidence.
pub const CONTROL_INSPECT: &str = "inspect";
/// Control Plane action writing an explicit operator memory.
pub const CONTROL_REMEMBER: &str = "remember";
/// Control Plane action soft-invalidating a memory.
pub const CONTROL_FORGET: &str = "forget";
/// Control Plane action reading explicit & effective bank ACLs for a Bot.
pub const CONTROL_ACL_GET: &str = "acl.get";
/// Control Plane action atomically updating bank ACL rules for a Bot.
pub const CONTROL_ACL_SET: &str = "acl.set";
/// Control Plane action enumerating distinct memory banks and counts.
pub const CONTROL_BANK_LIST: &str = "bank.list";
/// Control Plane action triggering immediate Cold Path sleep-time consolidation (`memory.dream`).
pub const CONTROL_DREAM: &str = "dream";
/// Control Plane action listing standing compiled mental models (`memory.models`).
pub const CONTROL_MODELS: &str = "models";
/// Control Plane action creating or updating a standing mental model (`memory.model.set`).
pub const CONTROL_MODEL_SET: &str = "model.set";
/// Control Plane action deleting a standing mental model and its `StaticSlot` (`memory.model.delete`).
pub const CONTROL_MODEL_DELETE: &str = "model.delete";
/// Control Plane action exporting memories and mental models to Markdown (`memory.export`).
pub const CONTROL_EXPORT: &str = "export";
/// Control Plane action returning an associative memory graph snapshot (`memory.graph`).
pub const CONTROL_GRAPH: &str = "graph";
/// Control Plane action listing canonical entities with aliases (`memory.entity.list`).
pub const CONTROL_ENTITY_LIST: &str = "entity.list";
/// Control Plane action listing tape-anchored L2 episodes (`memory.episode.list`).
pub const CONTROL_EPISODE_LIST: &str = "episode.list";

/// Custom signal emitted when background Warm Path extraction ingests a tape chunk.
pub const SIGNAL_INGESTED: &str = "memory.ingested";
/// Custom signal emitted when an explicit memory is written or reinforced.
pub const SIGNAL_UPDATED: &str = "memory.updated";
/// Custom signal emitted when a memory is soft-invalidated via `forget`.
pub const SIGNAL_FORGOTTEN: &str = "memory.forgotten";
/// Custom signal emitted when Cold Path `Dreamer` finishes a consolidation cycle.
pub const SIGNAL_DREAM_COMPLETED: &str = "memory.dream.completed";

/// Relative `StaticSlot` slug for private personal mental model (`ext:memory:self_private`, Foreground).
pub const SLOT_SELF_PRIVATE: &str = "self_private";
/// Relative `StaticSlot` slug for shared preference mental model (`ext:memory:self_prefs`, Both).
pub const SLOT_SELF_PREFS: &str = "self_prefs";
/// Relative `StaticSlot` slug for key-people mental model (`ext:memory:peer_profiles`, Foreground).
pub const SLOT_PEER_PROFILES: &str = "peer_profiles";
/// Minimum per-model UTF-8 byte ceiling (`256 B`).
pub const MIN_MENTAL_MODEL_SLOT_BYTES: usize = 256;
/// Default per-model UTF-8 byte ceiling for custom standing mental models (`2 KiB`).
pub const DEFAULT_MENTAL_MODEL_SLOT_BYTES: usize = 2_048;
/// Default UTF-8 byte ceiling for `ext:memory:self_private` (`6 KiB`).
pub const MAX_SELF_PRIVATE_SLOT_BYTES: usize = 6_144;
/// Default UTF-8 byte ceiling for `ext:memory:peer_profiles` (`6 KiB`).
pub const MAX_PEER_PROFILES_SLOT_BYTES: usize = 6_144;
/// Default UTF-8 byte ceiling for `ext:memory:self_prefs` (`2 KiB`).
pub const MAX_SELF_PREFS_SLOT_BYTES: usize = 2_048;
/// Maximum UTF-8 byte length of a mental model `slug` (`64` bytes).
pub const MAX_MENTAL_MODEL_SLUG_LEN: usize = 64;
/// Maximum UTF-8 byte length of a mental model `query_prompt` (`2 KiB`).
pub const MAX_MENTAL_MODEL_PROMPT_BYTES: usize = 2_048;

/// Declarative config field key for ingestion mode.
pub const CONFIG_KEY_MODE: &str = "mode";
/// Declarative config field key for logical kernel model slot (`utility|default|bot|arbiter|custom`).
pub const CONFIG_KEY_MODEL_SLOT: &str = "model_slot";
/// Declarative config field key for explicit Oracle model override when `model_slot = "custom"`.
pub const CONFIG_KEY_MODEL: &str = "model";
/// Declarative config field key for optional reasoning effort when `model_slot = "custom"`.
pub const CONFIG_KEY_REASONING_EFFORT: &str = "reasoning_effort";
/// Declarative config field key for embedding provider selection.
pub const CONFIG_KEY_EMBEDDER: &str = "embedder";
/// Declarative config field key for cross-encoder reranker selection.
pub const CONFIG_KEY_RERANKER: &str = "reranker";
/// Declarative config field key for Hugging Face mirror endpoint override.
pub const CONFIG_KEY_HF_ENDPOINT: &str = "hf_endpoint";
/// Declarative config field key for maximum `Zone 3A` UTF-8 injection bytes.
pub const CONFIG_KEY_MAX_INJECT_BYTES: &str = "max_inject_bytes";
/// Declarative config field key for gentle recency tie-break weight.
pub const CONFIG_KEY_RECENCY_ALPHA: &str = "recency_alpha";
/// Declarative config field key for Warm Observer debounce window in seconds.
pub const CONFIG_KEY_WARM_DEBOUNCE_SECS: &str = "warm_debounce_secs";
/// Declarative config field key for Dreamer idle threshold in minutes.
pub const CONFIG_KEY_DREAM_IDLE_MINS: &str = "dream_idle_mins";
/// Declarative config field key for observation clustering minimum item count.
pub const CONFIG_KEY_CLUSTER_MIN_ITEMS: &str = "cluster_min_items";

/// Default private personal bank (Foreground only unless explicitly granted).
pub const BANK_SELF_PRIVATE: &str = "self/private";
/// Default shared personal preferences bank (readable by Foreground and internal Bots).
pub const BANK_SELF_PREFS: &str = "self/prefs";
/// Namespace prefix for personal banks (`self/*`).
pub(crate) const BANK_SELF_PREFIX: &str = "self/";
/// Namespace prefix for project/domain work banks (`work/*`).
pub const BANK_WORK_PREFIX: &str = "work/";
/// Namespace prefix for per-Bot private banks (`bot/*`).
pub const BANK_BOT_PREFIX: &str = "bot/";

/// Maximum UTF-8 byte length of a hierarchical bank path (`128` bytes).
pub const MAX_BANK_PATH_LEN: usize = 128;
/// Maximum UTF-8 byte length of a single memory content payload (`16 KiB`).
pub const MAX_MEMORY_CONTENT_BYTES: usize = 16 * 1024;

/// Typed errors produced by `om-ext-memory`.
#[derive(Debug, Error)]
pub enum MemoryError {
    /// Invalid caller argument, bank path, pattern, or configuration value.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Requested memory, episode, or Bot was not found.
    #[error("not found: {0}")]
    NotFound(String),
    /// Caller lacks required `Actor` identity or `bot_bank_acl` permission.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// SQLite persistence or migration failure.
    #[error("storage error: {0}")]
    Storage(String),
    /// Local embedding or reranker runtime failure.
    #[error("embedder error: {0}")]
    Embedder(String),
    /// Network, SDK, or Control Plane transport failure.
    #[error("transport error: {0}")]
    Transport(String),
    /// Local filesystem I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Operation was cooperatively cancelled.
    #[error("cancelled")]
    Cancelled,
}

impl MemoryError {
    /// Stable `snake_case` machine-readable error code for wire responses.
    #[inline]
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::Unauthorized(_) => "unauthorized",
            Self::Storage(_) => "storage_failed",
            Self::Embedder(_) => "embedder_failed",
            Self::Transport(_) => "transport_failed",
            Self::Io(_) => "io_failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[cfg(feature = "host")]
impl From<MemoryError> for ExtensionHandlerError {
    fn from(err: MemoryError) -> Self {
        Self::new(err.code(), err.to_string())
    }
}

/// Convenience result alias for `om-ext-memory`.
pub type Result<T> = std::result::Result<T, MemoryError>;

/// Epistemic tier of a stored memory item, aligned strictly with Vectorize Hindsight.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    /// Objective facts about people, projects, environment, preferences, and external state.
    #[default]
    World,
    /// First-person episodic experiences, tool outcomes, resolved bugs, and decisions.
    Experience,
    /// Consolidated higher-order synthesis derived from multiple supporting memories.
    Observation,
}

impl MemoryKind {
    /// Canonical lowercase label matching SQLite storage and JSON wire format.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::World => "world",
            Self::Experience => "experience",
            Self::Observation => "observation",
        }
    }

    /// Parses a stored or CLI string into [`MemoryKind`].
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "world" => Ok(Self::World),
            "experience" => Ok(Self::Experience),
            "observation" => Ok(Self::Observation),
            other => Err(MemoryError::InvalidArgument(format!(
                "invalid memory kind '{other}' (expected world, experience, or observation)"
            ))),
        }
    }
}

impl fmt::Display for MemoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Truthful provenance recording whether a memory was explicitly written or background-extracted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOrigin {
    /// Directly recorded by `memory__remember` or `memory.remember` (`om memory add`).
    #[default]
    Explicit,
    /// Automatically extracted by the Warm Path Observer or Cold Path Dreamer.
    Extracted,
}

impl MemoryOrigin {
    /// Canonical lowercase label matching SQLite storage and JSON wire format.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Extracted => "extracted",
        }
    }

    /// Parses a stored string into [`MemoryOrigin`].
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "explicit" => Ok(Self::Explicit),
            "extracted" => Ok(Self::Extracted),
            other => Err(MemoryError::InvalidArgument(format!(
                "invalid memory origin '{other}' (expected explicit or extracted)"
            ))),
        }
    }
}

impl fmt::Display for MemoryOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Directed edge families linking memory nodes in the associative graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// Co-occurrence via a shared canonical entity.
    Entity,
    /// Intra-stream temporal proximity between adjacent memories.
    Temporal,
    /// Same-bank high-cosine semantic bridge.
    Semantic,
    /// Causal or explanatory link (`because` / `caused` / `resolved`).
    Causal,
    /// Provenance edge linking a synthesized `Observation` to its supporting source memories.
    Derived,
    /// Bi-temporal invalidation link from newer memory to superseded memory.
    Supersedes,
}

impl EdgeKind {
    /// Canonical lowercase label matching SQLite storage and JSON wire format.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entity => "entity",
            Self::Temporal => "temporal",
            Self::Semantic => "semantic",
            Self::Causal => "causal",
            Self::Derived => "derived",
            Self::Supersedes => "supersedes",
        }
    }

    /// Parses a stored string into [`EdgeKind`].
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "entity" => Ok(Self::Entity),
            "temporal" => Ok(Self::Temporal),
            "semantic" => Ok(Self::Semantic),
            "causal" => Ok(Self::Causal),
            "derived" => Ok(Self::Derived),
            "supersedes" => Ok(Self::Supersedes),
            other => Err(MemoryError::InvalidArgument(format!(
                "invalid edge kind '{other}'"
            ))),
        }
    }
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Per-pattern read/write permission granted to a specialist Bot in `bot_bank_acl`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BankPermission {
    /// Read-only access (`BeforeInfer` recall, `memory__recall`, `memory__drill_down`).
    #[default]
    Read,
    /// Write-only access (`memory__remember`, Warm Observer extraction).
    Write,
    /// Combined read and write access.
    ReadWrite,
}

impl BankPermission {
    /// Canonical lowercase label matching SQLite storage and JSON wire format.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::ReadWrite => "read_write",
        }
    }

    /// Returns `true` when this grant permits reading memories matching the pattern.
    #[inline]
    #[must_use]
    pub const fn allows_read(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }

    /// Returns `true` when this grant permits writing memories matching the pattern.
    #[inline]
    #[must_use]
    pub const fn allows_write(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }

    /// Parses a stored or CLI string into [`BankPermission`].
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read" | "r" => Ok(Self::Read),
            "write" | "w" => Ok(Self::Write),
            "read_write" | "rw" => Ok(Self::ReadWrite),
            other => Err(MemoryError::InvalidArgument(format!(
                "invalid bank permission '{other}' (expected read, write, or read_write)"
            ))),
        }
    }
}

impl fmt::Display for BankPermission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Background memory ingestion cadence controlled via declarative `[config]`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryMode {
    /// Warm Observer debounced extraction + Cold Path sleep-time consolidation.
    #[default]
    Auto,
    /// Defer extraction to Cold Path sleep-time consolidation only.
    SleepOnly,
    /// Disable automatic LLM extraction; only explicit `remember`/`add` writes occur.
    ExplicitOnly,
}

impl MemoryMode {
    /// Canonical lowercase label matching `extension.toml` and JSON wire format.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::SleepOnly => "sleep_only",
            Self::ExplicitOnly => "explicit_only",
        }
    }

    /// Parses a config or env string into [`MemoryMode`].
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "sleep_only" => Ok(Self::SleepOnly),
            "explicit_only" => Ok(Self::ExplicitOnly),
            other => Err(MemoryError::InvalidArgument(format!(
                "invalid memory mode '{other}' (expected auto, sleep_only, or explicit_only)"
            ))),
        }
    }
}

impl fmt::Display for MemoryMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Embedding provider configuration mode.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbedderMode {
    /// Out-of-the-box local CPU INT8 ONNX runtime (`intfloat/multilingual-e5-small`).
    #[default]
    LocalOnnx,
    /// Disable dense embeddings and serve pure lexical + graph + temporal recall.
    Disabled,
}

impl EmbedderMode {
    /// Canonical lowercase label matching `extension.toml`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalOnnx => "local_onnx",
            Self::Disabled => "disabled",
        }
    }

    /// Parses a config or env string into [`EmbedderMode`].
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local_onnx" => Ok(Self::LocalOnnx),
            "disabled" => Ok(Self::Disabled),
            other => Err(MemoryError::InvalidArgument(format!(
                "invalid embedder mode '{other}' (expected local_onnx or disabled)"
            ))),
        }
    }
}

impl fmt::Display for EmbedderMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cross-encoder reranker configuration mode.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RerankerMode {
    /// Local CPU INT8 multilingual cross-encoder (`mmarco-mMiniLMv2-L12-H384-v1`).
    LocalOnnx,
    /// Disable cross-encoder reranking and rely on calibrated multi-signal abstention.
    #[default]
    Disabled,
}

impl RerankerMode {
    /// Canonical lowercase label matching `extension.toml`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalOnnx => "local_onnx",
            Self::Disabled => "disabled",
        }
    }

    /// Parses a config or env string into [`RerankerMode`].
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local_onnx" => Ok(Self::LocalOnnx),
            "disabled" => Ok(Self::Disabled),
            other => Err(MemoryError::InvalidArgument(format!(
                "invalid reranker mode '{other}' (expected local_onnx or disabled)"
            ))),
        }
    }
}

impl fmt::Display for RerankerMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Live readiness state of an embedding or reranking provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderStatus {
    /// Explicitly disabled by configuration.
    Disabled,
    /// Weights are downloading in the background while fallback recall serves live traffic.
    PendingDownload,
    /// Weights are cached locally and initializing ONNX sessions.
    Loading,
    /// Active and serving live inference.
    Ready,
    /// Not currently active; fallback lexical/graph/temporal recall continues serving.
    Unavailable {
        /// Concise diagnostic explanation.
        reason: String,
    },
}

impl ProviderStatus {
    /// Short label suitable for CLI status summaries.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::PendingDownload => "pending_download",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Unavailable { .. } => "unavailable",
        }
    }
}

/// Durable L1 memory record returned across storage, capabilities, Control RPCs, and CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecord {
    /// Stable unique identifier (e.g. `"mem_<hex>"`).
    pub id: String,
    /// Semantic-free hierarchical bank path (e.g. `"self/private"`, `"work/o-machine"`).
    pub bank: String,
    /// Epistemic tier (`world`, `experience`, `observation`).
    pub kind: MemoryKind,
    /// Self-contained narrative memory statement.
    pub content: String,
    /// Free-form classification tags (e.g. `["preference"]`, `["decision"]`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Truthful provenance (`explicit` or `extracted`).
    pub origin: MemoryOrigin,
    /// Originating actor tag (`"foreground"`, `"bot:<id>"`, `"control:<id>"`).
    pub source_actor: String,
    /// Extraction or assertion confidence in `(0.0, 1.0]`.
    pub confidence: f32,
    /// Number of times this memory has been reinforced or explicitly recalled.
    pub access_count: u64,
    /// Unix epoch ms when this memory was last accessed or reinforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_accessed_ms: Option<i64>,
    /// Start of bi-temporal validity interval in Unix epoch ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from_ms: Option<i64>,
    /// End of bi-temporal validity interval (`None` = currently active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_to_ms: Option<i64>,
    /// ID of the newer memory that superseded this record, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Unix epoch ms when this record was first ingested.
    pub ingested_at_ms: i64,
    /// Optional L2 episode identifier linking back to the kernel tape span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_id: Option<String>,
    /// Authoritative kernel `EventStore` stream key (`"foreground"` or `"bot:<id>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_key: Option<String>,
    /// Inclusive starting `Event::id` on `stream_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_event_id: Option<u64>,
    /// Inclusive ending `Event::id` on `stream_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_event_id: Option<u64>,
    /// Whether this record currently carries a dense embedding vector.
    #[serde(default)]
    pub has_embedding: bool,
}

impl MemoryRecord {
    /// Returns `true` when this memory is currently valid (`valid_to_ms.is_none()`).
    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.valid_to_ms.is_none()
    }

    /// Formats the optional lossless tape reference (`"<stream>:<start>-<end>"`).
    #[must_use]
    pub fn tape_ref(&self) -> Option<String> {
        let stream = self.stream_key.as_deref()?;
        let start = self.start_event_id?;
        let end = self.end_event_id.unwrap_or(start);
        Some(format!("{stream}:{start}-{end}"))
    }
}

/// L2 tape-anchored episode metadata pointing losslessly to kernel `EventStore` spans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeRecord {
    /// Stable episode identifier (`"ep_<hex>"`).
    pub id: String,
    /// Kernel stream key (`"foreground"` or `"bot:<id>"`).
    pub stream_key: String,
    /// Optional specialist Bot ID when `stream_key` is a Bot timeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Optional originating channel source ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<SourceId>,
    /// Inclusive start `Event::id`.
    pub start_event_id: u64,
    /// Inclusive end `Event::id`.
    pub end_event_id: u64,
    /// Earliest event timestamp in Unix epoch ms.
    pub started_at_ms: i64,
    /// Latest event timestamp in Unix epoch ms.
    pub ended_at_ms: i64,
    /// Concise episode summary.
    pub summary: String,
    /// Free-form tags associated with this episode.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Episode lifecycle status (`"active"` or `"archived"`).
    pub status: String,
}

/// Canonical entity summary linked to memories via `entity_aliases` and graph edges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitySummary {
    /// Stable entity identifier (`"ent_<hex>"`).
    pub id: String,
    /// Canonical display name.
    pub canonical_name: String,
    /// Entity category (e.g. `"person"`, `"project"`, `"tool"`, `"concept"`).
    pub kind: String,
    /// Known aliases pointing to this canonical entity.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Cumulative mention count.
    pub mention_count: u64,
}

/// Directed graph edge connecting two memory nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryEdgeRecord {
    /// Source memory ID.
    pub src_id: String,
    /// Destination memory ID.
    pub dst_id: String,
    /// Edge family (`entity`, `temporal`, `semantic`, `causal`, `supersedes`).
    pub edge_kind: EdgeKind,
    /// Edge strength in `(0.0, 1.0]`.
    pub weight: f32,
    /// Creation timestamp in Unix epoch ms.
    pub created_at_ms: i64,
}

/// Full detailed view of one memory record including graph links and tape evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryDetail {
    /// Primary memory record.
    pub memory: MemoryRecord,
    /// Entities linked to this memory.
    #[serde(default)]
    pub entities: Vec<EntitySummary>,
    /// Outgoing and incoming edges attached to this memory.
    #[serde(default)]
    pub edges: Vec<MemoryEdgeRecord>,
    /// Supporting L2 episode records linked via `memory_evidence`.
    #[serde(default)]
    pub evidence: Vec<EpisodeRecord>,
}

/// Per-channel score diagnostics populated when `explain == true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecallExplain {
    /// Dense cosine similarity if the vector arm admitted this candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_sim: Option<f32>,
    /// Positive normalized BM25 score if the lexical arm matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bm25_score: Option<f32>,
    /// Lexical query term coverage ratio in `[0.0, 1.0]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lexical_coverage: Option<f32>,
    /// Spreading activation score if the associative graph arm reached this memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_activation: Option<f32>,
    /// Reciprocal Rank Fusion score (`k = 60`).
    pub rrf_score: f32,
    /// Cross-encoder calibrated relevance probability in `[0.0, 1.0]`, if active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerank_score: Option<f32>,
    /// Multiplicative recency modifier (`1.0 + recency_alpha * exp(-age_days / 30)`).
    pub recency_modifier: f32,
    /// Final ranking score after fusion, reranking, and recency tie-breaking.
    pub final_score: f32,
    /// Whether this candidate passed the calibrated precision/abstention gate.
    pub admitted: bool,
}

/// Ranked memory hit returned by `RecallEngine`, `memory__recall`, and `memory.search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryHit {
    /// Matched memory record.
    pub memory: MemoryRecord,
    /// Final ranking score.
    pub score: f32,
    /// Optional per-channel breakdown when `explain == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explain: Option<RecallExplain>,
}

/// One explicit `bot_bank_acl` grant row for a specialist Bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankAclRule {
    /// Target specialist Bot ID.
    pub bot_id: BotId,
    /// Bank glob pattern (`"*"`, exact path, or `"<prefix>/*"`).
    pub bank_pattern: String,
    /// Granted access mode (`read`, `write`, `read_write`).
    pub permission: BankPermission,
    /// Attribution of who created this rule (e.g. `"operator"`, `"ext:social"`).
    pub source: String,
    /// Last update timestamp in Unix epoch ms.
    pub updated_at_ms: i64,
}

/// Summary row for one active bank returned by `memory.bank.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankSummary {
    /// Hierarchical bank path.
    pub bank: String,
    /// Number of currently active (`valid_to_ms IS NULL`) memories.
    pub active_count: u64,
    /// Number of historically superseded or forgotten memories.
    pub historical_count: u64,
    /// Most recent ingestion timestamp in Unix epoch ms, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_ingested_ms: Option<i64>,
}

/// Live operational telemetry returned by Control Plane `"memory.status"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryStatusReport {
    /// Storage backend kind (`"sqlite"`).
    pub backend: String,
    /// Path to the active SQLite database file.
    pub db_path: String,
    /// Approximate on-disk database byte size.
    pub db_bytes: u64,
    /// Applied SQLite schema `PRAGMA user_version`.
    pub schema_version: u32,
    /// Count of currently active (`valid_to_ms IS NULL`) memories.
    pub active_memories: u64,
    /// Count of historical (`valid_to_ms IS NOT NULL`) memories.
    pub historical_memories: u64,
    /// Count of canonical entities.
    pub entities: u64,
    /// Count of graph edges.
    pub edges: u64,
    /// Count of distinct banks.
    pub banks: u64,
    /// Count of tape-anchored L2 episodes stored in `episodes`.
    #[serde(default)]
    pub episodes: u64,
    /// Count of tracked per-stream watermarks stored in `stream_cursors`.
    #[serde(default)]
    pub cursors_tracked: u64,
    /// Count of standing compiled mental models stored in `mental_models`.
    #[serde(default)]
    pub mental_models: u64,
    /// Count of mental models currently marked `dirty` awaiting recompilation.
    #[serde(default)]
    pub mental_models_dirty: u64,
    /// Timestamp of the last completed Cold Path `Dreamer` cycle in Unix epoch ms, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dream_ms: Option<i64>,
    /// Active memories with dense vectors loaded in `VectorCache`.
    pub embeddings_ready: u64,
    /// Active memories still missing dense vectors (pending backfill).
    pub embeddings_pending: u64,
    /// Active embedding model identifier (e.g. `"intfloat/multilingual-e5-small:int8"` or `"none"`).
    pub embedder_model: String,
    /// Live status of the embedding provider.
    pub embedder_status: ProviderStatus,
    /// Active cross-encoder reranker identifier (e.g. `"cross-encoder/mmarco-mMiniLMv2-L12-H384-v1:int8"` or `"none"`).
    pub reranker_model: String,
    /// Live status of the cross-encoder reranker provider.
    pub reranker_status: ProviderStatus,
    /// Resolved Hugging Face base URL used for local ONNX downloads, if probed or configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hf_endpoint_resolved: Option<String>,
    /// Latest applied host declarative configuration revision (`0` when unmanaged).
    pub config_revision: u64,
    /// Effective active runtime configuration snapshot.
    pub config: crate::config::MemoryRuntimeConfig,
}

/// Health and configuration probe report returned by `"memory.test_config"` (`ext.config.test`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryConfigTestReport {
    /// `true` when SQLite storage, configuration, and enabled providers passed health checks.
    pub ok: bool,
    /// Concise human-readable probe summary consumed by `ext.config.test`.
    pub message: String,
    /// Active configuration revision observed during the probe.
    pub config_revision: u64,
    /// Storage backend name (`"sqlite"`).
    pub backend: String,
    /// Applied schema version.
    pub schema_version: u32,
    /// Active memory row count.
    pub active_memories: u64,
    /// Active embedding model identifier.
    pub embedder_model: String,
    /// Live embedding provider status.
    pub embedder_status: ProviderStatus,
    /// Active reranker model identifier.
    pub reranker_model: String,
    /// Live reranker provider status.
    pub reranker_status: ProviderStatus,
}

/// Request payload for Control Plane `"memory.search"` and `om memory search` / `explain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySearchRequest {
    /// Natural-language search query.
    pub query: String,
    /// Optional bank path or `<prefix>/*` pattern restricting search scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
    /// Optional epistemic kind filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MemoryKind>,
    /// Optional tag filters (matches memories containing any listed tag).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional inclusive lower temporal bound in Unix epoch ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// Optional inclusive upper temporal bound in Unix epoch ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// When `true`, includes superseded/forgotten historical memories.
    #[serde(default)]
    pub include_historical: bool,
    /// Maximum hits to return (default `8`, clamped to `1..=50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// When `true`, attaches per-channel [`RecallExplain`] diagnostics to every hit.
    #[serde(default)]
    pub explain: bool,
    /// Optional specialist Bot perspective for operator ACL debugging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_bot: Option<BotId>,
}

/// Response payload for `"memory.search"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySearchResponse {
    /// Admitted ranked memory hits (empty when abstained).
    pub hits: Vec<MemoryHit>,
    /// `true` when the recall engine intentionally abstained to avoid irrelevant injection.
    pub abstained: bool,
    /// Concise diagnostic note when abstained or fast-skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abstain_reason: Option<String>,
    /// Number of raw candidates considered prior to calibrated gating.
    pub candidates_evaluated: usize,
    /// End-to-end search latency in milliseconds.
    pub elapsed_ms: u64,
}

/// Request payload for Control Plane `"memory.list"`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryListRequest {
    /// Optional exact bank path or `<prefix>/*` pattern filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
    /// Optional epistemic kind filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MemoryKind>,
    /// Optional single tag filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Include superseded/forgotten records when `true`.
    #[serde(default)]
    pub include_historical: bool,
    /// Page size (`1..=200`, default `50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Pagination offset (`0` default).
    #[serde(default)]
    pub offset: usize,
}

/// Response payload for `"memory.list"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryListResponse {
    /// Matching memory records ordered newest-first.
    pub memories: Vec<MemoryRecord>,
    /// `true` when additional records exist past `offset + memories.len()`.
    pub has_more: bool,
    /// Total matching rows across all pages.
    pub total: u64,
}

/// Request payload for Control Plane `"memory.inspect"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryInspectRequest {
    /// Target memory ID.
    pub memory_id: String,
}

/// Response payload for `"memory.inspect"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryInspectResponse {
    /// Detailed record, linked entities, graph edges, and evidence episodes.
    pub detail: MemoryDetail,
    /// Short active same-bank descriptions keyed by linked memory ID, for operators only.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub peer_previews: std::collections::BTreeMap<String, String>,
}

/// Request payload for Control Plane `"memory.remember"` and `om memory add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryRememberRequest {
    /// Narrative memory statement (`1..=16_384` UTF-8 bytes).
    pub content: String,
    /// Target hierarchical bank (defaults to `"self/private"` for Foreground/operator, `"bot/<self>"` for Bot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
    /// Epistemic kind (defaults to `MemoryKind::World`).
    #[serde(default)]
    pub kind: MemoryKind,
    /// Optional free-form tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional explicit entity names to link in the associative graph.
    #[serde(default)]
    pub entities: Vec<String>,
    /// Optional validity start timestamp in Unix epoch ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from_ms: Option<i64>,
    /// Optional lossless tape stream pointer (`"foreground"` or `"bot:<id>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_key: Option<String>,
    /// Optional inclusive starting `Event::id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_event_id: Option<u64>,
    /// Optional inclusive ending `Event::id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_event_id: Option<u64>,
}

/// Response payload for `"memory.remember"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRememberResponse {
    /// Created or reinforced memory record.
    pub memory: MemoryRecord,
    /// `true` when newly inserted, `false` when write-time dedup reinforced an existing memory.
    pub created: bool,
    /// Number of graph edges woven during this write.
    pub edges_created: usize,
}

/// Request payload for Control Plane `"memory.forget"` and `om memory forget`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryForgetRequest {
    /// Exact memory ID to invalidate (mutually optional with `query`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<String>,
    /// Optional search query locating the best active memory to invalidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Optional bank scope restricting query-based lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
    /// Optional operator or user reason logged alongside invalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response payload for `"memory.forget"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryForgetResponse {
    /// Invalidated memory ID.
    pub memory_id: String,
    /// Bank owning the invalidated memory.
    pub bank: String,
    /// Bi-temporal invalidation timestamp (`valid_to_ms`).
    pub valid_to_ms: i64,
    /// `true` if newly invalidated, `false` if already historical.
    pub invalidated: bool,
}

/// Request payload for Control Plane `"memory.acl.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryAclGetRequest {
    /// Target specialist Bot ID.
    pub bot_id: BotId,
}

/// Response payload for `"memory.acl.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAclGetResponse {
    /// Target specialist Bot ID.
    pub bot_id: BotId,
    /// Originating extension owner (`None` for Foreground/operator internal Bots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_owner: Option<SourceId>,
    /// `true` when strict Default-Deny applies (`bot_owner.is_some()`).
    pub default_deny: bool,
    /// Explicit rules persisted in `bot_bank_acl`.
    pub explicit_rules: Vec<BankAclRule>,
    /// Resolved effective read patterns (defaults unioned with explicit grants).
    pub effective_read_patterns: Vec<String>,
    /// Resolved effective write patterns (defaults unioned with explicit grants).
    pub effective_write_patterns: Vec<String>,
}

/// Single grant entry inside [`MemoryAclSetRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BankAclGrantInput {
    /// Bank glob pattern (`"*"`, exact path, or `"<prefix>/*"`).
    pub bank_pattern: String,
    /// Permission granted for matching banks.
    pub permission: BankPermission,
}

/// Atomic update request payload for Control Plane `"memory.acl.set"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryAclSetRequest {
    /// Target specialist Bot ID.
    pub bot_id: BotId,
    /// Rules to upsert (insert or replace permission per `bank_pattern`).
    #[serde(default)]
    pub grant: Vec<BankAclGrantInput>,
    /// Explicit `bank_pattern` entries to remove.
    #[serde(default)]
    pub revoke: Vec<String>,
    /// When `true`, clears all existing explicit rules for `bot_id` before applying `grant`.
    #[serde(default)]
    pub replace_all: bool,
    /// Optional attribution tag recorded on upserted rows (defaults to caller identity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Response payload for `"memory.acl.set"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAclSetResponse {
    /// Target specialist Bot ID.
    pub bot_id: BotId,
    /// Resulting explicit rules persisted in `bot_bank_acl`.
    pub explicit_rules: Vec<BankAclRule>,
}

/// Response payload for `"memory.bank.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryBankListResponse {
    /// Distinct banks ordered lexicographically.
    pub banks: Vec<BankSummary>,
}

const fn default_mental_model_slot_bytes() -> usize {
    DEFAULT_MENTAL_MODEL_SLOT_BYTES
}

/// Validates a standing mental model relative `StaticSlot` slug (`1..=64` lowercase ASCII
/// `[a-z0-9_-]`, starting with `[a-z0-9]`).
pub fn validate_mental_model_slug(slug: &str) -> Result<()> {
    if slug.is_empty() || slug.len() > MAX_MENTAL_MODEL_SLUG_LEN {
        return Err(MemoryError::InvalidArgument(format!(
            "mental model slug '{slug}' must be 1..={MAX_MENTAL_MODEL_SLUG_LEN} ASCII bytes"
        )));
    }
    let bytes = slug.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(MemoryError::InvalidArgument(format!(
            "mental model slug '{slug}' must start with lowercase ASCII [a-z0-9]"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(MemoryError::InvalidArgument(format!(
            "mental model slug '{slug}' may only contain lowercase ASCII [a-z0-9_-]"
        )));
    }
    Ok(())
}

/// Persistent L0 standing mental model compiled by `Dreamer` and projected into a `StaticSlot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentalModelRecord {
    /// Relative `StaticSlot` slug (`"self_private"`, `"peer_profiles"`, `"self_prefs"`, mapped by kernel to `"ext:memory:<slug>"`).
    pub slug: String,
    /// Bank path or `<prefix>/*` pattern feeding this mental model.
    pub bank_pattern: String,
    /// Stage-1 `StaticSlot` exposure (`Foreground`, `Bot`, or `Both`).
    pub exposure: AgentExposure,
    /// Standing compilation instructions guiding the model summary.
    pub query_prompt: String,
    /// Persisted per-model UTF-8 byte ceiling (`256..=16_384`).
    #[serde(default = "default_mental_model_slot_bytes")]
    pub max_bytes: usize,
    /// Latest compiled Markdown body (`""` when no active memories match).
    #[serde(default)]
    pub compiled_md: String,
    /// Canonical lowercase hex SHA-256 of `compiled_md` used for KV-cache diff gating.
    #[serde(default)]
    pub content_sha256: String,
    /// Ordered IDs of active memories incorporated into `compiled_md`.
    #[serde(default)]
    pub source_ids: Vec<String>,
    /// `true` when underlying bank memories changed since last compilation.
    pub dirty: bool,
    /// Last compilation or update timestamp in Unix epoch ms (`0` when never compiled).
    pub updated_at_ms: i64,
}

/// Request payload for Control Plane `"memory.dream"` and `om memory dream`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryDreamRequest {
    /// When `true`, forces Warm Path tape ingestion before consolidation even under `explicit_only`.
    #[serde(default)]
    pub ingest: bool,
    /// When `true`, recompiles all standing mental models regardless of their `dirty` flag.
    #[serde(default)]
    pub force_compile: bool,
}

/// Summary report returned by `"memory.dream"` and broadcast via `memory.dream.completed`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDreamReport {
    /// `true` when Warm Path tape backlog flush executed before consolidation.
    pub ingested_warm: bool,
    /// Number of candidate conflict pairs evaluated by reasoning-first resolution.
    pub conflicts_evaluated: u64,
    /// Number of older active memories bi-temporally superseded (`valid_to_ms` set).
    pub memories_superseded: u64,
    /// Number of duplicate same-kind entities reversibly consolidated into `entity_aliases`.
    pub entities_consolidated: u64,
    /// Number of higher-order `kind = observation` syntheses created from fragmented clusters.
    pub observations_created: u64,
    /// Number of mental models evaluated/recompiled during this cycle.
    pub models_recompiled: u64,
    /// Number of `StaticSlot` updates pushed via `slot.put` (strictly diff-gated by SHA-256).
    pub slots_updated: u64,
    /// Number of empty `StaticSlot`s removed via `slot.delete`.
    pub slots_deleted: u64,
    /// Total Cold Path run latency in milliseconds.
    pub elapsed_ms: u64,
}

/// Response payload for Control Plane `"memory.models"` and `om memory models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryModelsResponse {
    /// Standing compiled mental models ordered lexicographically by `slug`.
    pub models: Vec<MentalModelRecord>,
    /// Aggregate UTF-8 bytes currently occupied across all non-empty compiled models.
    pub total_slot_bytes: usize,
    /// Aggregate reserved `max_bytes` across all configured standing mental models.
    #[serde(default)]
    pub reserved_slot_bytes: usize,
    /// Kernel-enforced aggregate per-extension `StaticSlot` byte quota (`16_384`).
    pub max_slot_bytes: usize,
}

/// Request payload for Control Plane `"memory.model.set"` and `om memory models set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryModelSetRequest {
    /// Relative `StaticSlot` slug (`1..=64` lowercase ASCII `[a-z0-9_-]`, starting with `[a-z0-9]`).
    pub slug: String,
    /// Bank path or `<prefix>/*` pattern feeding this model (required on create; preserved when omitted on update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank_pattern: Option<String>,
    /// Stage-1 `StaticSlot` exposure (`Foreground`, `Bot`, or `Both`; defaults to `Foreground` on create, preserved on update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<AgentExposure>,
    /// Standing compilation instructions guiding the model summary (required on create; preserved when omitted on update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_prompt: Option<String>,
    /// Per-model UTF-8 byte ceiling (`256..=16_384`; defaults to `2_048` on create, preserved on update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

/// Response payload for Control Plane `"memory.model.set"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryModelSetResponse {
    /// Resulting persisted standing mental model record.
    pub model: MentalModelRecord,
    /// `true` when newly created, `false` when an existing slug was updated.
    pub created: bool,
    /// Aggregate reserved `max_bytes` across all configured standing mental models.
    pub reserved_slot_bytes: usize,
    /// Kernel-enforced aggregate per-extension `StaticSlot` byte quota (`16_384`).
    pub max_slot_bytes: usize,
}

/// Request payload for Control Plane `"memory.model.delete"` and `om memory models delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryModelDeleteRequest {
    /// Relative `StaticSlot` slug of the standing mental model to delete.
    pub slug: String,
}

/// Response payload for Control Plane `"memory.model.delete"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryModelDeleteResponse {
    /// Target relative `StaticSlot` slug.
    pub slug: String,
    /// `true` when a persisted mental model row existed and was deleted.
    pub deleted: bool,
    /// `true` when a corresponding kernel `StaticSlot` (`ext:memory:<slug>`) was deleted.
    pub slot_deleted: bool,
    /// Aggregate reserved `max_bytes` across remaining standing mental models.
    pub reserved_slot_bytes: usize,
    /// Kernel-enforced aggregate per-extension `StaticSlot` byte quota (`16_384`).
    pub max_slot_bytes: usize,
}

/// Request payload for Control Plane `"memory.export"` and `om memory export`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryExportRequest {
    /// Optional bank path or `<prefix>/*` pattern restricting exported memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
    /// Include superseded/forgotten historical memories when `true`.
    #[serde(default)]
    pub include_historical: bool,
    /// Include compiled standing mental models section when `true` (default `true`).
    #[serde(default = "default_true")]
    pub include_models: bool,
}

/// Response payload for Control Plane `"memory.export"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExportResponse {
    /// Deterministic Markdown document containing mental models and memories.
    pub markdown: String,
    /// Count of active memories included in `markdown`.
    pub active_count: u64,
    /// Count of historical memories included in `markdown`.
    pub historical_count: u64,
    /// Count of compiled mental models included in `markdown`.
    pub models_count: u64,
}

/// Memory-to-entity association edge included in [`MemoryGraphResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntityLink {
    /// Memory node identifier (`"mem_<hex>"`).
    pub memory_id: String,
    /// Canonical entity identifier (`"ent_<hex>"`).
    pub entity_id: String,
}

/// Request payload for Control Plane `"memory.graph"` and `om memory graph`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryGraphRequest {
    /// Optional exact bank path or `<prefix>/*` pattern restricting returned memory nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
    /// Optional epistemic kind filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MemoryKind>,
    /// Optional edge family filter (empty = all edge kinds).
    #[serde(default)]
    pub edge_kinds: Vec<EdgeKind>,
    /// Optional inclusive lower temporal bound (`COALESCE(valid_from_ms, ingested_at_ms)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// Optional inclusive upper temporal bound (`COALESCE(valid_from_ms, ingested_at_ms)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// Include superseded/forgotten historical memories when `true`.
    #[serde(default)]
    pub include_historical: bool,
    /// Maximum memory nodes returned (`1..=500`, default `120`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<usize>,
}

/// Self-contained graph snapshot returned by Control Plane `"memory.graph"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryGraphResponse {
    /// Selected memory nodes ordered newest-first (`ingested_at_ms DESC, id DESC`).
    pub nodes: Vec<MemoryRecord>,
    /// Directed edges whose `src_id` and `dst_id` are BOTH present in `nodes` (zero dangling edges).
    pub edges: Vec<MemoryEdgeRecord>,
    /// Distinct canonical entities linked to `nodes` (hydrated with full `aliases`).
    pub entities: Vec<EntitySummary>,
    /// Association edges linking `nodes` to `entities`.
    pub memory_entities: Vec<MemoryEntityLink>,
    /// `true` when matching nodes exceeded `max_nodes`.
    pub truncated: bool,
    /// Total matching memory nodes prior to `max_nodes` truncation.
    pub total_nodes: u64,
}

/// Request payload for Control Plane `"memory.entity.list"` and `om memory entities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryEntityListRequest {
    /// Optional exact bank path or `<prefix>/*` pattern restricting entities to matching memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
    /// Optional case-insensitive entity kind filter (e.g. `"person"`, `"project"`, `"tool"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Optional case-insensitive substring filter matching `canonical_name` or any alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// When `true` (default), includes only entities linked to at least one active memory.
    #[serde(default = "default_true")]
    pub active_only: bool,
    /// Page size (`1..=200`, default `50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Pagination offset (`0` default).
    #[serde(default)]
    pub offset: usize,
}

impl Default for MemoryEntityListRequest {
    fn default() -> Self {
        Self {
            bank: None,
            kind: None,
            query: None,
            active_only: true,
            limit: None,
            offset: 0,
        }
    }
}

/// Response payload for Control Plane `"memory.entity.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntityListResponse {
    /// Matching canonical entities ordered by mention count descending, then recency.
    pub entities: Vec<EntitySummary>,
    /// `true` when additional entities exist past `offset + entities.len()`.
    pub has_more: bool,
    /// Total matching entities across all pages.
    pub total: u64,
}

/// Request payload for Control Plane `"memory.episode.list"` and `om memory episodes`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryEpisodeListRequest {
    /// Optional exact stream key filter (`"foreground"` or `"bot:<id>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_key: Option<String>,
    /// Optional specialist Bot ID shorthand (resolves to `stream_key = "bot:<id>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Optional case-insensitive episode status filter (e.g. `"active"`, `"archived"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Optional inclusive lower temporal bound matched against `ended_at_ms >= since_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// Optional inclusive upper temporal bound matched against `started_at_ms <= until_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// Page size (`1..=200`, default `50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Pagination offset (`0` default).
    #[serde(default)]
    pub offset: usize,
}

/// Response payload for Control Plane `"memory.episode.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEpisodeListResponse {
    /// Matching tape-anchored L2 episodes ordered newest-first.
    pub episodes: Vec<EpisodeRecord>,
    /// `true` when additional episodes exist past `offset + episodes.len()`.
    pub has_more: bool,
    /// Total matching episodes across all pages.
    pub total: u64,
}

const fn default_true() -> bool {
    true
}
