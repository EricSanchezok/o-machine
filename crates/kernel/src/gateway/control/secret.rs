// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `secret.{get,set,cas,delete,list_keys}` host `SecretStore` Syscall handlers.

use proto::Value;
use proto::permissions::is_valid_extension_id;
use serde_json::json;

use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::store::is_valid_secret_key;

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    let store = gw.secrets.as_deref().ok_or_else(|| {
        KernelError::InvalidArgument("host secret store is not configured".to_owned())
    })?;
    let namespace = resolve_secret_namespace(policy, payload)?;

    match op {
        "secret.get" => {
            let key = require_secret_key(payload)?;
            let value = store.get(&namespace, key).await?;
            Ok(json!({ "namespace": namespace, "key": key, "value": value }))
        }
        "secret.set" => {
            let key = require_secret_key(payload)?;
            let value = payload
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    KernelError::InvalidArgument("missing string field 'value'".to_owned())
                })?;
            store.set(&namespace, key, value.to_owned()).await?;
            Ok(json!({ "namespace": namespace, "key": key, "stored": true }))
        }
        "secret.cas" => {
            let key = require_secret_key(payload)?;
            let expected = parse_nullable_secret_field(payload, "expected", true)?;
            let next = parse_nullable_secret_field(payload, "value", false)?.map(str::to_owned);
            let swapped = store
                .compare_and_set(&namespace, key, expected, next)
                .await?;
            Ok(json!({ "namespace": namespace, "key": key, "swapped": swapped }))
        }
        "secret.delete" => {
            let key = require_secret_key(payload)?;
            let removed = store.delete(&namespace, key).await?;
            Ok(json!({ "namespace": namespace, "key": key, "removed": removed }))
        }
        "secret.list_keys" => {
            let keys = store.list_keys(&namespace).await?;
            Ok(json!({ "namespace": namespace, "keys": keys }))
        }
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown secret syscall '{op}'"
        ))),
    }
}

fn resolve_secret_namespace(policy: &TokenPolicy, payload: &Value) -> Result<String> {
    if let Some(perms) = &policy.extension {
        if let Some(req_ns) = payload.get("namespace").and_then(Value::as_str)
            && req_ns != perms.extension_id.secret_namespace()
        {
            return Err(KernelError::Unauthorized(format!(
                "extension '{}' cannot access secret namespace '{req_ns}'",
                perms.extension_id
            )));
        }
        return Ok(perms.extension_id.secret_namespace().to_owned());
    }
    let ns = payload
        .get("namespace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            KernelError::InvalidArgument("missing string field 'namespace'".to_owned())
        })?;
    if !is_valid_extension_id(ns) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid secret namespace '{ns}'"
        )));
    }
    Ok(ns.to_owned())
}

fn require_secret_key(payload: &Value) -> Result<&str> {
    let key = payload
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| KernelError::InvalidArgument("missing string field 'key'".to_owned()))?;
    if key.trim() != key || key.is_empty() || !is_valid_secret_key(key) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid secret key '{key}'"
        )));
    }
    Ok(key)
}

fn parse_nullable_secret_field<'a>(
    payload: &'a Value,
    field: &str,
    required: bool,
) -> Result<Option<&'a str>> {
    match payload.get(field) {
        None if required => Err(KernelError::InvalidArgument(format!(
            "missing field '{field}' (must be string or null)"
        ))),
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(KernelError::InvalidArgument(format!(
            "field '{field}' must be string or null"
        ))),
    }
}
