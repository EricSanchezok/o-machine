// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `bot.{roster,get,query,spawn,patch,talk,stop,close}` Control Plane RPC handlers.

use proto::event::{Part, Priority, Source};
use proto::{BotId, SyscallScope, Value};
use serde_json::json;

use super::required_str;
use crate::bot::{BotPool, BotSender};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::gateway::data::RESERVED_SOURCE_LABEL_KEY;
use crate::store::{BotPatch, BotPolicy, BotQuery};

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: Value,
) -> Result<Value> {
    match op {
        "bot.roster" => Ok(handle_roster(gw, policy)),
        "bot.get" => handle_get(gw, policy, &payload).await,
        "bot.query" => handle_query(gw, policy, payload).await,
        "bot.spawn" => handle_spawn(gw, policy, &payload).await,
        "bot.patch" => handle_patch(gw, policy, payload).await,
        "bot.talk" => handle_talk(gw, policy, &payload).await,
        "bot.stop" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            ensure_extension_owns_bot(gw, policy, &id).await?;
            let stopped = gw.bots.stop(&id).await?;
            Ok(json!({ "bot_id": id, "stopped": stopped }))
        }
        "bot.close" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            ensure_extension_owns_bot(gw, policy, &id).await?;
            let bot = gw.bots.close(&id).await?;
            Ok(json!({ "bot": bot }))
        }
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown bot op '{op}'"
        ))),
    }
}

fn has_global_bot_read(policy: &TokenPolicy) -> bool {
    policy
        .extension
        .as_ref()
        .is_none_or(|perms| perms.allows_syscall(SyscallScope::TimelineRead))
}

async fn ensure_extension_owns_bot(gw: &Gateway, policy: &TokenPolicy, id: &BotId) -> Result<()> {
    let Some(perms) = &policy.extension else {
        return Ok(());
    };
    if let Some(bot) = gw.bots.get(id).await?
        && bot.owner.as_ref() != Some(&policy.source_id)
    {
        return Err(KernelError::Unauthorized(format!(
            "extension '{}' does not own bot '{id}'",
            perms.extension_id
        )));
    }
    Ok(())
}

fn handle_roster(gw: &Gateway, policy: &TokenPolicy) -> Value {
    let roster = gw.bots.roster_snapshot();
    if has_global_bot_read(policy) {
        json!({ "bots": roster.as_ref() })
    } else {
        let owned: Vec<_> = roster
            .iter()
            .filter(|b| b.owner.as_ref() == Some(&policy.source_id))
            .cloned()
            .collect();
        json!({ "bots": owned })
    }
}

async fn handle_get(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let id = BotPool::parse_bot_id(required_str(payload, "bot_id")?)?;
    let bot = gw.bots.get(&id).await?;
    if !has_global_bot_read(policy)
        && let Some(ref record) = bot
        && record.owner.as_ref() != Some(&policy.source_id)
    {
        let ext_id = policy
            .extension
            .as_ref()
            .map_or("unknown", |p| p.extension_id.as_str());
        return Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' does not own bot '{id}'"
        )));
    }
    Ok(json!({ "bot": bot }))
}

async fn handle_query(gw: &Gateway, policy: &TokenPolicy, mut payload: Value) -> Result<Value> {
    if payload.get("limit").is_none()
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("limit".to_owned(), json!(50));
    }
    let mut query: BotQuery = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid bot.query payload: {e}")))?;
    if !has_global_bot_read(policy) {
        if let Some(requested_owner) = &query.owner
            && requested_owner != &policy.source_id
        {
            let ext_id = policy
                .extension
                .as_ref()
                .map_or("unknown", |p| p.extension_id.as_str());
            return Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' may only query bots owned by '{}' (got '{requested_owner}')",
                policy.source_id
            )));
        }
        query.owner = Some(policy.source_id.clone());
    }
    query.limit = query.limit.clamp(1, 200);
    let page = gw.bots.query(&query).await?;
    Ok(serde_json::to_value(page).unwrap_or_else(|_| json!({})))
}

async fn handle_spawn(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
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
    let bot_policy = match payload.get("policy") {
        Some(Value::Null) | None => None,
        Some(v) => Some(
            serde_json::from_value::<BotPolicy>(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'policy': {e}")))?,
        ),
    };
    let sender = bot_sender_from_policy(policy);
    let bot = gw
        .bots
        .spawn(&sender, name, role, instructions, initial_parts, bot_policy)
        .await?;
    Ok(json!({ "bot": bot }))
}

async fn handle_patch(gw: &Gateway, policy: &TokenPolicy, mut payload: Value) -> Result<Value> {
    let bot_id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
    ensure_extension_owns_bot(gw, policy, &bot_id).await?;
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("bot_id");
    }
    let patch: BotPatch = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid bot.patch payload: {e}")))?;
    let bot = gw.bots.patch(&bot_id, patch).await?;
    Ok(json!({ "bot": bot }))
}

async fn handle_talk(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let bot_id = BotPool::parse_bot_id(required_str(payload, "bot_id")?)?;
    ensure_extension_owns_bot(gw, policy, &bot_id).await?;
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
    let sender = bot_sender_from_policy(policy);
    gw.bots.talk(&sender, &bot_id, parts, priority).await?;
    Ok(json!({ "bot_id": bot_id, "delivered": true }))
}

fn bot_sender_from_policy(policy: &TokenPolicy) -> BotSender {
    let source = control_source_from_policy(policy);
    if policy.extension.is_some() {
        BotSender::Extension(source)
    } else {
        BotSender::Control(source)
    }
}

fn control_source_from_policy(policy: &TokenPolicy) -> Source {
    let kind = if policy.extension.is_some() {
        "extension"
    } else {
        "control"
    };
    let mut source = Source::new(policy.source_id.clone(), kind);
    if let Some(label) = &policy.label {
        source.meta.insert(
            RESERVED_SOURCE_LABEL_KEY.to_owned(),
            Value::String(label.clone()),
        );
    }
    source
}
