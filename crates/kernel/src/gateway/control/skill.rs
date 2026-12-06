// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane `skill.*` RPCs (`skill.list`, `skill.get`, `skill.put`, `skill.delete`).

use proto::Value;
use proto::skill::{SkillPutRequest, is_valid_skill_name};
use serde_json::json;

use crate::error::{KernelError, Result};
use crate::gateway::Gateway;

use super::required_str;

pub(super) async fn dispatch(gw: &Gateway, op: &str, payload: Value) -> Result<Value> {
    match op {
        "skill.list" => handle_list(gw, &payload),
        "skill.get" => handle_get(gw, &payload),
        "skill.put" => handle_put(gw, payload).await,
        "skill.delete" => handle_delete(gw, &payload).await,
        other => Err(KernelError::InvalidArgument(format!(
            "unknown skill control operation '{other}'"
        ))),
    }
}

fn handle_list(gw: &Gateway, payload: &Value) -> Result<Value> {
    let if_none_match = match payload.get("if_none_match") {
        Some(Value::Null) | None => None,
        Some(Value::String(tag)) => Some(tag.as_str()),
        Some(_) => {
            return Err(KernelError::InvalidArgument(
                "invalid 'if_none_match': expected string".to_owned(),
            ));
        }
    };
    let response = gw.skills.list(if_none_match);
    Ok(json!(response))
}

fn handle_get(gw: &Gateway, payload: &Value) -> Result<Value> {
    let raw_name = required_str(payload, "name")?;
    let trimmed = raw_name.trim();
    if !is_valid_skill_name(trimmed) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid skill name '{raw_name}'"
        )));
    }
    let skill = gw.skills.get(trimmed);
    Ok(json!({ "skill": skill }))
}

async fn handle_put(gw: &Gateway, payload: Value) -> Result<Value> {
    let req: SkillPutRequest = serde_json::from_value(payload).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid 'skill.put' payload: {err}"))
    })?;
    let skill = gw.skills.put(req).await?;
    Ok(json!({ "skill": skill }))
}

async fn handle_delete(gw: &Gateway, payload: &Value) -> Result<Value> {
    let raw_name = required_str(payload, "name")?;
    let deleted = gw.skills.delete(raw_name).await?;
    Ok(json!({ "deleted": deleted }))
}
