// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable persistence record & query DTOs (`Bot*` and `BlobMeta`) shared between
//! `kernel`, `storage`, `gateway`, and `apps/cli`.

use serde::{Deserialize, Serialize};

use crate::event::Part;
use crate::id::{BlobId, BotId};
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
