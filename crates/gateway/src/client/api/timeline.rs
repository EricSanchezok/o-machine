// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `timeline.{submit,cancel,context,compact,surface,channels}` and
//! `event.{list,get,search,append}` domain sub-client.

use proto::control::{
    ChannelLedgerSummary, EventAppendReceipt, EventAppendRequest, EventGetRequest,
    EventGetResponse, EventPage, EventSearchPage, EventSearchRequest, TimelineCompactReceipt,
    TimelineCompactRequest, TimelineContextSnapshot, TimelineSubmitReceipt, TimelineSubmitRequest,
    TimelineSurfaceSnapshot,
};
use proto::{SourceId, Value};
use serde_json::{Map, json};

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for timeline submission, cancellation, and bidirectional event queries.
#[derive(Debug, Clone, Copy)]
pub struct TimelineApi<'a>(pub(super) &'a OMachineClient);

impl TimelineApi<'_> {
    /// Submits a priority input trigger onto `Timeline::Channel` (`"timeline.submit"`).
    pub async fn submit(&self, req: &TimelineSubmitRequest) -> Result<TimelineSubmitReceipt> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize TimelineSubmitRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("timeline.submit", body).await?;
        decode_value("timeline.submit", payload)
    }

    /// Purges queued inputs for `source_id` (or bound token source) and cancels active turn(s),
    /// optionally targeting one specific `turn_id` (`"timeline.cancel"`).
    pub async fn cancel(
        &self,
        source_id: Option<&SourceId>,
        turn_id: Option<u64>,
    ) -> Result<SourceId> {
        let mut req = Map::new();
        if let Some(src) = source_id {
            req.insert("source_id".to_owned(), json!(src));
        }
        if let Some(tid) = turn_id {
            req.insert("turn_id".to_owned(), json!(tid));
        }
        let payload = self
            .0
            .control_ok("timeline.cancel", Value::Object(req))
            .await?;
        decode_field("timeline.cancel", payload, "source_id")
    }

    /// Passively appends one immutable event onto `Timeline::Channel` or `Timeline::Foreground`
    /// without waking Foreground (`"event.append"`).
    pub async fn append(&self, req: &EventAppendRequest) -> Result<EventAppendReceipt> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize EventAppendRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("event.append", body).await?;
        decode_value("event.append", payload)
    }

    /// Lists immutable events strictly after `since_id` in ascending `id` order (`"event.list"`).
    pub async fn events_since(
        &self,
        timeline: &str,
        since_id: u64,
        limit: Option<usize>,
    ) -> Result<EventPage> {
        let mut req = Map::new();
        req.insert("timeline".to_owned(), json!(timeline));
        req.insert("since_id".to_owned(), json!(since_id));
        if let Some(limit) = limit {
            req.insert("limit".to_owned(), json!(limit));
        }
        let payload = self.0.control_ok("event.list", Value::Object(req)).await?;
        decode_value("event.list", payload)
    }

    /// Lists the latest immutable events strictly before `before_id` (or the latest events when
    /// `before_id` is `None`), returned in ascending `id` order (`"event.list"`).
    pub async fn events_before(
        &self,
        timeline: &str,
        before_id: Option<u64>,
        limit: Option<usize>,
    ) -> Result<EventPage> {
        let mut req = Map::new();
        req.insert("timeline".to_owned(), json!(timeline));
        if let Some(before) = before_id {
            req.insert("before_id".to_owned(), json!(before));
        }
        if let Some(limit) = limit {
            req.insert("limit".to_owned(), json!(limit));
        }
        let payload = self.0.control_ok("event.list", Value::Object(req)).await?;
        decode_value("event.list", payload)
    }

    /// Inspects read-only context token occupancy and compaction state (`"timeline.context"`).
    pub async fn context(
        &self,
        timeline: &str,
        include_summary: bool,
    ) -> Result<TimelineContextSnapshot> {
        let payload = self
            .0
            .control_ok(
                "timeline.context",
                json!({ "timeline": timeline, "include_summary": include_summary }),
            )
            .await?;
        decode_value("timeline.context", payload)
    }

    /// Runs Turn-boundary manual compaction on `"foreground"` or an idle `"bot:<id>"`
    /// (`"timeline.compact"`).
    pub async fn compact(&self, req: &TimelineCompactRequest) -> Result<TimelineCompactReceipt> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize TimelineCompactRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("timeline.compact", body).await?;
        decode_value("timeline.compact", payload)
    }

    /// Inspects an actor's assembled static `TurnSurface` (`"timeline.surface"`).
    pub async fn surface(
        &self,
        timeline: &str,
        include_prompt: bool,
    ) -> Result<TimelineSurfaceSnapshot> {
        let payload = self
            .0
            .control_ok(
                "timeline.surface",
                json!({ "timeline": timeline, "include_prompt": include_prompt }),
            )
            .await?;
        decode_value("timeline.surface", payload)
    }

    /// Lists merged persisted and online external Channel ledgers (`"timeline.channels"`).
    pub async fn channels(&self, limit: Option<usize>) -> Result<Vec<ChannelLedgerSummary>> {
        let body = limit.map_or_else(|| json!({}), |n| json!({ "limit": n }));
        let payload = self.0.control_ok("timeline.channels", body).await?;
        decode_field("timeline.channels", payload, "channels")
    }

    /// Fetches one exact event by ID with an optional symmetric neighborhood (`"event.get"`).
    pub async fn event_get(&self, req: &EventGetRequest) -> Result<EventGetResponse> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize EventGetRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("event.get", body).await?;
        decode_value("event.get", payload)
    }

    /// Searches a timeline by keyword, event kind, timestamp bounds, and cursor (`"event.search"`).
    pub async fn event_search(&self, req: &EventSearchRequest) -> Result<EventSearchPage> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize EventSearchRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("event.search", body).await?;
        decode_value("event.search", payload)
    }
}
