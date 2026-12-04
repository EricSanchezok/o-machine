// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `timeline.{submit,cancel}` and `event.list` Control Plane & Syscall handlers with
//! `BeforeInput` re-entrancy guards, extension priority caps, and source-scoped cancellation.

use proto::event::{Part, Priority, Source};
use proto::{BotId, Map, SourceId, Value};
use serde_json::json;

use super::parse_limit;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::gateway::data::RESERVED_SOURCE_LABEL_KEY;
use crate::store::{AppendOutcome, Timeline};

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    match op {
        "timeline.submit" => handle_submit(gw, policy, payload).await,
        "timeline.cancel" => handle_cancel(gw, policy, payload).await,
        "event.list" => handle_event_list(gw, payload).await,
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown timeline op '{op}'"
        ))),
    }
}

async fn handle_submit(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let source_id = resolve_authoritative_source_id(policy, payload)?;

    // C4 re-entrancy guard: reject extensions submitting back into `timeline.submit` while their
    // own `BeforeInput` hook is still executing (prevents unbounded recursive deadlock).
    if policy.extension.is_some() && gw.is_source_in_before_input(&source_id) {
        return Err(KernelError::InvalidArgument(format!(
            "re-entrant timeline.submit from '{source_id}' while its BeforeInput hook is active is forbidden"
        )));
    }

    let parts_val = payload
        .get("parts")
        .cloned()
        .ok_or_else(|| KernelError::InvalidArgument("missing array field 'parts'".to_owned()))?;
    let parts: Vec<Part> = serde_json::from_value(parts_val)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?;

    let priority = match payload.get("priority") {
        Some(v) => serde_json::from_value::<Priority>(v.clone())
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'priority': {e}")))?,
        None => Priority::High,
    };
    if policy.extension.is_some() && priority == Priority::Urgent {
        return Err(KernelError::Unauthorized(
            "extension tokens may not submit Priority::Urgent events (use low, normal, or high)"
                .to_owned(),
        ));
    }

    let kind = payload
        .get("source_kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("system")
        .to_owned();

    let mut meta = match payload.get("meta") {
        Some(v) => serde_json::from_value::<Map<String, Value>>(v.clone())
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'meta': {e}")))?,
        None => Map::new(),
    };
    meta.remove(RESERVED_SOURCE_LABEL_KEY);
    if let Some(label) = &policy.label {
        meta.insert(
            RESERVED_SOURCE_LABEL_KEY.to_owned(),
            Value::String(label.clone()),
        );
    }

    let source = Source {
        id: source_id.clone(),
        kind,
        meta,
    };
    let idempotency_key = payload
        .get("idempotency_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let outcome = gw
        .submit_trigger(priority, source, parts, idempotency_key)
        .await?;
    let (created, event) = match outcome {
        AppendOutcome::Created(ev) => (true, ev),
        AppendOutcome::Duplicate(ev) => (false, ev),
    };
    Ok(json!({
        "event_id": event.id,
        "source_id": source_id,
        "created": created,
    }))
}

async fn handle_cancel(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let source_id = resolve_authoritative_source_id(policy, payload)?;
    let abort_foreground_only_if_owned = policy.extension.is_some();
    gw.cancel_source_and_abort_foreground(&source_id, abort_foreground_only_if_owned)
        .await;
    Ok(json!({ "source_id": source_id, "cancelled": true }))
}

async fn handle_event_list(gw: &Gateway, payload: &Value) -> Result<Value> {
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

fn resolve_authoritative_source_id(policy: &TokenPolicy, payload: &Value) -> Result<SourceId> {
    if policy.extension.is_some() {
        if let Some(req_src) = payload.get("source_id").and_then(Value::as_str)
            && req_src != policy.source_id.as_str()
        {
            return Err(KernelError::Unauthorized(format!(
                "extension token bound to '{}' cannot spoof source_id '{req_src}'",
                policy.source_id
            )));
        }
        return Ok(policy.source_id.clone());
    }
    match payload.get("source_id").and_then(Value::as_str) {
        Some(raw) => Ok(SourceId::new(raw)?),
        None => Ok(policy.source_id.clone()),
    }
}
