// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Centralized least-privilege Syscall authorization (`storage`, `timeline`, `prompt`,
//! `inference`, `secrets`) and built-in Syscall RPC handlers (`timeline.*`, `inference.generate`,
//! `secret.*`).

use proto::event::{EventKind, Part, Priority, Source};
use proto::identity::is_valid_extension_id;
use proto::{ExtensionPermissions, Map, SourceId, Value};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::gateway::data::RESERVED_SOURCE_LABEL_KEY;
use crate::oracle::GenerateRequest;
use crate::store::{AppendOutcome, is_valid_secret_key};

/// Enforces [`ExtensionPermissions`] on Control Plane RPCs (`extension: None` = full operator access).
pub(super) fn authorize_control_op(policy: &TokenPolicy, op: &str, payload: &Value) -> Result<()> {
    let Some(perms) = &policy.extension else {
        return Ok(());
    };
    let ext_id = &perms.extension_id;
    let prefix = perms.key_prefix();

    match op {
        "state.get" | "state.set" | "state.cas" | "state.delete" => {
            require_syscall(perms.syscalls.storage, ext_id, "storage", op)?;
            require_prefixed_field(payload, "key", &prefix, ext_id)
        }
        "state.scan" => {
            require_syscall(perms.syscalls.storage, ext_id, "storage", op)?;
            require_prefixed_field(payload, "prefix", &prefix, ext_id)
        }
        "blob.head" => require_syscall(perms.syscalls.storage, ext_id, "storage", op),
        "timeline.submit" | "timeline.cancel" | "event.list" | "bot.roster" | "bot.get"
        | "bot.query" => require_syscall(perms.syscalls.timeline, ext_id, "timeline", op),
        "slot.list" => require_syscall(perms.syscalls.prompt, ext_id, "prompt", op),
        "slot.put" | "slot.delete" => {
            require_syscall(perms.syscalls.prompt, ext_id, "prompt", op)?;
            require_prefixed_field(payload, "slot_id", &prefix, ext_id)
        }
        "inference.generate" => require_syscall(perms.syscalls.inference, ext_id, "inference", op),
        "secret.get" | "secret.set" | "secret.delete" | "secret.list_keys" => {
            require_syscall(perms.syscalls.secrets, ext_id, "secrets", op)?;
            if let Some(ns) = payload.get("namespace").and_then(Value::as_str)
                && ns != ext_id
            {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{ext_id}' cannot access secret namespace '{ns}'"
                )));
            }
            Ok(())
        }
        other => {
            if let Some((namespace, action)) = other.split_once('.')
                && !action.is_empty()
                && perms.allows_control_namespace(namespace)
            {
                return Ok(());
            }
            Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' is not authorized to invoke control operation '{other}'"
            )))
        }
    }
}

fn require_syscall(allowed: bool, ext_id: &str, family: &str, op: &str) -> Result<()> {
    if allowed {
        Ok(())
    } else {
        Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' lacks '{family}' syscall permission for '{op}'"
        )))
    }
}

fn require_prefixed_field(payload: &Value, field: &str, prefix: &str, ext_id: &str) -> Result<()> {
    let val = payload
        .get(field)
        .and_then(Value::as_str)
        .map_or("", str::trim);
    if !val.starts_with(prefix) {
        return Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' may only access '{field}' under prefix '{prefix}'"
        )));
    }
    Ok(())
}

/// Dispatches Syscall `timeline.submit`: injects an input message onto `Timeline::Channel`
/// and enqueues it into Foreground's `PriorityInbox` (flowing through `BeforeInput` hooks).
pub(super) async fn syscall_timeline_submit(
    gw: &Gateway,
    policy: &TokenPolicy,
    payload: &Value,
) -> Result<Value> {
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

    let source_id = resolve_authoritative_source_id(policy, payload)?;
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

/// Dispatches Syscall `timeline.cancel`: purges queued inputs for the bound `SourceId` and
/// aborts Foreground's active turn if running.
pub(super) async fn syscall_timeline_cancel(
    gw: &Gateway,
    policy: &TokenPolicy,
    payload: &Value,
) -> Result<Value> {
    let source_id = resolve_authoritative_source_id(policy, payload)?;
    gw.cancel_source_and_abort_foreground(&source_id).await;
    Ok(json!({ "source_id": source_id, "cancelled": true }))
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

/// Dispatches Syscall `inference.generate`: single-shot non-tool LLM generation metered through
/// `InferCaller` (`TelemetryEntry::Usage` + `ObserveEvent::UsageRecorded`).
pub(super) async fn syscall_inference_generate(
    gw: &Gateway,
    policy: &TokenPolicy,
    payload: &Value,
) -> Result<Value> {
    let cfg = gw.live_config.snapshot();
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.resolved_utility_model())
        .to_owned();

    let system = parse_optional_parts(payload, "system")?;
    let user_parts = if let Some(raw_parts) = payload.get("parts") {
        serde_json::from_value::<Vec<Part>>(raw_parts.clone())
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?
    } else if let Some(prompt) = payload.get("prompt").and_then(Value::as_str) {
        vec![Part::text(prompt)]
    } else {
        return Err(KernelError::InvalidArgument(
            "inference.generate requires string 'prompt' or array 'parts'".to_owned(),
        ));
    };

    if user_parts.is_empty() {
        return Err(KernelError::InvalidArgument(
            "inference.generate requires non-empty input".to_owned(),
        ));
    }

    let caller = match &policy.extension {
        Some(ExtensionPermissions { extension_id, .. }) => format!("ext:{extension_id}"),
        None => format!("control:{}", policy.source_id),
    };

    #[allow(clippy::cast_possible_truncation)]
    let temperature = payload
        .get("temperature")
        .and_then(Value::as_f64)
        .map(|v| v as f32);
    let max_tokens = payload
        .get("max_tokens")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let reasoning_effort = payload
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let extra = match payload.get("extra") {
        Some(v) => Some(
            serde_json::from_value::<Map<String, Value>>(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'extra': {e}")))?,
        ),
        None => None,
    };

    let req = GenerateRequest {
        caller: &caller,
        model: &model,
        system,
        items: vec![EventKind::User { parts: user_parts }],
        temperature,
        max_tokens,
        reasoning_effort: reasoning_effort.as_deref(),
        extra: extra.as_ref(),
    };
    let outcome = gw.infer.generate(req, &CancelToken::new()).await?;
    let text: String = outcome
        .turn
        .parts
        .iter()
        .filter_map(Part::as_text)
        .collect::<Vec<_>>()
        .join("");

    Ok(json!({
        "text": text,
        "turn": outcome.turn,
        "usage": outcome.usage,
        "finish_reason": outcome.finish_reason,
    }))
}

fn parse_optional_parts(payload: &Value, field: &str) -> Result<Vec<Part>> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(text)) => Ok(vec![Part::text(text.clone())]),
        Some(val) => serde_json::from_value::<Vec<Part>>(val.clone())
            .map_err(|e| KernelError::InvalidArgument(format!("invalid '{field}': {e}"))),
    }
}

/// Dispatches Syscalls `secret.{get,set,delete,list_keys}` against the host [`crate::store::SecretStore`].
pub(super) async fn syscall_secret_op(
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
        return Ok(perms.extension_id.clone());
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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| KernelError::InvalidArgument("missing string field 'key'".to_owned()))?;
    if !is_valid_secret_key(key) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid secret key '{key}'"
        )));
    }
    Ok(key)
}
