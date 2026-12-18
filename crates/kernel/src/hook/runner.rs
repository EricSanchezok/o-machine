// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed boundary runners enforcing timeouts, `Heartbeat` extension, `CancelToken` preemption,
//! `FailOpen`/`FailClosed` isolation, and `Zone 3A` byte quotas across the four `HookPoint`s.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use proto::event::{Part, Source};
use proto::hook::{
    AfterCapabilityOutput, AfterCapabilityPayload, BeforeCapabilityPayload,
    BeforeCapabilityVerdict, BeforeInferPayload, BeforeInputPayload, BeforeInputVerdict,
    HookFailurePolicy, HookInput, HookOutput, HookPoint,
};
use proto::{Actor, Value};
use serde_json::json;
use tokio::time::Instant;

use crate::cancel::{CancelToken, Heartbeat, run_with_idle_timeout};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::hook::registry::{HookRegistry, RegisteredHook};
use crate::hook::{HookContext, empty_bot_labels};
use crate::store::BotPolicy;
use crate::telemetry::{Telemetry, TelemetryEntry};

/// Minimum elapsed time before a slow-but-successful boundary hook emits a `hook.slow` trace.
const MIN_SLOW_HOOK_TRACE_MS: u64 = 250;

enum SingleHookOutcome {
    Output(HookOutput),
    Cancelled,
    Failed(String),
}

async fn invoke_single_hook(
    entry: &RegisteredHook,
    input: HookInput,
    bot_labels: &Arc<BTreeMap<String, String>>,
    cancel: &CancelToken,
) -> (SingleHookOutcome, u64) {
    if cancel.is_cancelled() {
        return (SingleHookOutcome::Cancelled, 0);
    }
    let started = Instant::now();
    let elapsed_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let child_cancel = cancel.child();
    let heartbeat = Heartbeat::new();
    let ctx = HookContext {
        cancel: child_cancel.clone(),
        heartbeat: heartbeat.clone(),
        bot_labels: Arc::clone(bot_labels),
    };
    let timeout = Duration::from_millis(entry.meta.timeout_ms);
    let expected_point = entry.meta.point;

    let raw = if entry.meta.allow_heartbeat {
        match cancel
            .run_until_cancelled(run_with_idle_timeout(
                timeout,
                &heartbeat,
                entry.hook.call(input, ctx),
            ))
            .await
        {
            None => {
                child_cancel.cancel();
                return (SingleHookOutcome::Cancelled, elapsed_ms());
            }
            Some(Err(())) => {
                child_cancel.cancel();
                return (
                    SingleHookOutcome::Failed(format!(
                        "hook '{}' idle timed out after {}ms without heartbeat",
                        entry.meta.hook_id, entry.meta.timeout_ms
                    )),
                    elapsed_ms(),
                );
            }
            Some(Ok(res)) => res,
        }
    } else {
        match cancel
            .run_until_cancelled(tokio::time::timeout(timeout, entry.hook.call(input, ctx)))
            .await
        {
            None => {
                child_cancel.cancel();
                return (SingleHookOutcome::Cancelled, elapsed_ms());
            }
            Some(Err(_)) => {
                child_cancel.cancel();
                return (
                    SingleHookOutcome::Failed(format!(
                        "hook '{}' timed out after {}ms",
                        entry.meta.hook_id, entry.meta.timeout_ms
                    )),
                    elapsed_ms(),
                );
            }
            Some(Ok(res)) => res,
        }
    };

    let outcome = match raw {
        Ok(output) if output.point() == expected_point => SingleHookOutcome::Output(output),
        Ok(output) => SingleHookOutcome::Failed(format!(
            "hook '{}' returned mismatched output point '{}' for '{}'",
            entry.meta.hook_id,
            output.point().as_str(),
            expected_point.as_str()
        )),
        Err(KernelError::Cancelled) => SingleHookOutcome::Cancelled,
        Err(err) => SingleHookOutcome::Failed(err.to_string()),
    };
    (outcome, elapsed_ms())
}

#[inline]
const fn is_slow_hook(elapsed_ms: u64, timeout_ms: u64) -> bool {
    let half_budget = timeout_ms / 2;
    let threshold = if half_budget > MIN_SLOW_HOOK_TRACE_MS {
        half_budget
    } else {
        MIN_SLOW_HOOK_TRACE_MS
    };
    elapsed_ms >= threshold
}

fn record_hook_success(
    hooks: &HookRegistry,
    entry: &RegisteredHook,
    elapsed_ms: u64,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
) {
    hooks.record_outcome(false);
    tracing::debug!(
        owner = %entry.owner.label(),
        hook_id = %entry.meta.hook_id,
        point = entry.meta.point.as_str(),
        elapsed_ms,
        "boundary hook completed"
    );
    if is_slow_hook(elapsed_ms, entry.meta.timeout_ms) {
        tracing::warn!(
            owner = %entry.owner.label(),
            hook_id = %entry.meta.hook_id,
            point = entry.meta.point.as_str(),
            elapsed_ms,
            timeout_ms = entry.meta.timeout_ms,
            "boundary hook completed slowly"
        );
        telemetry.record(TelemetryEntry::Trace {
            kind: "hook.slow".to_owned(),
            payload: json!({
                "owner": entry.owner.label(),
                "hook_id": entry.meta.hook_id,
                "point": entry.meta.point.as_str(),
                "elapsed_ms": elapsed_ms,
                "timeout_ms": entry.meta.timeout_ms,
            }),
            created_at: clock.now_ms(),
        });
    }
}

fn record_hook_failure(
    hooks: &HookRegistry,
    entry: &RegisteredHook,
    reason: &str,
    elapsed_ms: u64,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
) {
    hooks.record_outcome(true);
    tracing::warn!(
        owner = %entry.owner.label(),
        hook_id = %entry.meta.hook_id,
        point = entry.meta.point.as_str(),
        policy = ?entry.meta.on_error,
        elapsed_ms,
        error = %reason,
        "boundary hook failed"
    );
    telemetry.record(TelemetryEntry::Trace {
        kind: "hook.failed".to_owned(),
        payload: json!({
            "owner": entry.owner.label(),
            "hook_id": entry.meta.hook_id,
            "point": entry.meta.point.as_str(),
            "policy": entry.meta.on_error,
            "elapsed_ms": elapsed_ms,
            "error": reason,
        }),
        created_at: clock.now_ms(),
    });
}

/// Runs all [`HookPoint::BeforeInput`] hooks in deterministic order before tape persistence.
pub(crate) async fn run_before_input(
    hooks: &HookRegistry,
    mut payload: BeforeInputPayload,
    cancel: &CancelToken,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
) -> Result<BeforeInputPayload> {
    let entries = hooks.snapshot_for(HookPoint::BeforeInput);
    if entries.is_empty() {
        return Ok(payload);
    }

    for entry in entries.iter() {
        let (outcome, elapsed_ms) = invoke_single_hook(
            entry,
            HookInput::BeforeInput(payload.clone()),
            empty_bot_labels(),
            cancel,
        )
        .await;
        match outcome {
            SingleHookOutcome::Output(HookOutput::BeforeInput(BeforeInputVerdict::Rewrite {
                parts,
                priority,
                meta,
            })) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
                payload.parts = parts;
                if let Some(p) = priority {
                    payload.priority = p;
                }
                if let Some(m) = meta {
                    payload.meta = m;
                }
            }
            SingleHookOutcome::Output(HookOutput::BeforeInput(BeforeInputVerdict::Reject {
                reason,
            })) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
                return Err(KernelError::InvalidArgument(format!(
                    "input rejected by hook '{}': {reason}",
                    entry.meta.hook_id
                )));
            }
            SingleHookOutcome::Cancelled => return Err(KernelError::Cancelled),
            SingleHookOutcome::Failed(reason) => {
                record_hook_failure(hooks, entry, &reason, elapsed_ms, telemetry, clock);
                if entry.meta.on_error == HookFailurePolicy::FailClosed {
                    return Err(KernelError::HookFailed {
                        hook_id: entry.meta.hook_id.clone(),
                        message: format!("fail_closed before_input hook failed: {reason}"),
                    });
                }
            }
            SingleHookOutcome::Output(_) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
            }
        }
    }
    Ok(payload)
}

/// Parameters for [`run_before_infer`].
pub(crate) struct BeforeInferParams<'a> {
    pub(crate) actor: Actor,
    pub(crate) policy: Option<&'a BotPolicy>,
    pub(crate) bot_labels: &'a Arc<BTreeMap<String, String>>,
    pub(crate) model_id: &'a str,
    pub(crate) turn_id: Option<u64>,
    pub(crate) trigger_parts: Vec<Part>,
    pub(crate) trigger_sources: Vec<Source>,
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) now_ms: i64,
    pub(crate) cancel: &'a CancelToken,
    pub(crate) telemetry: &'a dyn Telemetry,
    pub(crate) clock: &'a dyn Clock,
}

/// Runs eligible [`HookPoint::BeforeInfer`] hooks (`FailOpen`, shared `Zone 3A` byte budget).
pub(crate) async fn run_before_infer(
    hooks: &HookRegistry,
    params: BeforeInferParams<'_>,
) -> Vec<Part> {
    let entries = hooks.snapshot_for(HookPoint::BeforeInfer);
    if entries.is_empty() || params.max_dynamic_bytes == 0 {
        return Vec::new();
    }

    let eligible: Vec<&RegisteredHook> = entries
        .iter()
        .filter(|entry| {
            params.policy.is_none_or(|policy| {
                policy.allows_before_infer_hook(entry.owner.label(), &entry.meta.hook_id)
            })
        })
        .collect();
    if eligible.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut used_bytes = 0_usize;

    for entry in eligible {
        let remaining = params.max_dynamic_bytes.saturating_sub(used_bytes);
        if remaining == 0 {
            break;
        }
        let payload = BeforeInferPayload {
            actor: params.actor.clone(),
            model_id: params.model_id.to_owned(),
            trigger_parts: params.trigger_parts.clone(),
            turn_id: params.turn_id,
            trigger_sources: params.trigger_sources.clone(),
            now_ms: params.now_ms,
            remaining_bytes: remaining,
        };
        let (outcome, elapsed_ms) = invoke_single_hook(
            entry,
            HookInput::BeforeInfer(payload),
            params.bot_labels,
            params.cancel,
        )
        .await;
        match outcome {
            SingleHookOutcome::Output(HookOutput::BeforeInfer(resp)) => {
                record_hook_success(hooks, entry, elapsed_ms, params.telemetry, params.clock);
                for raw in resp.inject_texts {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if used_bytes.saturating_add(trimmed.len()) > params.max_dynamic_bytes {
                        continue;
                    }
                    used_bytes += trimmed.len();
                    out.push(Part::text(trimmed));
                }
            }
            SingleHookOutcome::Cancelled => break,
            SingleHookOutcome::Failed(reason) => {
                record_hook_failure(
                    hooks,
                    entry,
                    &reason,
                    elapsed_ms,
                    params.telemetry,
                    params.clock,
                );
            }
            SingleHookOutcome::Output(_) => {
                record_hook_success(hooks, entry, elapsed_ms, params.telemetry, params.clock);
            }
        }
    }

    out
}

/// Converged result of [`run_before_capability`].
pub(crate) enum BeforeCapabilityOutcome {
    Proceed(Value),
    ShortCircuit { parts: Vec<Part>, is_error: bool },
    Denied { hook_id: String, reason: String },
    Failed { hook_id: String, reason: String },
    Cancelled,
}

/// Runs all [`HookPoint::BeforeCapability`] hooks before acquiring leases or executing a call.
pub(crate) async fn run_before_capability(
    hooks: &HookRegistry,
    mut payload: BeforeCapabilityPayload,
    bot_labels: &Arc<BTreeMap<String, String>>,
    cancel: &CancelToken,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
) -> BeforeCapabilityOutcome {
    let entries = hooks.snapshot_for(HookPoint::BeforeCapability);
    if entries.is_empty() {
        return BeforeCapabilityOutcome::Proceed(payload.args);
    }

    for entry in entries.iter() {
        let (outcome, elapsed_ms) = invoke_single_hook(
            entry,
            HookInput::BeforeCapability(payload.clone()),
            bot_labels,
            cancel,
        )
        .await;
        match outcome {
            SingleHookOutcome::Output(HookOutput::BeforeCapability(
                BeforeCapabilityVerdict::RewriteArgs { args },
            )) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
                payload.args = args;
            }
            SingleHookOutcome::Output(HookOutput::BeforeCapability(
                BeforeCapabilityVerdict::ShortCircuit { parts, is_error },
            )) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
                return BeforeCapabilityOutcome::ShortCircuit { parts, is_error };
            }
            SingleHookOutcome::Output(HookOutput::BeforeCapability(
                BeforeCapabilityVerdict::Deny { reason },
            )) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
                return BeforeCapabilityOutcome::Denied {
                    hook_id: entry.meta.hook_id.clone(),
                    reason,
                };
            }
            SingleHookOutcome::Cancelled => return BeforeCapabilityOutcome::Cancelled,
            SingleHookOutcome::Failed(reason) => {
                record_hook_failure(hooks, entry, &reason, elapsed_ms, telemetry, clock);
                if entry.meta.on_error == HookFailurePolicy::FailClosed {
                    return BeforeCapabilityOutcome::Failed {
                        hook_id: entry.meta.hook_id.clone(),
                        reason,
                    };
                }
            }
            SingleHookOutcome::Output(_) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
            }
        }
    }

    BeforeCapabilityOutcome::Proceed(payload.args)
}

/// Converged result of [`run_after_capability`].
pub(crate) enum AfterCapabilityOutcome {
    Resolved { parts: Vec<Part>, is_error: bool },
    Failed { hook_id: String, reason: String },
    Cancelled,
}

/// Runs all [`HookPoint::AfterCapability`] hooks prior to blob offloading and tape persistence.
pub(crate) async fn run_after_capability(
    hooks: &HookRegistry,
    mut payload: AfterCapabilityPayload,
    bot_labels: &Arc<BTreeMap<String, String>>,
    cancel: &CancelToken,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
) -> AfterCapabilityOutcome {
    let entries = hooks.snapshot_for(HookPoint::AfterCapability);
    if entries.is_empty() {
        return AfterCapabilityOutcome::Resolved {
            parts: payload.parts,
            is_error: payload.is_error,
        };
    }

    for entry in entries.iter() {
        let (outcome, elapsed_ms) = invoke_single_hook(
            entry,
            HookInput::AfterCapability(payload.clone()),
            bot_labels,
            cancel,
        )
        .await;
        match outcome {
            SingleHookOutcome::Output(HookOutput::AfterCapability(
                AfterCapabilityOutput::Replace { parts, is_error },
            )) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
                payload.parts = parts;
                if let Some(flag) = is_error {
                    payload.is_error = flag;
                }
            }
            SingleHookOutcome::Cancelled => return AfterCapabilityOutcome::Cancelled,
            SingleHookOutcome::Failed(reason) => {
                record_hook_failure(hooks, entry, &reason, elapsed_ms, telemetry, clock);
                if entry.meta.on_error == HookFailurePolicy::FailClosed {
                    return AfterCapabilityOutcome::Failed {
                        hook_id: entry.meta.hook_id.clone(),
                        reason,
                    };
                }
            }
            SingleHookOutcome::Output(_) => {
                record_hook_success(hooks, entry, elapsed_ms, telemetry, clock);
            }
        }
    }

    AfterCapabilityOutcome::Resolved {
        parts: payload.parts,
        is_error: payload.is_error,
    }
}
