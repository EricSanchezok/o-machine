// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `inference.generate` single-shot metered LLM generation Syscall handler.

use proto::event::{EventKind, Part};
use proto::{Actor, Map, Value};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::oracle::GenerateRequest;

pub(super) async fn dispatch(gw: &Gateway, policy: &TokenPolicy, payload: &Value) -> Result<Value> {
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

    let actor = match &policy.extension {
        Some(perms) => Actor::Extension {
            id: perms.extension_id.clone(),
        },
        None => Actor::Control {
            source_id: policy.source_id.clone(),
        },
    };
    let caller = actor.label();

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
