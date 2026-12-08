// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `timeline.{submit,cancel}` and `event.{list,append}` domain sub-client.

use proto::control::{
    EventAppendReceipt, EventAppendRequest, EventPage, TimelineSubmitReceipt, TimelineSubmitRequest,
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

    /// Purges queued inputs for `source_id` (or bound token source) and cancels active turn if owned (`"timeline.cancel"`).
    pub async fn cancel(&self, source_id: Option<&SourceId>) -> Result<SourceId> {
        let body = source_id.map_or_else(|| json!({}), |src| json!({ "source_id": src }));
        let payload = self.0.control_ok("timeline.cancel", body).await?;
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
}
