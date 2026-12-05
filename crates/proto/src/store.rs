// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable persistence record & query DTOs (`Bot*` and `BlobMeta`) shared between
//! `kernel`, `storage`, `gateway`, and `apps/cli`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::capability::{CapabilityRule, MAX_POLICY_LAYERS, is_valid_policy_layer_name};
use crate::event::Part;
use crate::id::{BlobId, BotId, SourceId};
use crate::identity::FieldPatch;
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

const fn default_true() -> bool {
    true
}

/// Pure, semantic-free isolation and capability-scoping policy persisted on each [`BotRecord`].
///
/// Defaults mirror an unrestricted internal specialist Bot (empty `capability_layers`,
/// `inherit_static_slots = true`, `inherit_before_infer_hooks = true`, `in_roster = true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPolicy {
    /// Named declarative capability filter layers evaluated as strict logical `AND` intersection
    /// on top of `CapabilityExposure::allows_bot()`. Empty map inherits all Bot capabilities.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub capability_layers: BTreeMap<String, CapabilityRule>,
    /// Whether this Bot inherits host `StaticSlot` blocks into `Zone B0D` (`true` default).
    #[serde(default = "default_true")]
    pub inherit_static_slots: bool,
    /// Whether this Bot runs host `HookPoint::BeforeInfer` hooks into `Zone 3A` (`true` default).
    /// `BeforeCapability` and `AfterCapability` security/DLP hooks always run regardless of this flag.
    #[serde(default = "default_true")]
    pub inherit_before_infer_hooks: bool,
    /// Whether this Bot appears in Foreground's 64-slot `Zone 3B` live roster (`true` default).
    /// Non-roster Bots (`false`) remain queryable via `bot.query`/`bot.get` and do not send
    /// automatic failure alerts to Foreground.
    #[serde(default = "default_true")]
    pub in_roster: bool,
}

impl Default for BotPolicy {
    fn default() -> Self {
        Self {
            capability_layers: BTreeMap::new(),
            inherit_static_slots: true,
            inherit_before_infer_hooks: true,
            in_roster: true,
        }
    }
}

impl BotPolicy {
    /// Returns `true` when no capability filter layers restrict the `allows_bot()` tool pool.
    #[inline]
    #[must_use]
    pub fn is_unrestricted_capabilities(&self) -> bool {
        self.capability_layers.is_empty()
    }

    /// Returns `true` when every configured capability layer permits `(encoded_name, group_name, source_id)`.
    #[must_use]
    pub fn allows_capability(
        &self,
        encoded_name: &str,
        group_name: &str,
        source_id: Option<&SourceId>,
    ) -> bool {
        self.capability_layers
            .values()
            .all(|rule| rule.allows(encoded_name, group_name, source_id))
    }

    /// Validates and normalizes every layer name and selector inside this policy.
    pub fn normalize(&self) -> Result<Self, String> {
        if self.capability_layers.len() > MAX_POLICY_LAYERS {
            return Err(format!(
                "bot policy exceeds maximum of {MAX_POLICY_LAYERS} capability layers"
            ));
        }
        let mut normalized_layers = BTreeMap::new();
        for (layer_name, rule) in &self.capability_layers {
            if !is_valid_policy_layer_name(layer_name) {
                return Err(format!("invalid bot policy layer name '{layer_name}'"));
            }
            normalized_layers.insert(layer_name.clone(), rule.normalize()?);
        }
        Ok(Self {
            capability_layers: normalized_layers,
            inherit_static_slots: self.inherit_static_slots,
            inherit_before_infer_hooks: self.inherit_before_infer_hooks,
            in_roster: self.in_roster,
        })
    }

    /// Applies `patch` in-place, upserting `Some` layers, removing `None` layers, and updating flags.
    pub fn apply_patch(&mut self, patch: &BotPolicyPatch) {
        for (layer_name, maybe_rule) in &patch.capability_layers {
            match maybe_rule {
                Some(rule) => {
                    self.capability_layers
                        .insert(layer_name.clone(), rule.clone());
                }
                None => {
                    self.capability_layers.remove(layer_name);
                }
            }
        }
        if let Some(v) = patch.inherit_static_slots {
            self.inherit_static_slots = v;
        }
        if let Some(v) = patch.inherit_before_infer_hooks {
            self.inherit_before_infer_hooks = v;
        }
        if let Some(v) = patch.in_roster {
            self.in_roster = v;
        }
    }
}

/// Partial update applied to a Bot's [`BotPolicy`] via `bot.patch` or `patch_bot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPolicyPatch {
    /// Named capability layers to upsert (`Some(rule)`) or remove (`None` / JSON `null`).
    /// Unmentioned layer keys remain untouched.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub capability_layers: BTreeMap<String, Option<CapabilityRule>>,
    /// Optional update to [`BotPolicy::inherit_static_slots`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherit_static_slots: Option<bool>,
    /// Optional update to [`BotPolicy::inherit_before_infer_hooks`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherit_before_infer_hooks: Option<bool>,
    /// Optional update to [`BotPolicy::in_roster`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_roster: Option<bool>,
}

impl BotPolicyPatch {
    /// Returns `true` when no field or capability layer is modified.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.capability_layers.is_empty()
            && self.inherit_static_slots.is_none()
            && self.inherit_before_infer_hooks.is_none()
            && self.in_roster.is_none()
    }

    /// Validates and normalizes every layer name and rule present in this patch.
    pub fn normalize(&self) -> Result<Self, String> {
        let mut normalized_layers = BTreeMap::new();
        for (layer_name, maybe_rule) in &self.capability_layers {
            if !is_valid_policy_layer_name(layer_name) {
                return Err(format!("invalid bot policy layer name '{layer_name}'"));
            }
            let normalized_rule = maybe_rule
                .as_ref()
                .map(CapabilityRule::normalize)
                .transpose()?;
            normalized_layers.insert(layer_name.clone(), normalized_rule);
        }
        Ok(Self {
            capability_layers: normalized_layers,
            inherit_static_slots: self.inherit_static_slots,
            inherit_before_infer_hooks: self.inherit_before_infer_hooks,
            in_roster: self.in_roster,
        })
    }
}

/// Partial profile and policy update payload for Control Plane `"bot.patch"` and `BotStore::patch`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    }
}

/// Authoritative persistent record of a specialist `Bot` stored in `BotStore`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotRecord {
    /// Unique persistent `Bot` identifier.
    pub id: BotId,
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
            if next_policy.capability_layers.len() > MAX_POLICY_LAYERS {
                return Err(format!(
                    "bot policy exceeds maximum of {MAX_POLICY_LAYERS} capability layers"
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
    /// Short handle.
    pub name: String,
    /// One-sentence responsibility summary.
    pub role: String,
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
            name: rec.name.clone(),
            role: rec.role.clone(),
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
