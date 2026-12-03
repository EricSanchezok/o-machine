// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Administrative Control Plane RPC router (`status`, `metrics.*`, `usage.*`, `trace.*`,
//! `blob.*`, `state.*`, `bot.*`, `event.*`, `capability.*`, `model.*`, and `token.*`).

use proto::event::Priority;
use proto::{BlobId, Value};
use serde_json::json;

use crate::bot::BotPool;
use crate::capability::Caller;
use crate::error::{KernelError, Result};
use crate::gateway::auth::{TokenPolicy, parse_sha256_hex, sha256_digest};
use crate::gateway::session::Gateway;
use crate::store::{BotQuery, Timeline};

pub(super) async fn dispatch_control_op(gw: &Gateway, op: &str, payload: Value) -> Result<Value> {
    match op {
        "status" => Ok(json!({
            "metrics": gw.metrics.snapshot(),
            "active_sources": gw.active_sources().as_ref(),
            "bots": gw.bots.roster_snapshot().as_ref(),
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
            "bot_claims": gw.capabilities.bot_group_claims().as_ref(),
            "models": gw.oracle.models(),
        })),
        "model.list" => Ok(json!({ "models": gw.oracle.models() })),
        "capability.list" => Ok(json!({
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
            "bot_claims": gw.capabilities.bot_group_claims().as_ref(),
        })),
        "metrics.series" => control_metrics_series(gw, &payload).await,
        "usage.list" => control_usage_list(gw, &payload).await,
        "usage.summary" => control_usage_summary(gw, &payload).await,
        "trace.list" => control_trace_list(gw, &payload).await,
        "blob.head" => {
            let id = BlobId::new(required_str(&payload, "id")?)?;
            let meta = gw.blobs.head(&id).await?;
            Ok(json!({ "blob": meta }))
        }
        "blob.sweep" => control_blob_sweep(gw, &payload).await,
        "state.get" => {
            let key = required_str(&payload, "key")?;
            let value = gw.state.get(key).await?;
            Ok(json!({ "key": key, "value": value }))
        }
        "state.set" => {
            let key = required_str(&payload, "key")?;
            let value = payload
                .get("value")
                .cloned()
                .ok_or_else(|| KernelError::InvalidArgument("missing 'value'".to_owned()))?;
            gw.state.set(key, value).await?;
            Ok(json!({ "updated": key }))
        }
        "state.cas" => {
            let key = required_str(&payload, "key")?;
            let expected = payload.get("expected");
            let next = payload
                .get("next")
                .cloned()
                .ok_or_else(|| KernelError::InvalidArgument("missing 'next'".to_owned()))?;
            let applied = gw.state.compare_and_set(key, expected, next).await?;
            Ok(json!({ "key": key, "applied": applied }))
        }
        "state.delete" => {
            let key = required_str(&payload, "key")?;
            gw.state.delete(key).await?;
            Ok(json!({ "deleted": key }))
        }
        "state.scan" => control_state_scan(gw, &payload).await,
        "bot.roster" => Ok(json!({ "bots": gw.bots.roster_snapshot().as_ref() })),
        "bot.get" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            let bot = gw.bots.get(&id).await?;
            Ok(json!({ "bot": bot }))
        }
        "bot.query" => control_bot_query(gw, payload).await,
        "bot.spawn" => control_bot_spawn(gw, &payload).await,
        "bot.talk" => control_bot_talk(gw, &payload).await,
        "bot.stop" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            let stopped = gw.bots.stop(&id).await?;
            Ok(json!({ "bot_id": id, "stopped": stopped }))
        }
        "bot.close" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            let bot = gw.bots.close(&id).await?;
            Ok(json!({ "bot": bot }))
        }
        "bot.events" => control_bot_events(gw, &payload).await,
        "event.list" => control_event_list(gw, &payload).await,
        "token.list" => Ok(json!({ "tokens": gw.tokens.list_metadata() })),
        "token.put" => control_token_put(gw, &payload).await,
        "token.revoke" => {
            let id = required_str(&payload, "id")?;
            let revoked = gw.tokens.revoke_by_id(gw.state.as_ref(), id).await?;
            Ok(json!({ "id": id, "revoked": revoked }))
        }
        other => Err(KernelError::InvalidArgument(format!(
            "unknown control operation '{other}'"
        ))),
    }
}

async fn control_bot_query(gw: &Gateway, mut payload: Value) -> Result<Value> {
    if payload.get("limit").is_none()
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("limit".to_owned(), json!(50));
    }
    let mut query: BotQuery = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid bot.query payload: {e}")))?;
    query.limit = query.limit.clamp(1, 200);
    let page = gw.bots.query(&query).await?;
    Ok(serde_json::to_value(page).unwrap_or_else(|_| json!({})))
}

async fn control_bot_spawn(gw: &Gateway, payload: &Value) -> Result<Value> {
    let name = required_str(payload, "name")?.to_owned();
    let role = required_str(payload, "role")?.to_owned();
    let instructions = payload
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let bot = gw.bots.spawn(name, role, instructions, message).await?;
    Ok(json!({ "bot": bot }))
}

async fn control_bot_talk(gw: &Gateway, payload: &Value) -> Result<Value> {
    let bot_id = BotPool::parse_bot_id(required_str(payload, "bot_id")?)?;
    let message = required_str(payload, "message")?.to_owned();
    let priority = match payload.get("priority") {
        Some(Value::Null) | None => Priority::Normal,
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'priority': {e}")))?,
    };
    gw.bots
        .deliver(&Caller::Foreground, &bot_id, message, priority)
        .await?;
    Ok(json!({ "bot_id": bot_id, "delivered": true }))
}

async fn control_bot_events(gw: &Gateway, payload: &Value) -> Result<Value> {
    let bot_id = BotPool::parse_bot_id(required_str(payload, "bot_id")?)?;
    let since_id = payload.get("since_id").and_then(Value::as_u64).unwrap_or(0);
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(gw.max_sync_batch)
        .clamp(1, gw.max_sync_batch);
    let events = gw
        .events
        .list_since(Timeline::Bot(bot_id.as_str()), since_id, limit)
        .await?;
    Ok(json!({ "bot_id": bot_id, "events": events }))
}

async fn control_event_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let kind = payload
        .get("timeline")
        .and_then(Value::as_str)
        .unwrap_or("foreground");
    let since_id = payload.get("since_id").and_then(Value::as_u64).unwrap_or(0);
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(gw.max_sync_batch)
        .clamp(1, gw.max_sync_batch);

    let events = match kind {
        "foreground" => {
            gw.events
                .list_since(Timeline::Foreground, since_id, limit)
                .await?
        }
        other if other.starts_with("bot:") => {
            gw.events
                .list_since(Timeline::Bot(&other[4..]), since_id, limit)
                .await?
        }
        other if other.starts_with("channel:") => {
            gw.events
                .list_since(Timeline::Channel(&other[8..]), since_id, limit)
                .await?
        }
        other => {
            return Err(KernelError::InvalidArgument(format!(
                "invalid timeline '{other}' (expected 'foreground', 'bot:<id>', or 'channel:<id>')"
            )));
        }
    };
    Ok(json!({ "events": events }))
}

async fn control_blob_sweep(gw: &Gateway, payload: &Value) -> Result<Value> {
    let default_ttl_ms = i64::try_from(gw.ephemeral_blob_ttl.as_millis()).unwrap_or(i64::MAX);
    let ttl_ms = payload
        .get("ttl_ms")
        .and_then(Value::as_i64)
        .unwrap_or(default_ttl_ms)
        .max(0);
    let cutoff_ms = gw.clock.now_ms().saturating_sub(ttl_ms);
    let removed = gw.blobs.sweep_expired(cutoff_ms).await?;
    Ok(json!({ "removed": removed, "cutoff_ms": cutoff_ms }))
}

async fn control_state_scan(gw: &Gateway, payload: &Value) -> Result<Value> {
    let prefix = payload.get("prefix").and_then(Value::as_str).unwrap_or("");
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(100)
        .clamp(1, 1000);
    let entries: Vec<Value> = gw
        .state
        .scan(prefix, limit)
        .await?
        .into_iter()
        .map(|(k, v)| json!({ "key": k, "value": v }))
        .collect();
    Ok(json!({ "entries": entries }))
}

async fn control_metrics_series(gw: &Gateway, payload: &Value) -> Result<Value> {
    let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
    let end_ms = payload
        .get("end_ms")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(288)
        .clamp(1, 10_000);
    let points = gw.telemetry.query_metrics(start_ms, end_ms, limit).await?;
    Ok(json!({ "points": points, "latest": gw.metrics.snapshot() }))
}

async fn control_usage_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
    let end_ms = payload
        .get("end_ms")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    let caller_prefix = payload.get("caller_prefix").and_then(Value::as_str);
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(100)
        .clamp(1, 1_000);
    let records = gw
        .telemetry
        .query_usage(start_ms, end_ms, caller_prefix, limit)
        .await?;
    Ok(json!({ "records": records }))
}

async fn control_usage_summary(gw: &Gateway, payload: &Value) -> Result<Value> {
    let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
    let end_ms = payload
        .get("end_ms")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    let caller_prefix = payload.get("caller_prefix").and_then(Value::as_str);
    let summary = gw
        .telemetry
        .summarize_usage(start_ms, end_ms, caller_prefix)
        .await?;
    Ok(json!({ "summary": summary }))
}

async fn control_trace_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
    let end_ms = payload
        .get("end_ms")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    let kind_prefix = payload.get("kind_prefix").and_then(Value::as_str);
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(100)
        .clamp(1, 1_000);
    let traces = gw
        .telemetry
        .query_traces(start_ms, end_ms, kind_prefix, limit)
        .await?;
    Ok(json!({ "traces": traces }))
}

async fn control_token_put(gw: &Gateway, payload: &Value) -> Result<Value> {
    let id = required_str(payload, "id")?;
    let policy_val = payload
        .get("policy")
        .cloned()
        .ok_or_else(|| KernelError::InvalidArgument("missing 'policy'".to_owned()))?;
    let policy: TokenPolicy = serde_json::from_value(policy_val)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid 'policy': {e}")))?;

    let digest = if let Some(raw_secret) = payload.get("token").and_then(Value::as_str) {
        if raw_secret.is_empty() {
            return Err(KernelError::InvalidArgument(
                "'token' must not be empty".to_owned(),
            ));
        }
        sha256_digest(raw_secret.as_bytes())
    } else if let Some(hex_digest) = payload.get("sha256_hex").and_then(Value::as_str) {
        parse_sha256_hex(hex_digest)?
    } else {
        return Err(KernelError::InvalidArgument(
            "token.put requires either 'token' or 'sha256_hex'".to_owned(),
        ));
    };

    gw.tokens
        .put_persisted(gw.state.as_ref(), id, digest, policy.clone())
        .await?;
    Ok(json!({ "id": id, "policy": policy, "persisted": true }))
}

fn required_str<'a>(payload: &'a Value, field: &str) -> Result<&'a str> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| KernelError::InvalidArgument(format!("missing non-empty string '{field}'")))
}
