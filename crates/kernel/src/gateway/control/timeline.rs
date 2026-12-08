// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `timeline.{submit,cancel}` and `event.{list,append}` Control Plane & Syscall handlers with
//! `BeforeInput` / Foreground-upcall re-entrancy guards and source-scoped (`ext:<id>` / `ext:<id>:*`) isolation.

use proto::control::{EventAppendReceipt, EventAppendRequest};
use proto::event::{EventStream, Part, Priority, Source};
use proto::{BotId, Map, SourceId, SyscallScope, Value};
use serde_json::json;

use super::parse_limit;
use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::gateway::data::RESERVED_SOURCE_LABEL_KEY;
use crate::store::{AppendOutcome, Timeline};

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    cancel: &CancelToken,
    parent_call_id: Option<&str>,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    match op {
        "timeline.submit" => handle_submit(gw, policy, payload).await,
        "timeline.cancel" => handle_cancel(gw, policy, payload).await,
        "event.list" => handle_event_list(gw, policy, payload).await,
        "event.append" => handle_event_append(gw, policy, cancel, parent_call_id, payload).await,
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown timeline op '{op}'"
        ))),
    }
}

async fn handle_submit(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let source_id = resolve_authoritative_source_id(policy, payload)?;

    // C4 re-entrancy guard: reject extensions submitting back into `timeline.submit` (even on a
    // sub-channel `ext:<id>:*`) while their own `BeforeInput` hook is still executing.
    if policy.extension.is_some() && gw.is_source_in_before_input(&policy.source_id) {
        return Err(KernelError::InvalidArgument(format!(
            "re-entrant timeline.submit from '{}' while its BeforeInput hook is active is forbidden",
            policy.source_id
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

async fn handle_event_list(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let kind = payload
        .get("timeline")
        .and_then(Value::as_str)
        .unwrap_or("foreground");
    let since_id = optional_u64(payload, "since_id")?;
    let before_id = optional_u64(payload, "before_id")?;
    if since_id.is_some() && before_id.is_some() {
        return Err(KernelError::InvalidArgument(
            "cannot specify both 'since_id' and 'before_id'".to_owned(),
        ));
    }
    let limit = parse_limit(payload, gw.max_sync_batch, gw.max_sync_batch);
    let fetch_limit = limit.saturating_add(1);

    let stream = parse_timeline_selector(kind)?;
    let timeline = match &stream {
        EventStream::Foreground => Timeline::Foreground,
        EventStream::Bot(bot_id) => Timeline::Bot(bot_id.as_str()),
        EventStream::Channel(source_id) => Timeline::Channel(source_id.as_str()),
    };

    if let Some(perms) = &policy.extension
        && !perms.allows_syscall(SyscallScope::TimelineRead)
    {
        let Timeline::Bot(raw_bot_id) = timeline else {
            return Err(KernelError::Unauthorized(format!(
                "extension '{}' requires syscall scope 'timeline_read' to read timeline '{kind}'",
                perms.extension_id
            )));
        };
        let target_id = BotId::new(raw_bot_id)?;
        let owns_bot = gw
            .bots
            .get(&target_id)
            .await?
            .is_some_and(|bot| bot.owner.as_ref() == Some(&policy.source_id));
        if !owns_bot {
            return Err(KernelError::Unauthorized(format!(
                "extension '{}' may only read timelines of bots it owns without 'timeline_read'",
                perms.extension_id
            )));
        }
    }

    let (events, has_more) = if let Some(since) = since_id {
        let mut rows = gw.events.list_since(timeline, since, fetch_limit).await?;
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        (rows, has_more)
    } else {
        let mut rows = gw
            .events
            .list_before(timeline, before_id, fetch_limit)
            .await?;
        let has_more = rows.len() > limit;
        if has_more {
            let excess = rows.len() - limit;
            rows.drain(..excess);
        }
        (rows, has_more)
    };
    Ok(json!({ "events": events, "has_more": has_more }))
}

async fn handle_event_append(
    gw: &Gateway,
    policy: &TokenPolicy,
    cancel: &CancelToken,
    parent_call_id: Option<&str>,
    payload: &Value,
) -> Result<Value> {
    let mut req: EventAppendRequest = serde_json::from_value(payload.clone())
        .map_err(|e| KernelError::InvalidArgument(format!("invalid event.append payload: {e}")))?;

    let stream = parse_timeline_selector(req.timeline.trim())?;
    let (canonical_timeline, source_id) = match &stream {
        EventStream::Channel(channel_id) => {
            if let Some(explicit) = &req.source_id
                && explicit != channel_id
            {
                return Err(KernelError::InvalidArgument(format!(
                    "timeline 'channel:{channel_id}' conflicts with source_id '{explicit}'"
                )));
            }
            if let Some(perms) = &policy.extension
                && !perms.extension_id.owns_source_id(channel_id)
            {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{}' may only append to 'channel:{}' or 'channel:{}:*' (got 'channel:{channel_id}')",
                    perms.extension_id, policy.source_id, policy.source_id
                )));
            }
            (format!("channel:{channel_id}"), channel_id.clone())
        }
        EventStream::Foreground => {
            check_foreground_append_reentrancy(gw, &policy.source_id, parent_call_id)?;
            let sid = resolve_authoritative_source_id_opt(policy, req.source_id.as_ref())?;
            ("foreground".to_owned(), sid)
        }
        EventStream::Bot(bot_id) => {
            return Err(KernelError::InvalidArgument(format!(
                "event.append does not target private bot timeline 'bot:{bot_id}' (use 'bot.talk' to message a Bot)"
            )));
        }
    };

    let kind = req
        .source_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("system")
        .to_owned();
    let mut meta = std::mem::take(&mut req.meta);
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

    let outcome = gw.append_event(stream, req, source, cancel).await?;
    let (created, event) = match outcome {
        AppendOutcome::Created(ev) => (true, ev),
        AppendOutcome::Duplicate(ev) => (false, ev),
    };
    let receipt = EventAppendReceipt {
        event_id: event.id,
        timeline: canonical_timeline,
        source_id,
        created,
    };
    serde_json::to_value(receipt)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize EventAppendReceipt: {e}")))
}

fn parse_timeline_selector(raw: &str) -> Result<EventStream> {
    match raw {
        "foreground" => Ok(EventStream::Foreground),
        other if let Some(raw_id) = other.strip_prefix("bot:") => {
            Ok(EventStream::Bot(BotId::new(raw_id)?))
        }
        other if let Some(raw_id) = other.strip_prefix("channel:") => {
            Ok(EventStream::Channel(SourceId::new(raw_id)?))
        }
        other => Err(KernelError::InvalidArgument(format!(
            "invalid timeline '{other}' (expected 'foreground', 'bot:<id>', or 'channel:<id>')"
        ))),
    }
}

fn check_foreground_append_reentrancy(
    gw: &Gateway,
    caller_source: &SourceId,
    parent_call_id: Option<&str>,
) -> Result<()> {
    if gw.is_source_in_foreground_upcall(caller_source) {
        return Err(KernelError::InvalidArgument(format!(
            "re-entrant event.append onto 'foreground' from '{caller_source}' while executing an active Foreground hook or capability is forbidden"
        )));
    }
    if let Some(pid) = parent_call_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(frame) = gw.lookup_active_control_frame(pid)
        && frame
            .chain
            .iter()
            .any(|src| gw.is_source_in_foreground_upcall(src))
    {
        return Err(KernelError::InvalidArgument(format!(
            "re-entrant event.append onto 'foreground' via parent_call_id '{pid}' while an ancestor is executing an active Foreground hook or capability is forbidden"
        )));
    }
    Ok(())
}

fn resolve_authoritative_source_id_opt(
    policy: &TokenPolicy,
    requested: Option<&SourceId>,
) -> Result<SourceId> {
    if let Some(perms) = &policy.extension {
        if let Some(candidate) = requested {
            if !perms.extension_id.owns_source_id(candidate) {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{}' may only address '{}' or '{}:*' sub-channels (got '{candidate}')",
                    perms.extension_id, policy.source_id, policy.source_id
                )));
            }
            return Ok(candidate.clone());
        }
        return Ok(policy.source_id.clone());
    }
    Ok(requested
        .cloned()
        .unwrap_or_else(|| policy.source_id.clone()))
}

fn optional_u64(payload: &Value, field: &str) -> Result<Option<u64>> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| KernelError::InvalidArgument(format!("invalid integer '{field}'"))),
    }
}

fn resolve_authoritative_source_id(policy: &TokenPolicy, payload: &Value) -> Result<SourceId> {
    if let Some(perms) = &policy.extension {
        if let Some(req_src) = payload.get("source_id").and_then(Value::as_str) {
            let candidate = SourceId::new(req_src)?;
            if !perms.extension_id.owns_source_id(&candidate) {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{}' may only address '{}' or '{}:*' sub-channels (got '{req_src}')",
                    perms.extension_id, policy.source_id, policy.source_id
                )));
            }
            return Ok(candidate);
        }
        return Ok(policy.source_id.clone());
    }
    match payload.get("source_id").and_then(Value::as_str) {
        Some(raw) => Ok(SourceId::new(raw)?),
        None => Ok(policy.source_id.clone()),
    }
}
