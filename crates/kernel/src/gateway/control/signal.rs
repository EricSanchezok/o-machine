// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane handlers for Channel 2 (`signal.emit` & `signal.list`).

use proto::permissions::is_valid_signal_name;
use proto::signal::{
    CustomSignal, DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES, SignalEmitReceipt, SignalEmitRequest,
};
use proto::{SignalContractFilter, Value};
use serde::Deserialize;
use serde_json::json;

use super::signal_guard::json_serialized_len_bounded;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;

/// Multiplier applied to `signal_max_emits_per_minute` for non-extension operator/script tokens,
/// preventing accidental runaway scripts from evicting the causal tracker ring.
const OPERATOR_SIGNAL_LIMIT_MULTIPLIER: u32 = 10;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignalListFilter {
    #[serde(default)]
    contract: Option<String>,
}

pub(super) fn dispatch(
    gw: &Gateway,
    policy: &TokenPolicy,
    op: &str,
    payload: Value,
    inherited_parent_signal_id: Option<&str>,
) -> Result<Value> {
    match op {
        "signal.list" => handle_list(gw, payload),
        "signal.emit" => handle_emit(gw, policy, payload, inherited_parent_signal_id),
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown signal control operation '{op}'"
        ))),
    }
}

fn handle_list(gw: &Gateway, payload: Value) -> Result<Value> {
    let filter: SignalListFilter = if payload.is_null() {
        SignalListFilter::default()
    } else {
        serde_json::from_value(payload).map_err(|err| {
            KernelError::InvalidArgument(format!("invalid signal.list payload: {err}"))
        })?
    };
    let contract_filter = filter
        .contract
        .as_deref()
        .map(SignalContractFilter::parse)
        .transpose()
        .map_err(KernelError::InvalidArgument)?;
    let mut signals = gw.list_signal_specs();
    if let Some(req) = &contract_filter {
        signals.retain(|sig| sig.contract.as_ref().is_some_and(|c| req.matches(c)));
    }
    Ok(json!({ "signals": signals }))
}

fn handle_emit(
    gw: &Gateway,
    policy: &TokenPolicy,
    payload: Value,
    inherited_parent_signal_id: Option<&str>,
) -> Result<Value> {
    let req: SignalEmitRequest = serde_json::from_value(payload).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid signal.emit payload: {err}"))
    })?;

    if !is_valid_signal_name(&req.name) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid or reserved signal name '{}' (expected non-reserved '<namespace>.<event>')",
            req.name
        )));
    }

    if let Some(perms) = &policy.extension
        && !perms.allows_signal_emit(&req.name)
    {
        return Err(KernelError::Unauthorized(format!(
            "extension '{}' is not authorized to emit signal '{}'",
            perms.extension_id, req.name
        )));
    }

    if json_serialized_len_bounded(&req.payload, DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES).is_err() {
        return Err(KernelError::InvalidArgument(format!(
            "signal payload exceeds max {DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES} bytes; store large binaries in BlobStore"
        )));
    }

    let effective_parent = resolve_effective_parent_signal_id(
        req.parent_signal_id.as_deref(),
        inherited_parent_signal_id,
    )?;

    let cfg = gw.live_config.snapshot();
    let now_ms = gw.clock.now_ms();
    let max_per_minute = if policy.extension.is_some() {
        cfg.signal_max_emits_per_minute
    } else {
        cfg.signal_max_emits_per_minute
            .saturating_mul(OPERATOR_SIGNAL_LIMIT_MULTIPLIER)
    };
    if let Err(err) =
        gw.signal_emit_limiter
            .check_and_record(&policy.source_id, max_per_minute, now_ms)
    {
        if matches!(err, KernelError::SignalRateLimited { .. }) {
            gw.metrics.inc_signal_rate_limited();
        }
        return Err(err);
    }

    let (id, hop, parent_signal_id, correlation_id) = match gw
        .signal_causal
        .allocate_and_record(effective_parent, cfg.signal_max_hops)
    {
        Ok(tuple) => tuple,
        Err(err) => {
            if matches!(err, KernelError::SignalHopLimitExceeded { .. }) {
                gw.metrics.inc_signal_hop_rejected();
            }
            return Err(err);
        }
    };

    let source = policy.to_actor();
    tracing::debug!(
        caller = %policy.source_id,
        signal = %req.name,
        signal_id = %id,
        hop,
        correlation_id = %correlation_id,
        "emitting custom signal"
    );

    let delivered_subscribers = gw.signals.publish_custom(CustomSignal {
        id: id.clone(),
        name: req.name.clone(),
        source,
        ts_ms: now_ms,
        payload: req.payload,
        hop,
        parent_signal_id,
        correlation_id: Some(correlation_id.clone()),
    });
    gw.metrics.inc_custom_signals_emitted();

    let receipt = SignalEmitReceipt {
        id,
        name: req.name,
        ts_ms: now_ms,
        hop,
        correlation_id,
        delivered_subscribers,
    };
    serde_json::to_value(receipt)
        .map_err(|err| KernelError::InvalidArgument(format!("encode signal.emit receipt: {err}")))
}

fn resolve_effective_parent_signal_id<'a>(
    payload_parent: Option<&'a str>,
    inherited_parent: Option<&'a str>,
) -> Result<Option<&'a str>> {
    match (payload_parent, inherited_parent) {
        (Some(explicit), Some(inherited)) => {
            let e = explicit.trim();
            let i = inherited.trim();
            if e.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'parent_signal_id' must not be empty".to_owned(),
                ));
            }
            if e != i {
                return Err(KernelError::InvalidArgument(format!(
                    "conflicting parent_signal_id '{e}' does not match inherited causal signal '{i}'"
                )));
            }
            Ok(Some(e))
        }
        (Some(explicit), None) => Ok(Some(explicit)),
        (None, Some(inherited)) => Ok(Some(inherited)),
        (None, None) => Ok(None),
    }
}
