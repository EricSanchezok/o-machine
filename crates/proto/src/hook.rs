// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable contracts for Upcall #2 (`Hook`): synchronous in-path boundary interception
//! across the four immutable topological crossings of the Oracle Machine (`BeforeInput`,
//! `BeforeInfer`, `BeforeCapability`, `AfterCapability`).

use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::event::{Part, Priority, Source};
use crate::{Map, Value};

/// Maximum ASCII length of a [`HookMeta::hook_id`] identifier.
pub const MAX_HOOK_ID_LEN: usize = 64;

/// Default synchronous hook timeout (`5 seconds`).
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 5_000;

/// Maximum permitted synchronous hook timeout (`5 minutes`; sliding when `allow_heartbeat == true`).
pub const MAX_HOOK_TIMEOUT_MS: u64 = 300_000;

/// Fixed topological boundary crossing of the Oracle Machine where a [`HookMeta`] attaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPoint {
    /// External input crossing into the tape (filter, normalize, or reject prior to persistence).
    BeforeInput,
    /// Context assembly crossing into the Oracle (strictly additive `Zone 3A` enrichment; mandatory `FailOpen`).
    BeforeInfer,
    /// Model-selected action crossing into the external world (allow, rewrite args, short-circuit, deny, or pause with heartbeat for approval).
    BeforeCapability,
    /// External capability output returning to the tape and Oracle (DLP redaction, filtering, or sanitization).
    AfterCapability,
}

impl HookPoint {
    /// Stable lowercase identifier for diagnostics and wire metadata.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BeforeInput => "before_input",
            Self::BeforeInfer => "before_infer",
            Self::BeforeCapability => "before_capability",
            Self::AfterCapability => "after_capability",
        }
    }
}

/// Failure handling strategy when a synchronous hook returns an error or times out.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookFailurePolicy {
    /// Log a telemetry trace, skip this hook, and continue execution (mandatory for [`HookPoint::BeforeInfer`]).
    #[default]
    FailOpen,
    /// Abort or deny the boundary transition immediately on hook error or timeout (for security/DLP/approval hooks).
    FailClosed,
}

/// Declarative registration metadata for a synchronous boundary hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookMeta {
    /// Stable hook identifier unique within its owning extension (`1..=64` ASCII `[a-z0-9_.-]`).
    pub hook_id: String,
    /// Fixed topological boundary point where this hook executes.
    pub point: HookPoint,
    /// Deterministic ascending execution priority (lower runs first; ties break by `(owner, hook_id)`).
    #[serde(default)]
    pub priority: i32,
    /// Per-invocation timeout ceiling in milliseconds (`1..=300_000`; defaults to `5_000`).
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    /// Behavior on hook error or timeout (must be [`HookFailurePolicy::FailOpen`] for [`HookPoint::BeforeInfer`]).
    #[serde(default)]
    pub on_error: HookFailurePolicy,
    /// Permits sliding heartbeat timeout extension on [`HookPoint::BeforeCapability`] (e.g. human approval).
    #[serde(default)]
    pub allow_heartbeat: bool,
}

#[inline]
const fn default_hook_timeout_ms() -> u64 {
    DEFAULT_HOOK_TIMEOUT_MS
}

impl HookMeta {
    /// Creates a [`HookMeta`] with sensible defaults (`priority = 0`, `5s` timeout, `FailOpen`).
    #[must_use]
    pub fn new(hook_id: impl Into<String>, point: HookPoint) -> Self {
        Self {
            hook_id: hook_id.into(),
            point,
            priority: 0,
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
            on_error: HookFailurePolicy::FailOpen,
            allow_heartbeat: false,
        }
    }

    /// Sets deterministic execution priority (lower values execute earlier).
    #[must_use]
    pub const fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Overrides timeout ceiling in milliseconds.
    #[must_use]
    pub const fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    /// Sets failure policy (`FailOpen` or `FailClosed`).
    #[must_use]
    pub const fn with_on_error(mut self, on_error: HookFailurePolicy) -> Self {
        self.on_error = on_error;
        self
    }

    /// Enables or disables sliding heartbeat extension (valid only on [`HookPoint::BeforeCapability`]).
    #[must_use]
    pub const fn with_heartbeat(mut self, allow_heartbeat: bool) -> Self {
        self.allow_heartbeat = allow_heartbeat;
        self
    }
}

/// Validates a [`HookMeta::hook_id`] (`1..=64` ASCII `[a-z0-9_.-]`).
#[inline]
#[must_use]
pub fn is_valid_hook_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_HOOK_ID_LEN
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

/// Payload delivered to [`HookPoint::BeforeInput`] hooks prior to tape ingestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeInputPayload {
    /// Authoritative channel or system source submitting this input.
    pub source: Source,
    /// Submitted multimodal message parts.
    pub parts: Vec<Part>,
    /// Requested scheduling priority (`Low`, `Normal`, `High`, `Urgent`).
    pub priority: Priority,
    /// Optional validated same-channel causal reply target (`Event::id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    /// Optional message-scoped routing metadata.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub meta: Map<String, Value>,
}

/// Decision returned by a [`HookPoint::BeforeInput`] hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BeforeInputVerdict {
    /// Accept input unchanged and proceed to subsequent hooks / tape ingestion.
    Continue,
    /// Replace parts (and optionally priority or metadata) before continuing.
    Rewrite {
        /// Replacement multimodal parts (must remain non-empty).
        parts: Vec<Part>,
        /// Optional replacement priority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<Priority>,
        /// Optional replacement metadata map.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<Map<String, Value>>,
    },
    /// Reject this input before tape persistence and return an error to the caller.
    Reject {
        /// Human-readable rejection reason.
        reason: String,
    },
}

/// Read-only snapshot delivered to [`HookPoint::BeforeInfer`] hooks prior to Oracle inference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeInferPayload {
    /// Agent tier assembling context.
    pub actor: Actor,
    /// Primary model identifier serving this turn.
    pub model_id: String,
    /// Incoming user parts triggering this turn.
    pub trigger_parts: Vec<Part>,
    /// Monotonic kernel turn identifier matching [`crate::signal::Signal::TurnFinished::turn_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    /// Structured trigger sources for this turn (human channels, Bots, or extensions).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trigger_sources: Vec<Source>,
    /// Current Unix epoch timestamp in milliseconds.
    pub now_ms: i64,
    /// Remaining `Zone 3A` UTF-8 byte budget available for dynamic context injection.
    pub remaining_bytes: usize,
}

/// Strictly additive `Zone 3A` context blocks returned by a [`HookPoint::BeforeInfer`] hook.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeInferOutput {
    /// Transient Markdown/text reference snippets appended strictly into `Zone 3A` within quota.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inject_texts: Vec<String>,
}

/// Payload delivered to [`HookPoint::BeforeCapability`] hooks before executing a capability call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeCapabilityPayload {
    /// Unforgeable calling agent identity.
    pub actor: Actor,
    /// Unique `call_id` correlating this invocation with its 1:1 `CapabilityResult`.
    pub call_id: String,
    /// Encoded capability name (`"send"`, `"spawn"`, `"<group>__<tool>"`, etc.).
    pub name: String,
    /// Proposed JSON invocation arguments.
    pub args: Value,
}

/// Decision returned by a [`HookPoint::BeforeCapability`] hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BeforeCapabilityVerdict {
    /// Permit execution with current arguments.
    Allow,
    /// Permit execution with normalized/rewritten JSON arguments.
    RewriteArgs {
        /// Replacement JSON arguments passed to subsequent hooks and capability execution.
        args: Value,
    },
    /// Skip capability execution and supply a synthetic result directly (e.g. cache hit).
    ShortCircuit {
        /// Synthetic multimodal output parts.
        parts: Vec<Part>,
        /// Whether the synthetic result represents an error.
        #[serde(default)]
        is_error: bool,
    },
    /// Block execution and feed an error `CapabilityResult` back to the calling agent.
    Deny {
        /// Human-readable denial reason surfaced in the paired `CapabilityResult`.
        reason: String,
    },
}

/// Payload delivered to [`HookPoint::AfterCapability`] hooks prior to blob offloading and tape commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterCapabilityPayload {
    /// Unforgeable calling agent identity.
    pub actor: Actor,
    /// Unique `call_id` of the completed invocation.
    pub call_id: String,
    /// Encoded capability name.
    pub name: String,
    /// Raw multimodal output parts produced by the capability.
    pub parts: Vec<Part>,
    /// Whether the capability returned an error.
    pub is_error: bool,
}

/// Transformation returned by a [`HookPoint::AfterCapability`] hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AfterCapabilityOutput {
    /// Preserve output parts and error flag unchanged.
    Keep,
    /// Replace output parts (e.g. DLP secret redaction or formatting cleanup) before persistence.
    Replace {
        /// Sanitized replacement parts.
        parts: Vec<Part>,
        /// Optional override for the `is_error` flag.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
    },
}

/// Tagged input envelope dispatched to a [`HookPoint`] handler (isomorphic to wire `HookInvoke`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "point", content = "payload", rename_all = "snake_case")]
pub enum HookInput {
    /// Input for [`HookPoint::BeforeInput`].
    BeforeInput(BeforeInputPayload),
    /// Input for [`HookPoint::BeforeInfer`].
    BeforeInfer(BeforeInferPayload),
    /// Input for [`HookPoint::BeforeCapability`].
    BeforeCapability(BeforeCapabilityPayload),
    /// Input for [`HookPoint::AfterCapability`].
    AfterCapability(AfterCapabilityPayload),
}

impl HookInput {
    /// Returns the [`HookPoint`] corresponding to this input variant.
    #[inline]
    #[must_use]
    pub const fn point(&self) -> HookPoint {
        match self {
            Self::BeforeInput(_) => HookPoint::BeforeInput,
            Self::BeforeInfer(_) => HookPoint::BeforeInfer,
            Self::BeforeCapability(_) => HookPoint::BeforeCapability,
            Self::AfterCapability(_) => HookPoint::AfterCapability,
        }
    }

    /// Returns the unforgeable [`Actor`] when present (`BeforeInfer`, `BeforeCapability`,
    /// `AfterCapability`), or `None` for external channel ingestion (`BeforeInput`).
    #[inline]
    #[must_use]
    pub const fn actor(&self) -> Option<&Actor> {
        match self {
            Self::BeforeInput(_) => None,
            Self::BeforeInfer(p) => Some(&p.actor),
            Self::BeforeCapability(p) => Some(&p.actor),
            Self::AfterCapability(p) => Some(&p.actor),
        }
    }
}

/// Tagged output envelope returned by a [`HookPoint`] handler (isomorphic to wire `HookResult`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "point", content = "result", rename_all = "snake_case")]
pub enum HookOutput {
    /// Output for [`HookPoint::BeforeInput`].
    BeforeInput(BeforeInputVerdict),
    /// Output for [`HookPoint::BeforeInfer`].
    BeforeInfer(BeforeInferOutput),
    /// Output for [`HookPoint::BeforeCapability`].
    BeforeCapability(BeforeCapabilityVerdict),
    /// Output for [`HookPoint::AfterCapability`].
    AfterCapability(AfterCapabilityOutput),
}

impl HookOutput {
    /// Returns the [`HookPoint`] corresponding to this output variant.
    #[inline]
    #[must_use]
    pub const fn point(&self) -> HookPoint {
        match self {
            Self::BeforeInput(_) => HookPoint::BeforeInput,
            Self::BeforeInfer(_) => HookPoint::BeforeInfer,
            Self::BeforeCapability(_) => HookPoint::BeforeCapability,
            Self::AfterCapability(_) => HookPoint::AfterCapability,
        }
    }
}

/// Diagnostic summary of a mounted hook returned by Control Plane `"hook.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookSummary {
    /// Owning local identifier or remote extension `SourceId`.
    pub owner: String,
    /// Hook registration metadata.
    pub meta: HookMeta,
}
