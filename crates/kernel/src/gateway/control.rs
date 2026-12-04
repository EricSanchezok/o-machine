// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Administrative Control Plane RPC router (`status`, `config.*`, `slot.*`, `metrics.*`,
//! `usage.*`, `trace.*`, `blob.*`, `state.*`, `bot.*`, `event.*`, `capability.*`, `model.*`,
//! `token.*`, `identity.*`, `pair.*`) plus reserved-safe [`ControlNamespace`] extension dispatch.

use std::time::Duration;

use async_trait::async_trait;
use proto::event::{Part, Priority};
use proto::identity::{CreatePairingRequest, IdentityProfilePatch};
use proto::{BlobId, BotId, SourceId, Value};
use serde_json::json;

use crate::bot::BotPool;
use crate::capability::Caller;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::{TokenPolicy, parse_sha256_hex, sha256_digest};
use crate::gateway::pairing::PairingPolicy;
use crate::gateway::syscall::{
    authorize_control_op, syscall_inference_generate, syscall_secret_op, syscall_timeline_cancel,
    syscall_timeline_submit,
};
use crate::runtime::{RuntimeConfigPatch, StaticSlot};
use crate::store::{BotQuery, Timeline};

/// Maximum ASCII length of a registered [`ControlNamespace`] identifier.
pub const MAX_CONTROL_NAMESPACE_LEN: usize = 30;

/// Built-in kernel Control Plane namespaces that extensions may never register or shadow.
const RESERVED_CONTROL_NAMESPACES: &[&str] = &[
    "status",
    "config",
    "slot",
    "model",
    "capability",
    "hook",
    "timeline",
    "inference",
    "secret",
    "metrics",
    "usage",
    "trace",
    "blob",
    "state",
    "bot",
    "event",
    "token",
    "identity",
    "pair",
    "ext",
];

/// Extension handler mounted under a non-reserved `<namespace>.*` Control Plane prefix.
///
/// Authentication (`planes.control`), request size limits, and structured [`ControlResponse`]
/// error envelopes remain centralized in [`Gateway::handle_control`]. Implementations must never
/// hold strong `Arc<Gateway>` or `Arc<Kernel>` references to preserve runtime `Arc` acyclicity.
///
/// [`ControlResponse`]: proto::wire::ControlResponse
#[async_trait]
pub trait ControlNamespace: Send + Sync {
    /// Executes `action` (the suffix after `<namespace>.`) with JSON `payload`.
    async fn handle(&self, action: &str, payload: Value) -> Result<Value>;
}

/// Returns `true` when `namespace` is `1..=30` lowercase ASCII `[a-z0-9_-]` characters and not a
/// reserved built-in kernel Control Plane namespace.
#[inline]
#[must_use]
pub fn is_valid_control_namespace(namespace: &str) -> bool {
    !namespace.is_empty()
        && namespace.len() <= MAX_CONTROL_NAMESPACE_LEN
        && namespace
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && !RESERVED_CONTROL_NAMESPACES.contains(&namespace)
}

pub(super) async fn dispatch_control_op(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: Value,
) -> Result<Value> {
    authorize_control_op(policy, op, &payload)?;

    match op {
        "status" => Ok(json!({
            "metrics": gw.metrics.snapshot(),
            "active_sources": gw.active_sources().as_ref(),
            "bots": gw.bots.roster_snapshot().as_ref(),
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
            "bot_claims": gw.capabilities.bot_group_claims().as_ref(),
            "models": gw.oracle.models(),
        })),
        "config.get" => Ok(json!({ "config": gw.live_config.view() })),
        "config.patch" => control_config_patch(gw, payload).await,
        "slot.list" => Ok(control_slot_list(gw, policy)),
        "slot.put" => control_slot_put(gw, &payload).await,
        "slot.delete" => control_slot_delete(gw, &payload).await,
        "model.list" => Ok(json!({ "models": gw.oracle.models() })),
        "capability.list" => Ok(json!({
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
            "bot_claims": gw.capabilities.bot_group_claims().as_ref(),
        })),
        "hook.list" => Ok(json!({ "hooks": gw.hooks.list() })),
        "timeline.submit" => syscall_timeline_submit(gw, policy, &payload).await,
        "timeline.cancel" => syscall_timeline_cancel(gw, policy, &payload).await,
        "inference.generate" => syscall_inference_generate(gw, policy, &payload).await,
        "secret.get" | "secret.set" | "secret.delete" | "secret.list_keys" => {
            syscall_secret_op(gw, policy, op, &payload).await
        }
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
        "state.get" | "state.set" | "state.cas" | "state.delete" | "state.scan" => {
            dispatch_state_op(gw, op, &payload).await
        }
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
        "event.list" => control_event_list(gw, &payload).await,
        "token.list" => Ok(json!({ "tokens": gw.tokens.list_summaries() })),
        "token.put" => control_token_put(gw, &payload).await,
        "token.revoke" => {
            let id = required_str(&payload, "id")?;
            let revoked = gw.revoke_token(id).await?;
            Ok(json!({ "id": id, "revoked": revoked }))
        }
        "identity.get"
        | "identity.update_profile"
        | "pair.create"
        | "pair.list"
        | "pair.revoke" => dispatch_identity_or_pair_op(gw, op, payload).await,
        other => {
            if let Some((namespace, action)) = other.split_once('.')
                && !action.is_empty()
                && let Some(handler) = gw.resolve_control_namespace(namespace)
            {
                return handler.handle(action, payload).await;
            }
            Err(KernelError::InvalidArgument(format!(
                "unknown control operation '{other}'"
            )))
        }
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
    let initial_parts = match payload.get("parts") {
        Some(Value::Null) | None => None,
        Some(v) => Some(
            serde_json::from_value::<Vec<Part>>(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?,
        ),
    };
    let bot = gw
        .bots
        .spawn(name, role, instructions, initial_parts)
        .await?;
    Ok(json!({ "bot": bot }))
}

async fn control_bot_talk(gw: &Gateway, payload: &Value) -> Result<Value> {
    let bot_id = BotPool::parse_bot_id(required_str(payload, "bot_id")?)?;
    let parts_val = payload
        .get("parts")
        .cloned()
        .ok_or_else(|| KernelError::InvalidArgument("missing field 'parts'".to_owned()))?;
    let parts: Vec<Part> = serde_json::from_value(parts_val)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?;
    let priority = match payload.get("priority") {
        Some(Value::Null) | None => Priority::Normal,
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'priority': {e}")))?,
    };
    gw.bots
        .talk(&Caller::Foreground, &bot_id, parts, priority)
        .await?;
    Ok(json!({ "bot_id": bot_id, "delivered": true }))
}

async fn control_event_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let kind = payload
        .get("timeline")
        .and_then(Value::as_str)
        .unwrap_or("foreground");
    let since_id = payload.get("since_id").and_then(Value::as_u64).unwrap_or(0);
    let limit = parse_limit(payload, gw.max_sync_batch, gw.max_sync_batch);

    let events = match kind {
        "foreground" => {
            gw.events
                .list_since(Timeline::Foreground, since_id, limit)
                .await?
        }
        other if let Some(raw_id) = other.strip_prefix("bot:") => {
            let bot_id = BotId::new(raw_id)?;
            gw.events
                .list_since(Timeline::Bot(bot_id.as_str()), since_id, limit)
                .await?
        }
        other if let Some(raw_id) = other.strip_prefix("channel:") => {
            let source_id = SourceId::new(raw_id)?;
            gw.events
                .list_since(Timeline::Channel(source_id.as_str()), since_id, limit)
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
    let ttl = gw.live_config.snapshot().ephemeral_blob_ttl;
    let default_ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
    let ttl_ms = payload
        .get("ttl_ms")
        .and_then(Value::as_i64)
        .unwrap_or(default_ttl_ms)
        .max(0);
    let cutoff_ms = gw.clock.now_ms().saturating_sub(ttl_ms);
    let removed = gw.blobs.sweep_expired(cutoff_ms).await?;
    Ok(json!({ "removed": removed, "cutoff_ms": cutoff_ms }))
}

async fn control_config_patch(gw: &Gateway, payload: Value) -> Result<Value> {
    let patch: RuntimeConfigPatch = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid config.patch payload: {e}")))?;
    let updated = gw.apply_runtime_config_patch(patch).await?;
    Ok(json!({ "config": updated }))
}

fn control_slot_list(gw: &Gateway, policy: &TokenPolicy) -> Value {
    let snap = gw.live_config.snapshot();
    if let Some(perms) = &policy.extension {
        let prefix = perms.key_prefix();
        let filtered: Vec<&StaticSlot> = snap
            .static_slots
            .iter()
            .filter(|s| s.slot_id.starts_with(&prefix))
            .collect();
        json!({ "slots": filtered })
    } else {
        json!({ "slots": snap.static_slots.as_ref() })
    }
}

async fn control_slot_put(gw: &Gateway, payload: &Value) -> Result<Value> {
    let slot_id = required_str(payload, "slot_id")?.trim().to_owned();
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| KernelError::InvalidArgument("missing string field 'content'".to_owned()))?
        .to_owned();
    let slots_count = gw
        .put_static_slot(StaticSlot::new(slot_id.clone(), content))
        .await?;
    Ok(json!({ "slot_id": slot_id, "slots_count": slots_count }))
}

async fn control_slot_delete(gw: &Gateway, payload: &Value) -> Result<Value> {
    let slot_id = required_str(payload, "slot_id")?.trim();
    let removed = gw.delete_static_slot(slot_id).await?;
    Ok(json!({ "slot_id": slot_id, "removed": removed }))
}

async fn control_state_scan(gw: &Gateway, payload: &Value) -> Result<Value> {
    let prefix = payload.get("prefix").and_then(Value::as_str).unwrap_or("");
    let limit = parse_limit(payload, 100, 1_000);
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
    let (start_ms, end_ms) = parse_time_window(payload);
    let limit = parse_limit(payload, 288, 10_000);
    let points = gw.telemetry.query_metrics(start_ms, end_ms, limit).await?;
    Ok(json!({ "points": points, "latest": gw.metrics.snapshot() }))
}

async fn control_usage_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let (start_ms, end_ms) = parse_time_window(payload);
    let caller_prefix = payload.get("caller_prefix").and_then(Value::as_str);
    let limit = parse_limit(payload, 100, 1_000);
    let records = gw
        .telemetry
        .query_usage(start_ms, end_ms, caller_prefix, limit)
        .await?;
    Ok(json!({ "records": records }))
}

async fn control_usage_summary(gw: &Gateway, payload: &Value) -> Result<Value> {
    let (start_ms, end_ms) = parse_time_window(payload);
    let caller_prefix = payload.get("caller_prefix").and_then(Value::as_str);
    let summary = gw
        .telemetry
        .summarize_usage(start_ms, end_ms, caller_prefix)
        .await?;
    Ok(json!({ "summary": summary }))
}

async fn control_trace_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let (start_ms, end_ms) = parse_time_window(payload);
    let kind_prefix = payload.get("kind_prefix").and_then(Value::as_str);
    let limit = parse_limit(payload, 100, 1_000);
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
        .put_persisted_token(gw.state.as_ref(), id, digest, policy.clone())
        .await?;
    Ok(json!({ "id": id, "policy": policy, "persisted": true }))
}

async fn dispatch_state_op(gw: &Gateway, op: &str, payload: &Value) -> Result<Value> {
    match op {
        "state.get" => {
            let key = required_str(payload, "key")?;
            let value = gw.state.get(key).await?;
            Ok(json!({ "key": key, "value": value }))
        }
        "state.set" => {
            let key = required_str(payload, "key")?;
            let value = payload
                .get("value")
                .cloned()
                .ok_or_else(|| KernelError::InvalidArgument("missing 'value'".to_owned()))?;
            gw.state.set(key, value).await?;
            Ok(json!({ "updated": key }))
        }
        "state.cas" => {
            let key = required_str(payload, "key")?;
            let expected = payload.get("expected");
            let next = payload
                .get("next")
                .cloned()
                .ok_or_else(|| KernelError::InvalidArgument("missing 'next'".to_owned()))?;
            let applied = gw.state.compare_and_set(key, expected, next).await?;
            Ok(json!({ "key": key, "applied": applied }))
        }
        "state.delete" => {
            let key = required_str(payload, "key")?;
            gw.state.delete(key).await?;
            Ok(json!({ "deleted": key }))
        }
        "state.scan" => control_state_scan(gw, payload).await,
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown state op '{op}'"
        ))),
    }
}

async fn dispatch_identity_or_pair_op(gw: &Gateway, op: &str, payload: Value) -> Result<Value> {
    match op {
        "identity.get" => {
            let snap = gw.identity_snapshot(None)?;
            Ok(serde_json::to_value(snap).unwrap_or_else(|_| json!({})))
        }
        "identity.update_profile" => {
            let patch: IdentityProfilePatch = serde_json::from_value(payload).map_err(|e| {
                KernelError::InvalidArgument(format!(
                    "invalid identity.update_profile payload: {e}"
                ))
            })?;
            let profile = gw.update_identity_profile(patch).await?;
            Ok(json!({ "profile": profile }))
        }
        "pair.create" => control_pair_create(gw, payload).await,
        "pair.list" => Ok(json!({ "tickets": gw.list_pairing_tickets() })),
        "pair.revoke" => {
            let ticket_id = required_str(&payload, "ticket_id")?;
            let revoked = gw.revoke_pairing_ticket(ticket_id).await?;
            Ok(json!({ "ticket_id": ticket_id, "revoked": revoked }))
        }
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown identity/pair op '{op}'"
        ))),
    }
}

async fn control_pair_create(gw: &Gateway, payload: Value) -> Result<Value> {
    let req: CreatePairingRequest = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid pair.create payload: {e}")))?;
    let policy = PairingPolicy {
        source_id: req.source_id,
        planes: req.planes,
    };
    let ttl = req.ttl_secs.map(Duration::from_secs);
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (summary, ticket) = gw
        .create_pairing_ticket(policy, ttl, label, req.endpoints)
        .await?;
    let uri = ticket
        .to_uri()
        .map_err(|e| KernelError::InvalidArgument(format!("encode pairing URI failed: {e}")))?;
    Ok(json!({
        "summary": summary,
        "ticket": ticket,
        "uri": uri,
    }))
}

fn parse_time_window(payload: &Value) -> (i64, i64) {
    let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
    let end_ms = payload
        .get("end_ms")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    (start_ms, end_ms)
}

fn parse_limit(payload: &Value, default: usize, max: usize) -> usize {
    payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
        .clamp(1, max)
}

fn required_str<'a>(payload: &'a Value, field: &str) -> Result<&'a str> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| KernelError::InvalidArgument(format!("missing non-empty string '{field}'")))
}
