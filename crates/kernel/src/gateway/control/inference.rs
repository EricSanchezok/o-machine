// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `inference.generate` single-shot metered LLM generation Syscall handler featuring
//! end-to-end cancellation propagation (HTTP disconnect, server shutdown, token revocation,
//! extension session disconnect), model allowlist enforcement, and host-owned rate/budget guardrails.

use proto::event::{EventKind, Part};
use proto::{InferenceTarget, Map, ModelSlot, ReasoningEffort, Value};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;
use crate::oracle::{GenerateRequest, validate_model_and_effort};
use crate::runtime::LiveConfigSnapshot;

struct ParsedInferenceArgs {
    model: String,
    system: Vec<Part>,
    user_parts: Vec<Part>,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<ReasoningEffort>,
    extra: Option<Map<String, Value>>,
}

pub(super) async fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    token_revoked: &CancelToken,
    req_cancel: &CancelToken,
    payload: &Value,
) -> Result<Value> {
    if req_cancel.is_cancelled() || token_revoked.is_cancelled() {
        return Err(KernelError::Cancelled);
    }

    let cfg = gw.live_config.snapshot();
    let mut parsed = parse_inference_args(payload, &cfg)?;
    validate_model_and_effort(gw.oracle.as_ref(), &parsed.model, parsed.reasoning_effort)?;

    let actor = policy.to_actor();
    let caller = actor.label();

    let (mut _inflight_guard, ext_id_for_record) = match &policy.extension {
        Some(perms) => {
            let permit = enforce_extension_inference_guardrails(
                gw,
                perms,
                &caller,
                &cfg.extension_inference,
                &mut parsed,
            )
            .await?;
            (Some(permit), Some(perms.extension_id.clone()))
        }
        None => (None, None),
    };

    let session_revoked = policy
        .extension
        .as_ref()
        .and_then(|_| gw.extension_session_revoked(&policy.source_id));
    let effective_cancel = req_cancel.child();
    if token_revoked.is_cancelled()
        || session_revoked
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
    {
        return Err(KernelError::Cancelled);
    }

    let req = GenerateRequest {
        caller: &caller,
        model: &parsed.model,
        system: parsed.system,
        items: vec![EventKind::User {
            parts: parsed.user_parts,
        }],
        temperature: parsed.temperature,
        max_tokens: parsed.max_tokens,
        reasoning_effort: parsed.reasoning_effort,
        extra: parsed.extra.as_ref(),
    };

    let outcome = run_generate_with_cancel(
        gw,
        req,
        &effective_cancel,
        token_revoked,
        session_revoked.as_ref(),
    )
    .await?;

    if let Some(ext_id) = &ext_id_for_record {
        gw.inference_limiter.record_usage(
            ext_id,
            gw.clock.now_ms(),
            outcome.usage.total_context_tokens(),
            outcome.usage.cost_usd,
        );
    }

    if outcome.is_cancelled() || effective_cancel.is_cancelled() {
        return Err(KernelError::Cancelled);
    }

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

async fn run_generate_with_cancel(
    gw: &Gateway,
    req: GenerateRequest<'_>,
    effective: &CancelToken,
    token_revoked: &CancelToken,
    session_revoked: Option<&CancelToken>,
) -> Result<crate::oracle::InferOutcome> {
    let cancel_watch = async {
        tokio::select! {
            () = token_revoked.cancelled() => {}
            () = async {
                match session_revoked {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending().await,
                }
            } => {}
        }
        effective.cancel();
        // Keep `infer.generate` polled so it observes `effective` and flushes partial `Usage`.
        std::future::pending::<()>().await;
    };

    tokio::select! {
        res = gw.infer.generate(req, effective) => res,
        () = cancel_watch => unreachable!(),
    }
}

async fn enforce_extension_inference_guardrails(
    gw: &Gateway,
    perms: &proto::ExtensionPermissions,
    caller: &str,
    guardrails: &proto::runtime::ExtensionInferenceGuardrails,
    parsed: &mut ParsedInferenceArgs,
) -> Result<super::inference_limiter::InFlightGuard> {
    if !perms.allows_inference_model(&parsed.model) {
        return Err(KernelError::Unauthorized(format!(
            "extension '{}' is not authorized to invoke model '{}' (allowed: {:?})",
            perms.extension_id, parsed.model, perms.inference_models
        )));
    }
    if guardrails.max_output_tokens > 0 {
        match parsed.max_tokens {
            Some(requested) if requested > guardrails.max_output_tokens => {
                return Err(KernelError::GuardrailExceeded {
                    actor: caller.to_owned(),
                    reason: format!(
                        "requested max_tokens ({requested}) exceeds extension limit ({})",
                        guardrails.max_output_tokens
                    ),
                });
            }
            None => parsed.max_tokens = Some(guardrails.max_output_tokens),
            Some(_) => {}
        }
    }
    let now_ms = gw.clock.now_ms();
    gw.inference_limiter
        .acquire_permit(
            &perms.extension_id,
            caller,
            guardrails,
            now_ms,
            gw.telemetry.as_ref(),
        )
        .await
}

fn parse_inference_args(payload: &Value, cfg: &LiveConfigSnapshot) -> Result<ParsedInferenceArgs> {
    let slot = match payload.get("slot") {
        None | Some(Value::Null) => None,
        Some(val) => Some(
            serde_json::from_value::<ModelSlot>(val.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'slot': {e}")))?,
        ),
    };
    let raw_model = match payload.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(KernelError::InvalidArgument(
                "invalid 'model': expected a string".to_owned(),
            ));
        }
    };
    let requested_effort = match payload.get("reasoning_effort") {
        None | Some(Value::Null) => None,
        Some(val) => Some(
            serde_json::from_value::<ReasoningEffort>(val.clone()).map_err(|e| {
                KernelError::InvalidArgument(format!("invalid 'reasoning_effort': {e}"))
            })?,
        ),
    };
    let target = InferenceTarget::from_wire_fields(slot, raw_model, requested_effort)
        .map_err(KernelError::InvalidArgument)?;
    let (model, reasoning_effort) = match target {
        InferenceTarget::Slot(slot) => {
            let (resolved_model, slot_effort) = cfg.resolve_slot(slot);
            (resolved_model.to_owned(), slot_effort)
        }
        InferenceTarget::Model {
            model,
            reasoning_effort,
        } => (model, reasoning_effort),
    };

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

    #[allow(clippy::cast_possible_truncation)]
    let temperature = payload
        .get("temperature")
        .and_then(Value::as_f64)
        .map(|v| v as f32);
    let max_tokens = payload
        .get("max_tokens")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let extra = match payload.get("extra") {
        Some(v) => Some(
            serde_json::from_value::<Map<String, Value>>(v.clone())
                .map_err(|e| KernelError::InvalidArgument(format!("invalid 'extra': {e}")))?,
        ),
        None => None,
    };

    Ok(ParsedInferenceArgs {
        model,
        system,
        user_parts,
        temperature,
        max_tokens,
        reasoning_effort,
        extra,
    })
}

fn parse_optional_parts(payload: &Value, field: &str) -> Result<Vec<Part>> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(text)) => Ok(vec![Part::text(text.clone())]),
        Some(val) => serde_json::from_value::<Vec<Part>>(val.clone())
            .map_err(|e| KernelError::InvalidArgument(format!("invalid '{field}': {e}"))),
    }
}
