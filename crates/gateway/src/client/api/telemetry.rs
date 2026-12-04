// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `usage.{list,summary}` billing and telemetry domain sub-client.

use proto::Value;
use proto::telemetry::{UsageRecord, UsageSummary};
use serde_json::{Map, json};

use super::decode_field;
use crate::client::OMachineClient;
use crate::error::Result;

/// Zero-cost borrowed sub-client for billing and telemetry queries (`usage.*`).
#[derive(Debug, Clone, Copy)]
pub struct TelemetryApi<'a>(pub(super) &'a OMachineClient);

impl TelemetryApi<'_> {
    /// Queries individual per-call usage records (`"usage.list"`).
    pub async fn usage_list(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        caller_prefix: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<UsageRecord>> {
        let req = build_usage_request(start_ms, end_ms, caller_prefix, limit);
        let payload = self.0.control_ok("usage.list", req).await?;
        decode_field("usage.list", payload, "records")
    }

    /// Queries aggregated token and USD billing usage (`"usage.summary"`).
    pub async fn usage_summary(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        caller_prefix: Option<&str>,
    ) -> Result<UsageSummary> {
        let req = build_usage_request(start_ms, end_ms, caller_prefix, None);
        let payload = self.0.control_ok("usage.summary", req).await?;
        decode_field("usage.summary", payload, "summary")
    }
}

fn build_usage_request(
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    caller_prefix: Option<&str>,
    limit: Option<usize>,
) -> Value {
    let mut req = Map::new();
    if let Some(start) = start_ms {
        req.insert("start_ms".to_owned(), json!(start));
    }
    if let Some(end) = end_ms {
        req.insert("end_ms".to_owned(), json!(end));
    }
    if let Some(prefix) = caller_prefix {
        req.insert("caller_prefix".to_owned(), json!(prefix));
    }
    if let Some(limit) = limit {
        req.insert("limit".to_owned(), json!(limit));
    }
    Value::Object(req)
}
