// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `timeline.{submit,cancel,context,compact,surface,channels}` and
//! `event.{list,get,search,append}` Control Plane & Syscall handlers with `BeforeInput` /
//! Foreground-upcall re-entrancy guards and source-scoped (`ext:<id>` / `ext:<id>:*`) isolation.

use std::collections::{BTreeMap, HashSet};

use proto::control::{
    ChannelLedgerSummary, EventAppendReceipt, EventAppendRequest, EventGetRequest,
    EventGetResponse, EventSearchPage, EventSearchRequest, TimelineCompactRequest,
};
use proto::event::{EventStream, Part, Priority, Source};
use proto::{BotId, Map, PresentationFormats, SourceId, SyscallScope, Value};
use serde_json::json;

use super::parse_limit;
use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::foreground::{
    ForegroundInspectDeps, compact_foreground_locked, inspect_foreground_context,
    inspect_foreground_surface,
};
use crate::gateway::auth::TokenPolicy;
use crate::gateway::data::RESERVED_SOURCE_LABEL_KEY;
use crate::gateway::{Gateway, authorize_message_parts};
use crate::store::{AppendOutcome, EventSearchFilter, Timeline};

const MAX_EVENT_GET_AROUND: usize = 50;
const MAX_COMPACTION_INSTRUCTIONS_BYTES: usize = 2048;

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    cancel: &CancelToken,
    parent_call_id: Option<&str>,
    op: &str,
    payload: &Value,
    formats: &PresentationFormats,
) -> Result<Value> {
    match op {
        "timeline.submit" => handle_submit(gw, policy, payload).await,
        "timeline.cancel" => handle_cancel(gw, policy, payload).await,
        "timeline.context" => handle_context(gw, policy, payload).await,
        "timeline.compact" => handle_compact(gw, policy, cancel, parent_call_id, payload).await,
        "timeline.surface" => handle_surface(gw, policy, payload).await,
        "timeline.channels" => handle_channels(gw, payload).await,
        "event.list" => handle_event_list(gw, policy, payload, formats).await,
        "event.get" => handle_event_get(gw, policy, payload, formats).await,
        "event.search" => handle_event_search(gw, policy, payload, formats).await,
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

    authorize_message_parts(&parts, policy.allows_presentations())?;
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
    let reply_to = match payload.get("reply_to") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            KernelError::InvalidArgument(
                "invalid 'reply_to': expected positive integer event ID (>= 1)".to_owned(),
            )
        })?),
    };

    let outcome = gw
        .submit_trigger(priority, source, parts, reply_to, idempotency_key)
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
    let turn_id = optional_u64(payload, "turn_id")?;
    if turn_id == Some(0) {
        return Err(KernelError::InvalidArgument(
            "'turn_id' must be >= 1".to_owned(),
        ));
    }
    let abort_foreground_only_if_owned = policy.extension.is_some();
    gw.cancel_source_and_abort_foreground(&source_id, turn_id, abort_foreground_only_if_owned)
        .await;
    let mut receipt = json!({ "source_id": source_id, "cancelled": true });
    if let Some(tid) = turn_id
        && let Some(obj) = receipt.as_object_mut()
    {
        obj.insert("turn_id".to_owned(), json!(tid));
    }
    Ok(receipt)
}

fn foreground_inspect_deps(gw: &Gateway) -> ForegroundInspectDeps<'_> {
    ForegroundInspectDeps {
        live_config: gw.live_config.as_ref(),
        capabilities: gw.capabilities.as_ref(),
        skills: gw.skills.as_ref(),
        hooks: gw.hooks.as_ref(),
        oracle: gw.oracle.as_ref(),
        events: gw.events.as_ref(),
        compactor: gw.foreground_compactor.as_ref(),
    }
}

async fn handle_context(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let kind = payload
        .get("timeline")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("foreground");
    let include_summary = optional_bool(payload, "include_summary")?.unwrap_or(false);
    let stream = parse_timeline_selector(kind)?;
    authorize_timeline_read(gw, policy, kind, Timeline::from(&stream)).await?;

    let snapshot = match stream {
        EventStream::Foreground => {
            inspect_foreground_context(&foreground_inspect_deps(gw), include_summary).await?
        }
        EventStream::Bot(bot_id) => gw.bots.inspect_context(&bot_id, include_summary).await?,
        EventStream::Channel(_) => {
            return Err(KernelError::InvalidArgument(
                "timeline.context only supports 'foreground' or 'bot:<id>' timelines".to_owned(),
            ));
        }
    };
    serde_json::to_value(&snapshot)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize timeline.context: {e}")))
}

async fn handle_compact(
    gw: &Gateway,
    policy: &TokenPolicy,
    cancel: &CancelToken,
    parent_call_id: Option<&str>,
    payload: &Value,
) -> Result<Value> {
    let req: TimelineCompactRequest = serde_json::from_value(payload.clone()).map_err(|e| {
        KernelError::InvalidArgument(format!("invalid timeline.compact payload: {e}"))
    })?;
    if req.keep_recent == Some(0) {
        return Err(KernelError::InvalidArgument(
            "'keep_recent' must be >= 1".to_owned(),
        ));
    }
    let instructions = req
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(inst) = instructions
        && inst.len() > MAX_COMPACTION_INSTRUCTIONS_BYTES
    {
        return Err(KernelError::InvalidArgument(format!(
            "'instructions' exceeds maximum of {MAX_COMPACTION_INSTRUCTIONS_BYTES} bytes"
        )));
    }

    let stream = parse_timeline_selector(req.timeline.trim())?;
    let receipt = match stream {
        EventStream::Foreground => {
            if let Some(perms) = &policy.extension
                && !perms.allows_syscall(SyscallScope::TimelineSubmit)
            {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{}' lacks 'timeline_submit' syscall permission to compact 'foreground'",
                    perms.extension_id
                )));
            }
            check_foreground_mutation_reentrancy(
                gw,
                &policy.source_id,
                parent_call_id,
                "timeline.compact",
            )?;
            compact_foreground_locked(
                &foreground_inspect_deps(gw),
                gw.foreground_tape_lock.as_ref(),
                req.keep_recent,
                instructions,
                cancel,
            )
            .await?
        }
        EventStream::Bot(bot_id) => {
            if let Some(perms) = &policy.extension {
                if !perms.allows_syscall(SyscallScope::BotControl) {
                    return Err(KernelError::Unauthorized(format!(
                        "extension '{}' lacks 'bot_control' syscall permission to compact 'bot:{bot_id}'",
                        perms.extension_id
                    )));
                }
                let owns_bot = gw
                    .bots
                    .get(&bot_id)
                    .await?
                    .is_some_and(|bot| bot.owner.as_ref() == Some(&policy.source_id));
                if !owns_bot {
                    return Err(KernelError::Unauthorized(format!(
                        "extension '{}' may only compact bots it owns",
                        perms.extension_id
                    )));
                }
            }
            gw.bots
                .compact_bot(&bot_id, req.keep_recent, instructions, cancel)
                .await?
        }
        EventStream::Channel(_) => {
            return Err(KernelError::InvalidArgument(
                "timeline.compact only supports 'foreground' or 'bot:<id>' timelines".to_owned(),
            ));
        }
    };
    serde_json::to_value(&receipt)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize timeline.compact: {e}")))
}

async fn handle_surface(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let kind = payload
        .get("timeline")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("foreground");
    let include_prompt = optional_bool(payload, "include_prompt")?.unwrap_or(false);
    let stream = parse_timeline_selector(kind)?;
    authorize_timeline_read(gw, policy, kind, Timeline::from(&stream)).await?;

    let snapshot = match stream {
        EventStream::Foreground => {
            inspect_foreground_surface(&foreground_inspect_deps(gw), include_prompt)
        }
        EventStream::Bot(bot_id) => gw.bots.inspect_surface(&bot_id, include_prompt).await?,
        EventStream::Channel(_) => {
            return Err(KernelError::InvalidArgument(
                "timeline.surface only supports 'foreground' or 'bot:<id>' timelines".to_owned(),
            ));
        }
    };
    serde_json::to_value(&snapshot)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize timeline.surface: {e}")))
}

async fn handle_channels(gw: &Gateway, payload: &Value) -> Result<Value> {
    let limit = parse_limit(payload, 100, 500);
    let persisted = gw.events.list_channels(limit).await?;
    let active_sources = gw.active_sources();
    let online_ids: HashSet<SourceId> = active_sources.iter().map(|s| s.id.clone()).collect();

    let mut by_id: BTreeMap<SourceId, ChannelLedgerSummary> = BTreeMap::new();
    for row in persisted {
        let online = online_ids.contains(&row.source_id);
        by_id.insert(
            row.source_id.clone(),
            ChannelLedgerSummary {
                source_id: row.source_id,
                online,
                last_event_id: Some(row.last_event_id),
                last_event_at_ms: Some(row.last_event_at_ms),
                event_count: row.event_count,
            },
        );
    }
    for src in active_sources.iter() {
        by_id
            .entry(src.id.clone())
            .or_insert_with(|| ChannelLedgerSummary {
                source_id: src.id.clone(),
                online: true,
                last_event_id: None,
                last_event_at_ms: None,
                event_count: 0,
            });
    }

    let mut channels: Vec<ChannelLedgerSummary> = by_id.into_values().collect();
    channels.sort_by(|a, b| {
        b.last_event_id
            .cmp(&a.last_event_id)
            .then_with(|| b.online.cmp(&a.online))
            .then_with(|| a.source_id.cmp(&b.source_id))
    });
    channels.truncate(limit);
    Ok(json!({ "channels": channels }))
}

async fn handle_event_list(
    gw: &Gateway,
    policy: &TokenPolicy,
    payload: &Value,
    formats: &PresentationFormats,
) -> Result<Value> {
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
    let timeline = Timeline::from(&stream);
    authorize_timeline_read(gw, policy, kind, timeline).await?;

    let (mut events, has_more) = if let Some(since) = since_id {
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
    for event in &mut events {
        formats.project_event(event);
    }
    Ok(json!({ "events": events, "has_more": has_more }))
}

async fn handle_event_get(
    gw: &Gateway,
    policy: &TokenPolicy,
    payload: &Value,
    formats: &PresentationFormats,
) -> Result<Value> {
    let req: EventGetRequest = serde_json::from_value(payload.clone())
        .map_err(|e| KernelError::InvalidArgument(format!("invalid event.get payload: {e}")))?;
    if req.event_id == 0 {
        return Err(KernelError::InvalidArgument(
            "'event_id' must be >= 1".to_owned(),
        ));
    }
    if req.around > MAX_EVENT_GET_AROUND {
        return Err(KernelError::InvalidArgument(format!(
            "'around' ({}) must not exceed {MAX_EVENT_GET_AROUND}",
            req.around
        )));
    }

    let kind = req.timeline.trim();
    let stream = parse_timeline_selector(kind)?;
    let timeline = Timeline::from(&stream);
    authorize_timeline_read(gw, policy, kind, timeline).await?;

    let mut event = gw
        .events
        .range(timeline, req.event_id, req.event_id, 1)
        .await?
        .into_iter()
        .next();
    let mut context = if let Some(ref found) = event
        && req.around > 0
    {
        let before = gw
            .events
            .list_before(timeline, Some(req.event_id), req.around)
            .await?;
        let after = gw
            .events
            .list_since(timeline, req.event_id, req.around)
            .await?;
        let mut ctx = Vec::with_capacity(before.len() + 1 + after.len());
        ctx.extend(before);
        ctx.push(found.clone());
        ctx.extend(after);
        ctx
    } else {
        Vec::new()
    };

    for item in event.iter_mut().chain(&mut context) {
        formats.project_event(item);
    }
    let resp = EventGetResponse { event, context };
    serde_json::to_value(&resp)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize event.get: {e}")))
}

async fn handle_event_search(
    gw: &Gateway,
    policy: &TokenPolicy,
    payload: &Value,
    formats: &PresentationFormats,
) -> Result<Value> {
    let req: EventSearchRequest = serde_json::from_value(payload.clone())
        .map_err(|e| KernelError::InvalidArgument(format!("invalid event.search payload: {e}")))?;
    if let (Some(since), Some(until)) = (req.since_ms, req.until_ms)
        && since > until
    {
        return Err(KernelError::InvalidArgument(format!(
            "'since_ms' ({since}) must not exceed 'until_ms' ({until})"
        )));
    }
    let mut normalized_kinds = Vec::with_capacity(req.kinds.len());
    for raw_kind in &req.kinds {
        let lower = raw_kind.trim().to_ascii_lowercase();
        if !matches!(lower.as_str(), "user" | "assistant" | "capability_result") {
            return Err(KernelError::InvalidArgument(format!(
                "invalid event kind '{raw_kind}' (expected 'user', 'assistant', or 'capability_result')"
            )));
        }
        normalized_kinds.push(lower);
    }

    let kind = req.timeline.trim();
    let stream = parse_timeline_selector(kind)?;
    let timeline = Timeline::from(&stream);
    authorize_timeline_read(gw, policy, kind, timeline).await?;

    let limit = req.limit.unwrap_or(50).clamp(1, 200);
    let filter = EventSearchFilter {
        query: req
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        kinds: normalized_kinds,
        since_ms: req.since_ms,
        until_ms: req.until_ms,
        before_id: req.before_id,
        limit: limit.saturating_add(1),
    };

    let mut rows = gw.events.search(timeline, &filter).await?;
    let has_more = rows.len() > limit;
    if has_more {
        let excess = rows.len() - limit;
        rows.drain(..excess);
    }
    for event in &mut rows {
        formats.project_event(event);
    }
    let page = EventSearchPage {
        events: rows,
        has_more,
    };
    serde_json::to_value(&page)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize event.search: {e}")))
}

async fn authorize_timeline_read(
    gw: &Gateway,
    policy: &TokenPolicy,
    raw_timeline: &str,
    timeline: Timeline<'_>,
) -> Result<()> {
    let Some(perms) = &policy.extension else {
        return Ok(());
    };
    if perms.allows_syscall(SyscallScope::TimelineRead) {
        return Ok(());
    }
    let Timeline::Bot(raw_bot_id) = timeline else {
        return Err(KernelError::Unauthorized(format!(
            "extension '{}' requires syscall scope 'timeline_read' to read timeline '{raw_timeline}'",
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
    Ok(())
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

    authorize_message_parts(&req.parts, policy.allows_presentations())?;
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
            check_foreground_mutation_reentrancy(
                gw,
                &policy.source_id,
                parent_call_id,
                "event.append",
            )?;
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

fn check_foreground_mutation_reentrancy(
    gw: &Gateway,
    caller_source: &SourceId,
    parent_call_id: Option<&str>,
    op: &str,
) -> Result<()> {
    if gw.is_source_in_foreground_upcall(caller_source) {
        return Err(KernelError::InvalidArgument(format!(
            "re-entrant {op} onto 'foreground' from '{caller_source}' while executing an active Foreground hook or capability is forbidden"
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
            "re-entrant {op} onto 'foreground' via parent_call_id '{pid}' while an ancestor is executing an active Foreground hook or capability is forbidden"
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

fn optional_bool(payload: &Value, field: &str) -> Result<Option<bool>> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| KernelError::InvalidArgument(format!("invalid boolean '{field}'"))),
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
