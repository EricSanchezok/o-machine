// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Session state machine, Directive, black-box trace recorder, and base Bot tool argument DTOs.

use std::collections::BTreeMap;
use std::fmt;

use proto::{BotId, Map, Value};
use serde::{Deserialize, Serialize};

use super::cerebellum::CerebellumUsage;
use super::wire::{BodyExecuteStatus, DisconnectPolicy};

/// Domain-neutral Brain-authored directive card governing the Cerebellum loop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Directive {
    /// Strictly monotonic revision incremented on every `set_directive` or `stop`.
    pub directive_revision: u64,
    /// Natural-language core objective.
    pub intent: String,
    /// Natural-language behavioral constraints and escalation instructions.
    #[serde(default)]
    pub rules: Vec<String>,
    /// Opaque structured parameters (validated against Body's `directive_params_schema` if present).
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Optional per-directive Cerebellum override (`Some("none")` disables Cerebellum explicitly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_override: Option<String>,
    /// Optional TTL in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Creation timestamp (Unix ms).
    pub created_at_ms: i64,
    /// Optional expiration timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Finite state machine phase of a Body session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// No Bot currently owns the write lease.
    Detached,
    /// Attached to a Bot, but safety lock is engaged until operator calls `unlock`.
    SafetyLocked,
    /// Attached and unlocked, awaiting a `Directive` or Brain domain-tool invocation.
    ReadyIdle,
    /// System-1 remote Cerebellum control loop is actively steering the Body.
    CerebellumActive,
    /// Brain is executing a System-2 Body domain tool (normal S1 suspended; emergency watch active).
    BrainToolActive,
    /// Emergency stop triggered by Body hazard or Urgent escalation.
    EmergencyHold,
    /// Human operator seized control via kill-switch, Body `HumanTakeover`, or `realtime` Floor Control.
    PausedByHuman,
}

impl SessionState {
    /// Stable lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Detached => "detached",
            Self::SafetyLocked => "safety_locked",
            Self::ReadyIdle => "ready_idle",
            Self::CerebellumActive => "cerebellum_active",
            Self::BrainToolActive => "brain_tool_active",
            Self::EmergencyHold => "emergency_hold",
            Self::PausedByHuman => "paused_by_human",
        }
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Disposition recorded for each Cerebellum step in [`SessionTraceEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HysteresisDecisionKind {
    /// Decision dispatched to Body via `body.execute`.
    Executed,
    /// Kept current action because candidate did not beat `switch_margin` during `min_commit_ms`.
    HeldByCommitWindow,
    /// Kept current action because `active_execution.interruptible == false`.
    HeldByNonInterruptible,
    /// Preempted current action via Body-declared `preempt_hysteresis == true`.
    Preempted,
    /// Halted before dispatching `body.execute` because a halting escalation fired on this tick.
    HaltedByEscalation,
    /// Suppressed because a Brain System-2 domain tool is currently running.
    SuppressedByBrainTool,
    /// Dropped because `response.directive_revision < current_revision` or `control_revision` changed.
    DroppedStaleRevision,
    /// Remote Cerebellum invocation failed (timeout, transport error, or invalid output).
    StepFailed,
}

impl HysteresisDecisionKind {
    /// Canonical `snake_case` label matching serde wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Executed => "executed",
            Self::HeldByCommitWindow => "held_by_commit_window",
            Self::HeldByNonInterruptible => "held_by_non_interruptible",
            Self::Preempted => "preempted",
            Self::HaltedByEscalation => "halted_by_escalation",
            Self::SuppressedByBrainTool => "suppressed_by_brain_tool",
            Self::DroppedStaleRevision => "dropped_stale_revision",
            Self::StepFailed => "step_failed",
        }
    }
}

impl fmt::Display for HysteresisDecisionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Single bounded black-box tick recorded by `SessionRecorder` (`embodied.session.trace`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTraceEntry {
    /// Wall-clock timestamp (Unix ms).
    pub timestamp_ms: i64,
    /// Body identifier.
    pub body_id: String,
    /// Active `directive_revision` when evaluated.
    pub directive_revision: u64,
    /// Monotonic step sequence number.
    pub step_sequence: u64,
    /// Correlated perception sequence number.
    pub perception_sequence: u64,
    /// Observed sample age at disposition, including remote inference and admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_age_ms: Option<i64>,
    /// Cerebellum ID invoked.
    pub cerebellum_id: String,
    /// Measured remote latency in milliseconds.
    pub latency_ms: u64,
    /// Number of discrete options presented (0 in `ActionChunk`).
    pub option_count: usize,
    /// Candidate selected by Cerebellum (if discrete/structured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_option_id: Option<String>,
    /// Requested secondary choices, before local arbitration.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub axis_choices: BTreeMap<String, String>,
    /// Top-1 probability if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top1_probability: Option<f32>,
    /// Normalized Shannon entropy if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_entropy: Option<f32>,
    /// Hysteresis / arbitration disposition.
    pub disposition: HysteresisDecisionKind,
    /// Admission at the Body. Absence leaves the outcome unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_status: Option<BodyExecuteStatus>,
    /// Dispatched `body.execute` command sequence (when executed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_sequence: Option<u64>,
    /// Triggered escalation code, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_code: Option<String>,
    /// Optional error note (timeout / circuit failover / transport issue).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Provider token usage when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CerebellumUsage>,
}

/// Live snapshot of a Body session surfaced via `embodied.session.{list,inspect}` and `list_bodies`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// Body identifier.
    pub body_id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Pure display label from handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_label: Option<String>,
    /// Whether the Body transport is currently connected.
    pub online: bool,
    /// Current session state machine phase.
    pub state: SessionState,
    /// Bound specialist `BotId`, if attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_bot_id: Option<BotId>,
    /// Effective `require_safety_unlock` policy (Body handshake OR operator override).
    pub require_safety_unlock: bool,
    /// Effective safety lock status (`operator_safety_locked || body_safety_locked`).
    pub safety_locked: bool,
    /// Whether an operator or host safety policy lock is currently engaged.
    #[serde(default)]
    pub operator_safety_locked: bool,
    /// Whether the Body's local safety interlock is currently engaged.
    #[serde(default)]
    pub body_safety_locked: bool,
    /// Declared behavior permitted by the Body while transport is disconnected.
    #[serde(default)]
    pub disconnect_policy: DisconnectPolicy,
    /// Effective active Cerebellum ID (`None` = Brain-only mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_cerebellum_id: Option<String>,
    /// Current monotonic `directive_revision`.
    pub directive_revision: u64,
    /// Active Brain `Directive`, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive: Option<Directive>,
    /// Mounted raw dynamic `CapabilityGroup` name (`b_<slug>`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_group_name: Option<String>,
    /// Mounted kernel-namespaced `CapabilityGroup` name (`ext_embodied_b_<slug>`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespaced_group_name: Option<String>,
    /// Last received perception sequence.
    pub last_perception_sequence: u64,
    /// Last received perception timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_perception_at_ms: Option<i64>,
    /// Compact sanitized preview of the latest perception summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary_preview: Option<String>,
    /// Total Cerebellum steps evaluated in this session.
    pub total_steps: u64,
    /// Total stale responses dropped due to `directive_revision` or `control_revision` mismatch.
    pub stale_dropped_steps: u64,
    /// Total escalations dispatched to the bound Bot.
    pub total_escalations: u64,
    /// Last emergency or pause reason, if in `EmergencyHold` or `PausedByHuman`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Base Bot Capability Tool Args (`ext_embodied_body__*`)
// ---------------------------------------------------------------------------

/// Arguments for `list_bodies`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListBodiesToolArgs {
    /// Include registered offline Bodies (default `false`).
    #[serde(default)]
    pub include_offline: bool,
}

/// Arguments for `attach`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachToolArgs {
    /// Target Body identifier (optional when the Bot carries `ext:embodied:body`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Optional explicit Cerebellum binding for this session (`"none"` forces Brain-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_id: Option<String>,
}

/// Arguments for `detach`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetachToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
}

/// Arguments for `set_directive`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetDirectiveToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Core natural-language objective.
    pub intent: String,
    /// Optional natural-language behavioral constraints and escalation rules.
    #[serde(default)]
    pub rules: Vec<String>,
    /// Optional structured Body-specific parameters (validated against `directive_params_schema`).
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Optional per-directive Cerebellum override (`"none"` disables Cerebellum).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_override: Option<String>,
    /// Optional directive TTL in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// Arguments for `stop`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Send `EmergencyHold` instead of `SoftPause`.
    #[serde(default)]
    pub emergency: bool,
    /// Optional human-readable stop reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Arguments for `observe`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserveToolArgs {
    /// Target Body identifier (optional when this Bot holds exactly one lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_id: Option<String>,
    /// Capture fresh media frames and upload them to `/v1/blobs` as `Part::Blob`.
    #[serde(default)]
    pub include_media: bool,
    /// Optional subset of `stream_id`s to capture when `include_media == true`.
    #[serde(default)]
    pub stream_ids: Vec<String>,
}
