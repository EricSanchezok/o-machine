// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `bot.{roster,get,query,spawn,patch,talk,stop,close}` Control Plane RPC handlers.

use proto::control::{BotSpawnRequest, BotTalkReceipt, BotTalkRequest};
use proto::event::Source;
use proto::{PresentationFormats, SyscallScope, Value};
use serde_json::json;

use super::required_str;
use crate::bot::{BotPool, BotSender};
use crate::error::{KernelError, Result};
use crate::gateway::auth::TokenPolicy;
use crate::gateway::data::RESERVED_SOURCE_LABEL_KEY;
use crate::gateway::{Gateway, authorize_message_parts};
use crate::store::{BotPatch, BotQuery, BotRecord, BotStatus};

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: Value,
    formats: &PresentationFormats,
) -> Result<Value> {
    match op {
        "bot.roster" => Ok(json!({ "bots": gw.bots.roster_snapshot().as_ref() })),
        "bot.get" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            Ok(bot_response(gw.bots.get(&id).await?, formats))
        }
        "bot.query" => handle_query(gw, payload).await,
        "bot.spawn" => {
            let bot = handle_spawn(gw, policy, payload).await?;
            Ok(bot_response(Some(bot), formats))
        }
        "bot.patch" => {
            let bot = handle_patch(gw, policy, payload).await?;
            Ok(bot_response(Some(bot), formats))
        }
        "bot.talk" => handle_talk(gw, policy, payload).await,
        "bot.stop" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            let stopped = gw.bots.stop(&id).await?;
            Ok(json!({ "bot_id": id, "stopped": stopped }))
        }
        "bot.close" => {
            let id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
            let bot = gw.bots.close(&id).await?;
            Ok(bot_response(Some(bot), formats))
        }
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown bot op '{op}'"
        ))),
    }
}

fn bot_response(mut bot: Option<BotRecord>, formats: &PresentationFormats) -> Value {
    if let Some(anchor) = bot.as_mut().and_then(|record| record.anchor.as_mut()) {
        formats.project_parts(&mut anchor.parts);
    }
    json!({ "bot": bot })
}

async fn handle_query(gw: &Gateway, mut payload: Value) -> Result<Value> {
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

async fn handle_spawn(gw: &Gateway, policy: &TokenPolicy, payload: Value) -> Result<BotRecord> {
    let req: BotSpawnRequest = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid bot.spawn payload: {e}")))?;
    let sender = bot_sender_from_policy(policy);
    if let Some(parts) = &req.parts {
        authorize_message_parts(parts, policy.allows_presentations())?;
    }
    gw.bots.spawn(&sender, req).await
}

async fn handle_patch(gw: &Gateway, policy: &TokenPolicy, mut payload: Value) -> Result<BotRecord> {
    let bot_id = BotPool::parse_bot_id(required_str(&payload, "bot_id")?)?;
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("bot_id");
    }
    let patch: BotPatch = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid bot.patch payload: {e}")))?;
    let sender = bot_sender_from_policy(policy);
    gw.bots.patch(&sender, &bot_id, patch).await
}

async fn handle_talk(gw: &Gateway, policy: &TokenPolicy, mut payload: Value) -> Result<Value> {
    // Tolerate an optional `"bot:"` prefix copied from `[from: bot:<id>]` headers before typed decode.
    if let Some(raw_id) = payload
        .get("bot_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        && let Some(obj) = payload.as_object_mut()
    {
        let canonical = BotPool::parse_bot_id(&raw_id)?;
        obj.insert("bot_id".to_owned(), Value::String(canonical.to_string()));
    }
    let req: BotTalkRequest = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid bot.talk payload: {e}")))?;
    authorize_message_parts(&req.parts, policy.allows_presentations())?;
    if let Some(perms) = &policy.extension
        && !perms.allows_syscall(SyscallScope::BotControl)
    {
        let bot = gw
            .bots
            .get(&req.bot_id)
            .await?
            .ok_or_else(|| KernelError::BotNotFound(req.bot_id.clone()))?;
        if bot.status == BotStatus::Closed {
            return Err(KernelError::BotClosed(bot.id));
        }
        if bot.status == BotStatus::Cancelled {
            return Err(KernelError::Cancelled);
        }
        if !gw
            .capabilities
            .bot_mounts_extension(&bot.policy, &policy.source_id)
        {
            return Err(KernelError::Unauthorized(format!(
                "extension '{}' is not mounted on bot '{}'",
                perms.extension_id, req.bot_id
            )));
        }
    }
    let sender = bot_sender_from_policy(policy);
    let created = gw
        .bots
        .talk(
            &sender,
            &req.bot_id,
            req.parts,
            req.priority,
            req.idempotency_key,
        )
        .await?;
    let receipt = BotTalkReceipt {
        bot_id: req.bot_id,
        delivered: true,
        created,
    };
    serde_json::to_value(receipt)
        .map_err(|err| KernelError::InvalidArgument(format!("encode bot.talk receipt: {err}")))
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
