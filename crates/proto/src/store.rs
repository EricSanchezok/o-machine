// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable persistence record & query DTOs (`Bot*` and `BlobMeta`) shared between
//! `kernel`, `storage`, `gateway`, and `apps/cli`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::event::Part;
use crate::id::{BlobId, BotId, SourceId};
use crate::identity::FieldPatch;
use crate::oracle::ReasoningEffort;
use crate::policy::{BotPolicy, BotPolicyPatch, MAX_POLICY_LAYERS, MountedScope};
use crate::telemetry::UsageSummary;

/// Maximum number of `labels` entries allowed on a single specialist `Bot`.
pub const MAX_BOT_LABELS: usize = 32;

/// Maximum ASCII byte length of a `Bot.labels` key.
pub const MAX_BOT_LABEL_KEY_LEN: usize = 64;

/// Maximum UTF-8 byte length of a trimmed `Bot.labels` value.
pub const MAX_BOT_LABEL_VALUE_LEN: usize = 128;

/// Returns `true` when `key` is a valid `Bot.labels` key:
/// `1..=64` lowercase ASCII `[a-z0-9_.:/-]`, starting and ending with `[a-z0-9]`,
/// with no `".."` or `"//"` sequences.
#[must_use]
pub fn is_valid_bot_label_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_BOT_LABEL_KEY_LEN {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        || !matches!(bytes[bytes.len() - 1], b'a'..=b'z' | b'0'..=b'9')
    {
        return false;
    }
    if key.contains("..") || key.contains("//") {
        return false;
    }
    bytes.iter().all(|b| {
        matches!(
            b,
            b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b':' | b'/' | b'-'
        )
    })
}

/// Returns `true` when `value` is a valid trimmed `Bot.labels` value
/// (`1..=128` UTF-8 bytes, no leading/trailing whitespace, no control characters).
#[must_use]
pub fn is_valid_bot_label_value(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed == value
        && value.len() <= MAX_BOT_LABEL_VALUE_LEN
        && !value.chars().any(char::is_control)
}

/// Validates and normalizes an initial `Bot.labels` map (`<= MAX_BOT_LABELS` entries).
pub fn normalize_bot_labels(
    labels: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    if labels.len() > MAX_BOT_LABELS {
        return Err(format!(
            "bot labels exceed maximum of {MAX_BOT_LABELS} entries"
        ));
    }
    let mut out = BTreeMap::new();
    for (key, raw_val) in labels {
        if !is_valid_bot_label_key(&key) {
            return Err(format!(
                "invalid bot label key '{key}' (expected 1..={MAX_BOT_LABEL_KEY_LEN} lowercase ASCII [a-z0-9_.:/-] with alphanumeric ends and no '..' or '//')"
            ));
        }
        let val = raw_val.trim().to_owned();
        if !is_valid_bot_label_value(&val) {
            return Err(format!(
                "invalid bot label value for '{key}' (expected 1..={MAX_BOT_LABEL_VALUE_LEN} trimmed non-control UTF-8 bytes)"
            ));
        }
        out.insert(key, val);
    }
    Ok(out)
}

/// Validates and normalizes a partial `BotPatch.labels` update (`Some(v)` upserts, `None` deletes).
pub fn normalize_bot_label_patch(
    labels: BTreeMap<String, Option<String>>,
) -> Result<BTreeMap<String, Option<String>>, String> {
    let mut out = BTreeMap::new();
    for (key, maybe_val) in labels {
        if !is_valid_bot_label_key(&key) {
            return Err(format!(
                "invalid bot label key '{key}' (expected 1..={MAX_BOT_LABEL_KEY_LEN} lowercase ASCII [a-z0-9_.:/-] with alphanumeric ends and no '..' or '//')"
            ));
        }
        let normalized_val = match maybe_val {
            Some(raw_val) => {
                let val = raw_val.trim().to_owned();
                if !is_valid_bot_label_value(&val) {
                    return Err(format!(
                        "invalid bot label value for '{key}' (expected 1..={MAX_BOT_LABEL_VALUE_LEN} trimmed non-control UTF-8 bytes; pass null to delete)"
                    ));
                }
                Some(val)
            }
            None => None,
        };
        out.insert(key, normalized_val);
    }
    Ok(out)
}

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
    /// Optional partial metadata label updates (`Some(v)` upserts, `None` deletes).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, Option<String>>,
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
            && self.labels.is_empty()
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
    /// Bounded semantic-free coordinate labels (`<= MAX_BOT_LABELS`) queryable via `BotQuery.labels`
    /// and propagated read-only to capabilities and hooks on `InvokeContext` / `HookContext`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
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
    /// Applies a validated [`BotPatch`] in-place, enforcing [`MAX_POLICY_LAYERS`],
    /// [`MAX_BOT_LABELS`], and monotonic `updated_at`. Callers must enforce `Closed` archival
    /// guards prior to calling.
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
        let mut next_labels = self.labels.clone();
        for (key, maybe_val) in &patch.labels {
            match maybe_val {
                Some(val) => {
                    next_labels.insert(key.clone(), val.clone());
                }
                None => {
                    next_labels.remove(key);
                }
            }
        }
        if next_labels.len() > MAX_BOT_LABELS {
            return Err(format!(
                "bot labels exceed maximum of {MAX_BOT_LABELS} entries"
            ));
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
        self.labels = next_labels;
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
    /// Bounded semantic-free coordinate labels (`<= MAX_BOT_LABELS`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// Compact projection of the Bot's mounted capability groups.
    #[serde(default)]
    pub mounted_groups: MountedScope,
    /// Compact projection of the Bot's mounted cloud/remote skills.
    #[serde(default)]
    pub mounted_skills: MountedScope,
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
            labels: rec.labels.clone(),
            mounted_groups: rec.policy.mounted_groups_summary(),
            mounted_skills: rec.policy.mounted_skills_summary(),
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
    /// Optional exact-match `AND` label selector (every `(key, value)` pair must match).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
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

/// Compact resource and semantic footprint (`F_Δ`) persisted for one committed Foreground update.
///
/// Consumed by Tier-1 structural intersection (`writes` against an active trajectory's
/// `reads ∪ writes`) and Tier-2 semantic arbitration (`summary`) without scanning full history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundCommitFootprint {
    /// Scoped, resolved resource patterns read during this committed update (`R_Δ^res`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Scoped, resolved resource patterns written or externally affected (`W_Δ^res`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    /// Bounded compact summary of triggering inputs, effects, and outcome for Tier-2 arbitration.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

/// Immutable ledger record for one atomic `EventStream::Foreground` history version increment (`v`).
///
/// Every writer to `EventStream::Foreground` — both Foreground trajectory commits
/// (`turn_id = Some(id)`) and passive `event.append` writes (`turn_id = None`) — advances the
/// monotonic version through this ledger so concurrent speculative trajectories never miss a
/// committed update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundCommit {
    /// Strictly monotonic Foreground committed history version (`>= 1`).
    pub version: u64,
    /// Originating Foreground trajectory `turn_id` (`None` for passive `event.append` writes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    /// First `Event::id` appended to `EventStream::Foreground` in this atomic commit.
    pub first_event_id: u64,
    /// Last `Event::id` appended to `EventStream::Foreground` in this atomic commit.
    pub last_event_id: u64,
    /// Compact resource and semantic footprint persisted for concurrent trajectory validation.
    #[serde(default)]
    pub footprint: ForegroundCommitFootprint,
    /// Commit timestamp in Unix epoch milliseconds.
    pub committed_at: i64,
}
