// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed boundary runners enforcing timeouts, `Heartbeat` extension, `CancelToken` preemption,
//! `FailOpen`/`FailClosed` isolation, and `Zone 3A` byte quotas across the four `HookPoint`s.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use proto::event::{Event, EventKind, Part};
use proto::hook::{
    AfterCapabilityOutput, AfterCapabilityPayload, BeforeCapabilityPayload,
    BeforeCapabilityVerdict, BeforeInferPayload, BeforeInputPayload, BeforeInputVerdict,
    HookFailurePolicy, HookInput, HookOutput, HookPoint,
};
use proto::{Actor, Value};
use serde_json::json;

use crate::cancel::{CancelToken, Heartbeat, run_with_idle_timeout};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::hook::registry::{HookRegistry, RegisteredHook};
use crate::hook::{HookContext, empty_bot_labels};
use crate::store::BotPolicy;
use crate::telemetry::{Telemetry, TelemetryEntry};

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
) -> SingleHookOutcome {
    if cancel.is_cancelled() {
        return SingleHookOutcome::Cancelled;
    }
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
                return SingleHookOutcome::Cancelled;
            }
            Some(Err(())) => {
                child_cancel.cancel();
                return SingleHookOutcome::Failed(format!(
                    "hook '{}' idle timed out after {}ms without heartbeat",
                    entry.meta.hook_id, entry.meta.timeout_ms
                ));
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
                return SingleHookOutcome::Cancelled;
            }
            Some(Err(_)) => {
                child_cancel.cancel();
                return SingleHookOutcome::Failed(format!(
                    "hook '{}' timed out after {}ms",
                    entry.meta.hook_id, entry.meta.timeout_ms
                ));
            }
            Some(Ok(res)) => res,
        }
    };

    match raw {
        Ok(output) if output.point() == expected_point => SingleHookOutcome::Output(output),
        Ok(output) => SingleHookOutcome::Failed(format!(
            "hook '{}' returned mismatched output point '{}' for '{}'",
            entry.meta.hook_id,
            output.point().as_str(),
            expected_point.as_str()
        )),
        Err(KernelError::Cancelled) => SingleHookOutcome::Cancelled,
        Err(err) => SingleHookOutcome::Failed(err.to_string()),
    }
}

fn record_hook_failure(
    entry: &RegisteredHook,
    reason: &str,
    telemetry: &dyn Telemetry,
    clock: &dyn Clock,
) {
    tracing::warn!(
        owner = %entry.owner.label(),
        hook_id = %entry.meta.hook_id,
        point = entry.meta.point.as_str(),
        policy = ?entry.meta.on_error,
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
        match invoke_single_hook(
            entry,
            HookInput::BeforeInput(payload.clone()),
            empty_bot_labels(),
            cancel,
        )
        .await
        {
            SingleHookOutcome::Output(HookOutput::BeforeInput(BeforeInputVerdict::Rewrite {
                parts,
                priority,
                meta,
            })) => {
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
                return Err(KernelError::InvalidArgument(format!(
                    "input rejected by hook '{}': {reason}",
                    entry.meta.hook_id
                )));
            }
            SingleHookOutcome::Cancelled => return Err(KernelError::Cancelled),
            SingleHookOutcome::Failed(reason) => {
                record_hook_failure(entry, &reason, telemetry, clock);
                if entry.meta.on_error == HookFailurePolicy::FailClosed {
                    return Err(KernelError::HookFailed {
                        hook_id: entry.meta.hook_id.clone(),
                        message: format!("fail_closed before_input hook failed: {reason}"),
                    });
                }
            }
            SingleHookOutcome::Output(_) => {}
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
    pub(crate) initial_events: &'a [Event],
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

    let trigger_parts: Vec<Part> = params
        .initial_events
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::User { parts } => Some(parts.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();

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
            trigger_parts: trigger_parts.clone(),
            now_ms: params.now_ms,
            remaining_bytes: remaining,
        };
        match invoke_single_hook(
            entry,
            HookInput::BeforeInfer(payload),
            params.bot_labels,
            params.cancel,
        )
        .await
        {
            SingleHookOutcome::Output(HookOutput::BeforeInfer(resp)) => {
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
                record_hook_failure(entry, &reason, params.telemetry, params.clock);
            }
            SingleHookOutcome::Output(_) => {}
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
        match invoke_single_hook(
            entry,
            HookInput::BeforeCapability(payload.clone()),
            bot_labels,
            cancel,
        )
        .await
        {
            SingleHookOutcome::Output(HookOutput::BeforeCapability(
                BeforeCapabilityVerdict::RewriteArgs { args },
            )) => {
                payload.args = args;
            }
            SingleHookOutcome::Output(HookOutput::BeforeCapability(
                BeforeCapabilityVerdict::ShortCircuit { parts, is_error },
            )) => {
                return BeforeCapabilityOutcome::ShortCircuit { parts, is_error };
            }
            SingleHookOutcome::Output(HookOutput::BeforeCapability(
                BeforeCapabilityVerdict::Deny { reason },
            )) => {
                return BeforeCapabilityOutcome::Denied {
                    hook_id: entry.meta.hook_id.clone(),
                    reason,
                };
            }
            SingleHookOutcome::Cancelled => return BeforeCapabilityOutcome::Cancelled,
            SingleHookOutcome::Failed(reason) => {
                record_hook_failure(entry, &reason, telemetry, clock);
                if entry.meta.on_error == HookFailurePolicy::FailClosed {
                    return BeforeCapabilityOutcome::Failed {
                        hook_id: entry.meta.hook_id.clone(),
                        reason,
                    };
                }
            }
            SingleHookOutcome::Output(_) => {}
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
        match invoke_single_hook(
            entry,
            HookInput::AfterCapability(payload.clone()),
            bot_labels,
            cancel,
        )
        .await
        {
            SingleHookOutcome::Output(HookOutput::AfterCapability(
                AfterCapabilityOutput::Replace { parts, is_error },
            )) => {
                payload.parts = parts;
                if let Some(flag) = is_error {
                    payload.is_error = flag;
                }
            }
            SingleHookOutcome::Cancelled => return AfterCapabilityOutcome::Cancelled,
            SingleHookOutcome::Failed(reason) => {
                record_hook_failure(entry, &reason, telemetry, clock);
                if entry.meta.on_error == HookFailurePolicy::FailClosed {
                    return AfterCapabilityOutcome::Failed {
                        hook_id: entry.meta.hook_id.clone(),
                        reason,
                    };
                }
            }
            SingleHookOutcome::Output(_) => {}
        }
    }

    AfterCapabilityOutcome::Resolved {
        parts: payload.parts,
        is_error: payload.is_error,
    }
}
