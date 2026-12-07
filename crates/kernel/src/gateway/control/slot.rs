// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `slot.{list,put,delete}` Control Plane & Prompt Syscall handlers with transparent extension
//! scoping (`ext:<id>:*`), per-extension slot quotas, and preservation of existing `AgentExposure`
//! when omitted on content-only updates.

use proto::runtime::{MAX_SLOT_BYTES_PER_EXTENSION, MAX_SLOTS_PER_EXTENSION};
use proto::{AgentExposure, Value};
use serde_json::json;

use super::authorize::{expose_scoped_key, resolve_scoped_key};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::runtime::StaticSlot;

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    match op {
        "slot.list" => Ok(handle_list(gw, policy)),
        "slot.put" => handle_put(gw, policy, payload).await,
        "slot.delete" => handle_delete(gw, policy, payload).await,
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown slot op '{op}'"
        ))),
    }
}

fn handle_list(gw: &Gateway, policy: &TokenPolicy) -> Value {
    let snap = gw.live_config.snapshot();
    if let Some(perms) = &policy.extension {
        let prefix = perms.extension_id.slot_prefix();
        let filtered: Vec<StaticSlot> = snap
            .static_slots
            .iter()
            .filter(|s| s.slot_id.starts_with(&prefix))
            .map(|s| StaticSlot {
                slot_id: expose_scoped_key(policy, &s.slot_id).to_owned(),
                content: s.content.clone(),
                exposure: s.exposure,
            })
            .collect();
        json!({ "slots": filtered })
    } else {
        json!({ "slots": snap.static_slots.as_ref() })
    }
}

async fn handle_put(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let raw_id = payload
        .get("slot_id")
        .and_then(Value::as_str)
        .ok_or_else(|| KernelError::InvalidArgument("missing string field 'slot_id'".to_owned()))?;
    let scoped_id = resolve_scoped_key(policy, raw_id, "slot_id", false, true)?;
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| KernelError::InvalidArgument("missing string field 'content'".to_owned()))?
        .to_owned();
    let explicit_exposure = match payload.get("exposure") {
        Some(Value::Null) | None => None,
        Some(v) => Some(
            serde_json::from_value::<AgentExposure>(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'exposure': {e}")))?,
        ),
    };

    let ext_prefix = policy
        .extension
        .as_ref()
        .map(|perms| perms.extension_id.slot_prefix());

    let (exposure, slots_count) = gw
        .upsert_static_slot_scoped(
            scoped_id,
            content,
            explicit_exposure,
            ext_prefix.as_deref(),
            MAX_SLOTS_PER_EXTENSION,
            MAX_SLOT_BYTES_PER_EXTENSION,
        )
        .await?;
    Ok(json!({ "slot_id": raw_id, "exposure": exposure, "slots_count": slots_count }))
}

async fn handle_delete(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let raw_id = payload
        .get("slot_id")
        .and_then(Value::as_str)
        .ok_or_else(|| KernelError::InvalidArgument("missing string field 'slot_id'".to_owned()))?;
    let scoped_id = resolve_scoped_key(policy, raw_id, "slot_id", false, false)?;
    let removed = gw.delete_static_slot(&scoped_id).await?;
    Ok(json!({ "slot_id": raw_id, "removed": removed }))
}
