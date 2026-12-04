// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `state.{get,set,cas,delete,scan}` Control Plane & Syscall handlers with transparent extension
//! scoping (`ext:<id>:*`) and true keyset cursor pagination (`after_key` / `has_more` / `next_cursor`).

use proto::Value;
use proto::control::{StateEntry, StateScanPage};
use serde_json::json;

use super::authorize::{expose_scoped_key, resolve_scoped_key};
use super::parse_limit;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    match op {
        "state.get" => {
            let raw = require_raw_str(payload, "key")?;
            let scoped = resolve_scoped_key(policy, raw, "key", false, false)?;
            let value = gw.state.get(&scoped).await?;
            Ok(json!({ "key": raw, "value": value }))
        }
        "state.set" => {
            let raw = require_raw_str(payload, "key")?;
            let scoped = resolve_scoped_key(policy, raw, "key", false, false)?;
            let value = payload
                .get("value")
                .cloned()
                .ok_or_else(|| KernelError::InvalidArgument("missing 'value'".to_owned()))?;
            gw.state.set(&scoped, value).await?;
            Ok(json!({ "updated": raw }))
        }
        "state.cas" => {
            let raw = require_raw_str(payload, "key")?;
            let scoped = resolve_scoped_key(policy, raw, "key", false, false)?;
            let expected = payload.get("expected");
            let next = payload
                .get("next")
                .cloned()
                .ok_or_else(|| KernelError::InvalidArgument("missing 'next'".to_owned()))?;
            let applied = gw.state.compare_and_set(&scoped, expected, next).await?;
            Ok(json!({ "key": raw, "applied": applied }))
        }
        "state.delete" => {
            let raw = require_raw_str(payload, "key")?;
            let scoped = resolve_scoped_key(policy, raw, "key", false, false)?;
            gw.state.delete(&scoped).await?;
            Ok(json!({ "deleted": raw }))
        }
        "state.scan" => handle_scan(gw, policy, payload).await,
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown state op '{op}'"
        ))),
    }
}

async fn handle_scan(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
    let raw_prefix = payload.get("prefix").and_then(Value::as_str).unwrap_or("");
    let scoped_prefix = resolve_scoped_key(policy, raw_prefix, "prefix", true, false)?;

    let scoped_after = match payload.get("after_key").and_then(Value::as_str) {
        Some(raw_after) if !raw_after.is_empty() => Some(resolve_scoped_key(
            policy,
            raw_after,
            "after_key",
            false,
            false,
        )?),
        _ => None,
    };

    let limit = parse_limit(payload, 100, 1_000);
    let mut rows = gw
        .state
        .scan_after(&scoped_prefix, scoped_after.as_deref(), limit + 1)
        .await?;
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }

    let entries: Vec<StateEntry> = rows
        .into_iter()
        .map(|(stored_key, value)| StateEntry {
            key: expose_scoped_key(policy, &stored_key).to_owned(),
            value,
        })
        .collect();
    let next_cursor = if has_more {
        entries.last().map(|e| e.key.clone())
    } else {
        None
    };

    let page = StateScanPage {
        entries,
        has_more,
        next_cursor,
    };
    Ok(serde_json::to_value(page).unwrap_or_else(|_| json!({})))
}

fn require_raw_str<'a>(payload: &'a Value, field: &str) -> Result<&'a str> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| KernelError::InvalidArgument(format!("missing string field '{field}'")))
}
