// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable persistence record & query DTOs (`Bot*` and `BlobMeta`) shared between
//! `kernel`, `storage`, `gateway`, and `apps/cli`.

use serde::{Deserialize, Serialize};

use crate::event::Part;
use crate::id::{BlobId, BotId, SourceId};
use crate::identity::FieldPatch;
use crate::oracle::ReasoningEffort;
use crate::policy::{BotPolicy, BotPolicyPatch, MAX_POLICY_LAYERS};
use crate::telemetry::UsageSummary;

/// Lifecycle state of a specialist `Bot` persisted in `BotStore`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotStatus {
    /// Sleeping at zero RAM/coroutine cost, ready to wake on incoming `talk`.
    #[default]
    Idle,
    /// Actively executing or queued for a `BotPool` concurrency slot.
    Running,
    /// Last run terminated due to an unhandled provider, crash, or stuck-loop error.
    Failed,
    /// Last run was explicitly halted via `stop` (`Bot` remains addressable via `talk`).
    Cancelled,
    /// Soft-archived via `close`; evicted from the 64-slot live roster and closed to new `talk`s.
    Closed,
}

impl BotStatus {
    /// Returns `true` when the `Bot` is actively `Running`.
    #[inline]
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    /// Returns `true` when the `Bot` has been retired via `close`.
    #[inline]
    pub const fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }

    /// Stable lowercase status label matching serde representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Closed => "closed",
        }
    }
}

/// Deterministic anchor holding the most recent `EventKind::User` message delivered to a `Bot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAnchor {
    /// `Event::id` of the anchored `User` message on `Timeline::Bot(id)`.
    pub event_id: u64,
    /// Original `Part` payload (preserving sender attribution prefix).
    pub parts: Vec<Part>,
}

/// Partial profile and policy update payload for Control Plane `"bot.patch"` and `BotStore::patch`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotPatch {
    /// Optional replacement Bot handle (`name`, trimmed non-empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional replacement responsibility summary (`role`, trimmed non-empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Optional replacement or removal (`null` -> [`FieldPatch::Clear`]) of `instructions`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub instructions: FieldPatch<String>,
    /// Optional partial update applied to [`BotRecord::policy`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<BotPolicyPatch>,
    /// Optional replacement or removal (`null` -> [`FieldPatch::Clear`]) of per-Bot model route/ID override.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub model: FieldPatch<String>,
    /// Optional replacement or removal (`null` -> [`FieldPatch::Clear`]) of per-Bot reasoning effort override.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub reasoning_effort: FieldPatch<ReasoningEffort>,
}

impl BotPatch {
    /// Returns `true` when this patch makes zero modifications.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.role.is_none()
            && self.instructions.is_unchanged()
            && self.policy.as_ref().is_none_or(BotPolicyPatch::is_empty)
            && self.model.is_unchanged()
            && self.reasoning_effort.is_unchanged()
    }
}

/// Authoritative persistent record of a specialist `Bot` stored in `BotStore`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotRecord {
    /// Unique persistent `Bot` identifier.
    pub id: BotId,
    /// Immutable originating extension [`SourceId`] when spawned by an extension token (`None` for
    /// Foreground / operator-owned Bots). Used for attribution, filtering, and `event.list` privacy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
    /// Short human- and model-readable handle (e.g. `"mc-companion"`, `"sqlite-dev"`).
    pub name: String,
    /// One-sentence responsibility shown in Foreground's `Zone 3B` 64-slot roster and Bot's `Zone 0B`.
    pub role: String,
    /// Detailed role instructions combined with `role` inside Bot's static `Zone 0B` system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Isolation and capability-scoping policy governing this Bot's runtime boundary.
    #[serde(default)]
    pub policy: BotPolicy,
    /// Optional per-Bot model route/ID override (`None` inherits `bot_model` / `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional per-Bot reasoning effort override (`None` inherits `bot_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Current lifecycle state.
    pub status: BotStatus,
    /// Concise 1-2 sentence status note from the Bot's latest run or error (rendered in the 64-slot roster).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    /// Highest `Event::id` on `Timeline::Bot(id)` folded into `compacted_summary` (`0` = uncompacted).
    #[serde(default)]
    pub compacted_through_id: u64,
    /// Single-block rolling compaction summary of `Timeline::Bot(id)` up through `compacted_through_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_summary: Option<String>,
    /// Latest `User` message anchor deterministically re-inserted when `event_id <= compacted_through_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<BotAnchor>,
    /// Cumulative token and USD spend across all runs of this `Bot`.
    #[serde(default)]
    pub total_usage: UsageSummary,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Last status/activity update timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

impl BotRecord {
    /// Applies a validated [`BotPatch`] in-place, enforcing [`MAX_POLICY_LAYERS`] and monotonic
    /// `updated_at`. Callers must enforce `Closed` archival guards prior to calling.
    pub fn apply_patch(&mut self, patch: &BotPatch, updated_at: i64) -> Result<(), String> {
        let mut next_policy = self.policy.clone();
        if let Some(policy_patch) = &patch.policy {
            next_policy.apply_patch(policy_patch);
            if next_policy.layers.len() > MAX_POLICY_LAYERS {
                return Err(format!(
                    "bot policy exceeds maximum of {MAX_POLICY_LAYERS} policy layers"
                ));
            }
        }
        if let Some(name) = &patch.name {
            self.name.clone_from(name);
        }
        if let Some(role) = &patch.role {
            self.role.clone_from(role);
        }
        match &patch.instructions {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => self.instructions = None,
            FieldPatch::Set(val) => self.instructions = Some(val.clone()),
        }
        match &patch.model {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => self.model = None,
            FieldPatch::Set(val) => self.model = Some(val.clone()),
        }
        match &patch.reasoning_effort {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => self.reasoning_effort = None,
            FieldPatch::Set(val) => self.reasoning_effort = Some(*val),
        }
        self.policy = next_policy;
        self.updated_at = self.updated_at.max(updated_at);
        Ok(())
    }
}

/// Compact `Bot` descriptor rendered in Foreground's 64-slot `Zone 3B` roster and `query_bots` pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSummary {
    /// Unique `Bot` identifier.
    pub id: BotId,
    /// Immutable owning extension [`SourceId`] when spawned by an extension token (`None` for
    /// Foreground / operator-owned Bots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
    /// Short handle.
    pub name: String,
    /// One-sentence responsibility summary.
    pub role: String,
    /// Optional per-Bot model route/ID override (`None` inherits `bot_model` / `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional per-Bot reasoning effort override (`None` inherits `bot_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Current lifecycle state.
    pub status: BotStatus,
    /// Concise 1-2 sentence status note from the Bot's latest run or error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    /// Last update timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

impl From<&BotRecord> for BotSummary {
    fn from(rec: &BotRecord) -> Self {
        Self {
            id: rec.id.clone(),
            owner: rec.owner.clone(),
            name: rec.name.clone(),
            role: rec.role.clone(),
            model: rec.model.clone(),
            reasoning_effort: rec.reasoning_effort,
            status: rec.status,
            status_note: rec.status_note.clone(),
            updated_at: rec.updated_at,
        }
    }
}

/// Keyset pagination cursor ordering Bots deterministically by `(updated_at DESC, id DESC)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCursor {
    /// `updated_at` timestamp of the last item in the previous page.
    pub updated_at: i64,
    /// Tie-breaking `BotId` of the last item in the previous page.
    pub id: BotId,
}

/// Filter and pagination parameters for `BotStore::query`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotQuery {
    /// Optional status filter (`None` searches all statuses including `Closed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<BotStatus>,
    /// Optional owning extension [`SourceId`] filter (`None` searches all owners).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
    /// Optional filter on [`BotPolicy::in_roster`] (`None` searches both roster and non-roster Bots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_roster: Option<bool>,
    /// Optional case-insensitive substring matched against `name`, `role`, and `status_note`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    /// Optional keyset cursor returned by a prior [`BotPage`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<BotCursor>,
    /// Maximum items to return.
    pub limit: usize,
}

/// Paginated result returned by `BotStore::query`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPage {
    /// Matching `BotSummary` items ordered by `(updated_at DESC, id DESC)`.
    pub items: Vec<BotSummary>,
    /// Keyset cursor for fetching the next page (`None` when exhausted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<BotCursor>,
}

/// Lightweight binary asset descriptor returned by `BlobStore::head` without loading payload bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMeta {
    /// Content-addressed blob identifier.
    pub id: BlobId,
    /// Media type (e.g. `"image/png"`, `"text/plain; charset=utf-8"`).
    pub mime: String,
    /// Optional original filename or label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Total byte length of the stored binary payload.
    pub size_bytes: u64,
    /// `true` once permanently anchored via `BlobStore::pin`; `false` while governed by ephemeral TTL.
    pub pinned: bool,
}
