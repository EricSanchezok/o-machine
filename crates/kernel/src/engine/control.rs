// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Administrative Control Plane RPC router (`status`, `metrics.*`, `usage.*`, `trace.*`,
//! `blob.*`, `state.*`, `job.*`, `capability.*`, and hot-reloadable `token.*`).

use proto::event::Source;
use proto::{BlobId, JobId, SourceId, Value};
use serde_json::json;

use crate::engine::auth::{TokenPolicy, parse_sha256_hex, sha256_digest};
use crate::engine::gateway::Gateway;
use crate::error::{KernelError, Result};
use crate::store::Timeline;
use crate::worker::JobKind;

pub(super) async fn dispatch_control_op(gw: &Gateway, op: &str, payload: Value) -> Result<Value> {
    match op {
        "status" => Ok(json!({
            "metrics": gw.metrics.snapshot(),
            "active_sources": gw.active_sources().as_ref(),
            "active_jobs": gw.workers.active_jobs().as_ref(),
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
            "models": gw.oracle.models(),
        })),
        "capability.list" => Ok(json!({
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
        })),
        "metrics.series" => control_metrics_series(gw, &payload).await,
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
        "job.list" => Ok(json!({ "jobs": gw.workers.active_jobs().as_ref() })),
        "job.dispatch" => control_job_dispatch(gw, payload).await,
        "job.steer" => {
            let job_id = JobId::new(required_str(&payload, "job_id")?)?;
            let instruction = required_str(&payload, "instruction")?.to_owned();
            gw.workers.steer(&job_id, instruction)?;
            Ok(json!({ "job_id": job_id, "status": "steered" }))
        }
        "job.cancel" => {
            let job_id = JobId::new(required_str(&payload, "job_id")?)?;
            gw.workers.cancel(&job_id)?;
            Ok(json!({ "job_id": job_id, "status": "cancelling" }))
        }
        "job.events" => control_job_events(gw, &payload).await,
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

async fn control_job_events(gw: &Gateway, payload: &Value) -> Result<Value> {
    let job_id = required_str(payload, "job_id")?;
    let since_id = payload.get("since_id").and_then(Value::as_u64).unwrap_or(0);
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(gw.max_sync_batch)
        .clamp(1, gw.max_sync_batch);
    let events = gw
        .events
        .list_since(Timeline::Job(job_id), since_id, limit)
        .await?;
    Ok(json!({ "job_id": job_id, "events": events }))
}

async fn control_job_dispatch(gw: &Gateway, payload: Value) -> Result<Value> {
    let kind_val = payload
        .get("kind")
        .cloned()
        .ok_or_else(|| KernelError::InvalidArgument("missing 'kind'".to_owned()))?;
    let kind: JobKind = serde_json::from_value(kind_val)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid 'kind': {e}")))?;

    let source = match payload.get("source") {
        Some(Value::Null) | None => None,
        Some(v) => Some(
            serde_json::from_value::<Source>(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'source': {e}")))?,
        ),
    };
    let target = match payload.get("target") {
        Some(Value::Null) | None => None,
        Some(Value::String(s)) => Some(SourceId::new(s)?),
        _ => {
            return Err(KernelError::InvalidArgument(
                "'target' must be a string".to_owned(),
            ));
        }
    };

    let job = gw.workers.dispatch(kind, source, target).await?;
    Ok(json!({ "job": job }))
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
