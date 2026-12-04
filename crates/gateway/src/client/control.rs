// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed Control Plane RPC methods on [`OMachineClient`] matching
//! `kernel::gateway::control` 1:1 (`status`, `config.*`, `slot.*`, `model.*`, `capability.*`,
//! `bot.*`, `event.*`, `token.*`, `usage.*`, and `blob.sweep`).

use kernel::capability::GroupClaim;
use kernel::gateway::TokenSummary;
use kernel::oracle::ModelSpec;
use kernel::runtime::{RuntimeConfigPatch, RuntimeConfigView, StaticSlot};
use kernel::store::{BotPage, BotQuery, BotRecord, BotSummary};
use kernel::telemetry::{MetricsSnapshot, UsageRecord, UsageSummary};
use proto::capability::CapabilitySpec;
use proto::event::{Event, Source};
use proto::hook::HookSummary;
use proto::{BotId, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};

use super::OMachineClient;
use crate::error::{GatewayError, Result};

/// Typed point-in-time overview returned by Control Plane `"status"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    /// Point-in-time kernel gauges and monotonic counters.
    pub metrics: MetricsSnapshot,
    /// Currently connected Data Plane sources.
    pub active_sources: Vec<Source>,
    /// Active specialist `Bot` roster snapshot.
    pub bots: Vec<BotSummary>,
    /// Online executable capability specs.
    pub capabilities: Vec<CapabilitySpec>,
    /// Stage-1 Foreground capability group claims.
    pub bot_claims: Vec<GroupClaim>,
    /// Configured/discovered model specs exposed by the server's `Oracle`.
    pub models: Vec<ModelSpec>,
}

/// Typed capability inventory returned by Control Plane `"capability.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySnapshot {
    /// Online executable capability specs.
    pub capabilities: Vec<CapabilitySpec>,
    /// Stage-1 Foreground capability group claims.
    pub bot_claims: Vec<GroupClaim>,
}

/// Typed cleanup report returned by Control Plane `"blob.sweep"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobSweepReport {
    /// Number of expired ephemeral blobs removed.
    pub removed: u64,
    /// Cutoff timestamp in epoch milliseconds applied during the sweep.
    pub cutoff_ms: i64,
}

impl OMachineClient {
    /// Fetches a full runtime status snapshot (`"status"`).
    pub async fn status(&self) -> Result<StatusSnapshot> {
        let payload = self.control_ok("status", json!({})).await?;
        decode_value("status", payload)
    }

    /// Fetches the active hot-reloadable runtime configuration (`"config.get"`).
    pub async fn get_config(&self) -> Result<RuntimeConfigView> {
        let payload = self.control_ok("config.get", json!({})).await?;
        decode_field("config.get", payload, "config")
    }

    /// Applies a partial hot-reloadable runtime configuration patch (`"config.patch"`).
    pub async fn patch_config(&self, patch: &RuntimeConfigPatch) -> Result<RuntimeConfigView> {
        let req = serde_json::to_value(patch).map_err(|err| {
            GatewayError::Codec(format!("serialize RuntimeConfigPatch failed: {err}"))
        })?;
        let payload = self.control_ok("config.patch", req).await?;
        decode_field("config.patch", payload, "config")
    }

    /// Lists all active static prompt slots (`"slot.list"`).
    pub async fn list_slots(&self) -> Result<Vec<StaticSlot>> {
        let payload = self.control_ok("slot.list", json!({})).await?;
        decode_field("slot.list", payload, "slots")
    }

    /// Creates or updates a static prompt slot (`"slot.put"`), returning total active slot count.
    pub async fn put_slot(&self, slot_id: &str, content: &str) -> Result<usize> {
        let payload = self
            .control_ok(
                "slot.put",
                json!({ "slot_id": slot_id, "content": content }),
            )
            .await?;
        decode_field("slot.put", payload, "slots_count")
    }

    /// Deletes a static prompt slot (`"slot.delete"`), returning `true` when it existed.
    pub async fn delete_slot(&self, slot_id: &str) -> Result<bool> {
        let payload = self
            .control_ok("slot.delete", json!({ "slot_id": slot_id }))
            .await?;
        decode_field("slot.delete", payload, "removed")
    }

    /// Lists configured models exposed by the server's `Oracle` (`"model.list"`).
    pub async fn list_models(&self) -> Result<Vec<ModelSpec>> {
        let payload = self.control_ok("model.list", json!({})).await?;
        decode_field("model.list", payload, "models")
    }

    /// Lists online capabilities and Stage-1 Foreground group claims (`"capability.list"`).
    pub async fn list_capabilities(&self) -> Result<CapabilitySnapshot> {
        let payload = self.control_ok("capability.list", json!({})).await?;
        decode_value("capability.list", payload)
    }

    /// Lists mounted synchronous boundary hooks in deterministic execution order (`"hook.list"`).
    pub async fn list_hooks(&self) -> Result<Vec<HookSummary>> {
        let payload = self.control_ok("hook.list", json!({})).await?;
        decode_field("hook.list", payload, "hooks")
    }

    /// Lists active specialist Bots from the live roster (`"bot.roster"`).
    pub async fn roster_bots(&self) -> Result<Vec<BotSummary>> {
        let payload = self.control_ok("bot.roster", json!({})).await?;
        decode_field("bot.roster", payload, "bots")
    }

    /// Fetches a full specialist [`BotRecord`] by [`BotId`] (`"bot.get"`).
    pub async fn get_bot(&self, bot_id: &BotId) -> Result<Option<BotRecord>> {
        let payload = self
            .control_ok("bot.get", json!({ "bot_id": bot_id }))
            .await?;
        decode_field("bot.get", payload, "bot")
    }

    /// Queries specialist Bots with status filter, keyword search, and keyset pagination (`"bot.query"`).
    pub async fn query_bots(&self, query: &BotQuery) -> Result<BotPage> {
        let req = serde_json::to_value(query)
            .map_err(|err| GatewayError::Codec(format!("serialize BotQuery failed: {err}")))?;
        let payload = self.control_ok("bot.query", req).await?;
        decode_value("bot.query", payload)
    }

    /// Stops an actively running specialist Bot (`"bot.stop"`), returning `true` if a turn was aborted.
    pub async fn stop_bot(&self, bot_id: &BotId) -> Result<bool> {
        let payload = self
            .control_ok("bot.stop", json!({ "bot_id": bot_id }))
            .await?;
        decode_field("bot.stop", payload, "stopped")
    }

    /// Permanently closes a specialist Bot (`"bot.close"`), returning its updated [`BotRecord`].
    pub async fn close_bot(&self, bot_id: &BotId) -> Result<BotRecord> {
        let payload = self
            .control_ok("bot.close", json!({ "bot_id": bot_id }))
            .await?;
        decode_field("bot.close", payload, "bot")
    }

    /// Lists immutable events from `"foreground"`, `"bot:<id>"`, or `"channel:<id>"` (`"event.list"`).
    pub async fn list_events(
        &self,
        timeline: &str,
        since_id: u64,
        limit: Option<usize>,
    ) -> Result<Vec<Event>> {
        let mut req = Map::new();
        req.insert("timeline".to_owned(), json!(timeline));
        req.insert("since_id".to_owned(), json!(since_id));
        if let Some(limit) = limit {
            req.insert("limit".to_owned(), json!(limit));
        }
        let payload = self.control_ok("event.list", Value::Object(req)).await?;
        decode_field("event.list", payload, "events")
    }

    /// Lists non-secret summaries of all active bearer tokens (`"token.list"`).
    pub async fn list_tokens(&self) -> Result<Vec<TokenSummary>> {
        let payload = self.control_ok("token.list", json!({})).await?;
        decode_field("token.list", payload, "tokens")
    }

    /// Revokes a persisted bearer token by ID (`"token.revoke"`), returning `true` when revoked.
    pub async fn revoke_token(&self, id: &str) -> Result<bool> {
        let payload = self.control_ok("token.revoke", json!({ "id": id })).await?;
        decode_field("token.revoke", payload, "revoked")
    }

    /// Queries aggregated token and USD billing usage (`"usage.summary"`).
    pub async fn usage_summary(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        caller_prefix: Option<&str>,
    ) -> Result<UsageSummary> {
        let req = build_usage_request(start_ms, end_ms, caller_prefix, None);
        let payload = self.control_ok("usage.summary", req).await?;
        decode_field("usage.summary", payload, "summary")
    }

    /// Queries individual per-call usage records (`"usage.list"`).
    pub async fn list_usage(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        caller_prefix: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<UsageRecord>> {
        let req = build_usage_request(start_ms, end_ms, caller_prefix, limit);
        let payload = self.control_ok("usage.list", req).await?;
        decode_field("usage.list", payload, "records")
    }

    /// Sweeps expired unpinned ephemeral blobs (`"blob.sweep"`).
    pub async fn sweep_blobs(&self, ttl_ms: Option<i64>) -> Result<BlobSweepReport> {
        let req = ttl_ms.map_or_else(|| json!({}), |ms| json!({ "ttl_ms": ms }));
        let payload = self.control_ok("blob.sweep", req).await?;
        decode_value("blob.sweep", payload)
    }

    /// Invokes a Control Plane RPC and maps `ok == false` payloads to structured [`GatewayError`].
    pub async fn control_ok(&self, op: &str, payload: Value) -> Result<Value> {
        let resp = self.control(op, payload).await?;
        if !resp.ok {
            return Err(control_failure_error(op, &resp.payload));
        }
        Ok(resp.payload)
    }
}

pub(super) fn control_failure_error(op: &str, payload: &Value) -> GatewayError {
    let msg = payload
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("control operation failed");
    match payload.get("code").and_then(Value::as_str) {
        Some("unauthorized") => GatewayError::Unauthorized(msg.to_owned()),
        Some("invalid_argument") => GatewayError::InvalidArgument(msg.to_owned()),
        Some("not_found" | "capability_not_found" | "bot_not_found" | "blob_not_found") => {
            GatewayError::NotFound(msg.to_owned())
        }
        _ => GatewayError::Http {
            status: 400,
            message: format!("{op}: {msg}"),
        },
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

fn decode_value<T: serde::de::DeserializeOwned>(op: &str, value: Value) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode {op} response failed: {err}")))
}

fn decode_field<T: serde::de::DeserializeOwned>(
    op: &str,
    mut payload: Value,
    field: &str,
) -> Result<T> {
    let inner = payload
        .as_object_mut()
        .and_then(|obj| obj.remove(field))
        .ok_or_else(|| GatewayError::Codec(format!("{op} response missing '{field}'")))?;
    decode_value(op, inner)
}
