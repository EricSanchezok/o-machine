// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runtime status, hot configuration, capability/hook/model introspection, telemetry queries, and
//! blob inspection/GC Control Plane RPC handlers.

use std::sync::Arc;

use proto::control::{
    BlobPresignRequest, BotCapabilityInvokeRequest, BotCapabilityListResponse, ControlListRequest,
};
use proto::{BlobId, BotId, Value};
use serde_json::json;

use super::{parse_limit, parse_time_window, required_str, run_with_linked_cancel};
use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::{BatchDeps, Caller, execute_bot_capability};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::AuthenticatedToken;
use crate::runtime::RuntimeConfigPatch;
use crate::store::{BotRecord, BotStatus};

pub(super) async fn dispatch(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    cancel: &CancelToken,
    op: &str,
    payload: Value,
) -> Result<Value> {
    match op {
        "status" => Ok(json!({
            "metrics": gw.metrics.snapshot(),
            "version": env!("CARGO_PKG_VERSION"),
            "platform": proto::current_platform_target(),
            "active_sources": gw.active_sources().as_ref(),
            "bots": gw.bots.roster_snapshot().as_ref(),
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
            "bot_claims": gw.capabilities.bot_group_claims().as_ref(),
            "models": gw.oracle.models(),
            "route_aliases": gw.oracle.route_aliases(),
            "control_services": gw.list_control_services(),
        })),
        "config.get" => Ok(json!({ "config": gw.live_config.view() })),
        "config.patch" => handle_config_patch(gw, payload).await,
        "model.list" => Ok(json!({
            "models": gw.oracle.models(),
            "route_aliases": gw.oracle.route_aliases(),
        })),
        "capability.list" => Ok(json!({
            "capabilities": gw.capabilities.online_capabilities().as_ref(),
            "bot_claims": gw.capabilities.bot_group_claims().as_ref(),
            "groups": gw.capabilities.online_groups().as_ref(),
        })),
        "capability.bot_list" => handle_capability_bot_list(gw, caller, &payload).await,
        "capability.bot_invoke" => handle_capability_bot_invoke(gw, caller, cancel, payload).await,
        "control.list" => handle_control_list(gw, payload),
        "hook.list" => Ok(json!({ "hooks": gw.hooks.list() })),
        "metrics.series" => handle_metrics_series(gw, &payload).await,
        "usage.list" => handle_usage_list(gw, &payload).await,
        "usage.summary" => handle_usage_summary(gw, &payload).await,
        "trace.list" => handle_trace_list(gw, &payload).await,
        "blob.head" => {
            let id = BlobId::new(required_str(&payload, "id")?)?;
            let meta = gw.blobs.head(&id).await?;
            Ok(json!({ "blob": meta }))
        }
        "blob.presign" => handle_blob_presign(gw, caller, payload).await,
        "blob.sweep" => handle_blob_sweep(gw, &payload).await,
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown runtime op '{op}'"
        ))),
    }
}

fn handle_control_list(gw: &Gateway, payload: Value) -> Result<Value> {
    let req: ControlListRequest = if payload.is_null() {
        ControlListRequest::default()
    } else {
        serde_json::from_value(payload).map_err(|e| {
            KernelError::InvalidArgument(format!("invalid control.list payload: {e}"))
        })?
    };
    let services = gw.list_control_services_filtered(req.scope, req.namespace.as_deref());
    Ok(json!({ "services": services }))
}

async fn handle_blob_presign(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    payload: Value,
) -> Result<Value> {
    let req: BlobPresignRequest = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid blob.presign payload: {e}")))?;
    let receipt = gw.presign_blob_ticket(caller, &req).await?;
    serde_json::to_value(&receipt)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize blob.presign failed: {e}")))
}

async fn handle_config_patch(gw: &Gateway, payload: Value) -> Result<Value> {
    let patch: RuntimeConfigPatch = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid config.patch payload: {e}")))?;
    let updated = gw.apply_runtime_config_patch(patch).await?;
    Ok(json!({ "config": updated }))
}

async fn handle_metrics_series(gw: &Gateway, payload: &Value) -> Result<Value> {
    let (start_ms, end_ms) = parse_time_window(payload);
    let limit = parse_limit(payload, 288, 10_000);
    let points = gw.telemetry.query_metrics(start_ms, end_ms, limit).await?;
    Ok(json!({ "points": points, "latest": gw.metrics.snapshot() }))
}

async fn handle_usage_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let (start_ms, end_ms) = parse_time_window(payload);
    let caller_prefix = payload.get("caller_prefix").and_then(Value::as_str);
    let limit = parse_limit(payload, 100, 1_000);
    let records = gw
        .telemetry
        .query_usage(start_ms, end_ms, caller_prefix, limit)
        .await?;
    Ok(json!({ "records": records }))
}

async fn handle_usage_summary(gw: &Gateway, payload: &Value) -> Result<Value> {
    let (start_ms, end_ms) = parse_time_window(payload);
    let caller_prefix = payload.get("caller_prefix").and_then(Value::as_str);
    let summary = gw
        .telemetry
        .summarize_usage(start_ms, end_ms, caller_prefix)
        .await?;
    Ok(json!({ "summary": summary }))
}

async fn handle_trace_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let (start_ms, end_ms) = parse_time_window(payload);
    let kind_prefix = payload.get("kind_prefix").and_then(Value::as_str);
    let limit = parse_limit(payload, 100, 1_000);
    let traces = gw
        .telemetry
        .query_traces(start_ms, end_ms, kind_prefix, limit)
        .await?;
    Ok(json!({ "traces": traces }))
}

async fn handle_blob_sweep(gw: &Gateway, payload: &Value) -> Result<Value> {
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

async fn resolve_mounted_bot_for_capability_invoke(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    bot_id: &BotId,
) -> Result<BotRecord> {
    let record = gw
        .bots
        .get(bot_id)
        .await?
        .ok_or_else(|| KernelError::BotNotFound(bot_id.clone()))?;
    if record.status == BotStatus::Closed {
        return Err(KernelError::BotClosed(record.id));
    }
    if record.status == BotStatus::Cancelled {
        return Err(KernelError::Cancelled);
    }
    if let Some(perms) = &caller.policy.extension
        && !gw
            .capabilities
            .bot_mounts_extension(&record.policy, &caller.policy.source_id)
    {
        return Err(KernelError::Unauthorized(format!(
            "extension '{}' is not mounted on bot '{}'",
            perms.extension_id, record.id
        )));
    }
    Ok(record)
}

async fn handle_capability_bot_list(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    payload: &Value,
) -> Result<Value> {
    let bot_id = BotPool::parse_bot_id(required_str(payload, "bot_id")?)?;
    let record = resolve_mounted_bot_for_capability_invoke(gw, caller, &bot_id).await?;
    let caller_source = caller
        .policy
        .extension
        .as_ref()
        .map(|_| &caller.policy.source_id);
    let capabilities = gw
        .capabilities
        .bot_callable_capabilities_for(&record.policy, caller_source);
    let response = BotCapabilityListResponse {
        bot_id: record.id,
        capabilities,
    };
    serde_json::to_value(&response)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize capability.bot_list: {e}")))
}

async fn handle_capability_bot_invoke(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    cancel: &CancelToken,
    mut payload: Value,
) -> Result<Value> {
    if let Some(raw_id) = payload
        .get("bot_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        && let Some(obj) = payload.as_object_mut()
    {
        let canonical = BotPool::parse_bot_id(&raw_id)?;
        obj.insert("bot_id".to_owned(), Value::String(canonical.to_string()));
    }
    let req: BotCapabilityInvokeRequest = serde_json::from_value(payload).map_err(|e| {
        KernelError::InvalidArgument(format!("invalid capability.bot_invoke payload: {e}"))
    })?;
    let record = resolve_mounted_bot_for_capability_invoke(gw, caller, &req.bot_id).await?;

    let effective_cancel = cancel.child();
    let session_revoked = if caller.policy.extension.is_some() {
        let Some(token) = gw.extension_session_revoked(&caller.policy.source_id) else {
            effective_cancel.cancel();
            return Err(KernelError::Cancelled);
        };
        Some(token)
    } else {
        None
    };
    if caller.revoked.is_cancelled()
        || session_revoked
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
    {
        effective_cancel.cancel();
        return Err(KernelError::Cancelled);
    }

    let bot_call_guard = gw.bots.register_external_call(&record.id).await?;
    let caller_source = caller
        .policy
        .extension
        .as_ref()
        .map(|_| &caller.policy.source_id);

    let cfg = gw.live_config.snapshot();
    let shared_labels = Arc::new(record.labels);
    let bot_caller = Caller::Bot {
        id: record.id,
        name: record.name,
        hop: 0,
    };
    let deps = BatchDeps {
        registry: &gw.capabilities,
        hooks: &gw.hooks,
        blobs: &gw.blobs,
        telemetry: &gw.telemetry,
        clock: &gw.clock,
        metrics: &gw.metrics,
        bot_policy: Some(&record.policy),
        bot_labels: Some(&shared_labels),
        idle_timeout: cfg.capability_idle_timeout,
        max_inline_bytes: cfg.max_inline_result_bytes,
    };

    let response = run_with_linked_cancel(
        &effective_cancel,
        &caller.revoked,
        session_revoked.as_ref(),
        Some(bot_call_guard.cancel_token()),
        execute_bot_capability(
            deps,
            &req.capability,
            req.args,
            &bot_caller,
            caller_source,
            &effective_cancel,
        ),
    )
    .await;
    drop(bot_call_guard);
    serde_json::to_value(&response)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize capability.bot_invoke: {e}")))
}
