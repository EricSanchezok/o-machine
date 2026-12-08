// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-step concurrent capability batch executor (`execute_batch`) guaranteeing ordered
//! `Resource` lease safety, sliding `Heartbeat` idle watchdogs, and strict 1:1 `call_id` pairing.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use proto::capability::{CapabilityCall, InterruptPolicy};
use proto::event::{EventKind, Part};
use proto::hook::{AfterCapabilityPayload, BeforeCapabilityPayload};
use proto::policy::BotPolicy;
use proto::{Actor, Value};
use serde_json::json;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::capability::guard::run_with_idle_timeout;
use crate::capability::offload::{ReadBlobCapability, offload_oversized_parts};
use crate::capability::registry::{
    Caller, Capability, CapabilityRegistry, InvokeContext, ResolvedCapability,
};
use crate::capability::validate::{
    format_cancelled, format_detached, format_hook_denied, format_hook_failed, format_kernel_error,
    format_panic, format_parse_error, format_resolve_rejection, format_schema_errors,
    format_timeout_error,
};
use crate::clock::Clock;
use crate::error::KernelError;
use crate::hook::{
    AfterCapabilityOutcome, BeforeCapabilityOutcome, HookRegistry, empty_bot_labels,
    run_after_capability, run_before_capability,
};
use crate::store::BlobStore;
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry};

#[derive(Debug, Clone)]
struct CallOutcome {
    parts: Vec<Part>,
    is_error: bool,
    was_cancelled: bool,
}

/// Shared execution dependencies passed to [`execute_batch`].
#[derive(Clone, Copy)]
pub(crate) struct BatchDeps<'a> {
    pub(crate) registry: &'a Arc<CapabilityRegistry>,
    pub(crate) hooks: &'a Arc<HookRegistry>,
    pub(crate) blobs: &'a Arc<dyn BlobStore>,
    pub(crate) telemetry: &'a Arc<dyn Telemetry>,
    pub(crate) clock: &'a Arc<dyn Clock>,
    pub(crate) metrics: &'a Arc<RuntimeMetrics>,
    pub(crate) bot_policy: Option<&'a BotPolicy>,
    pub(crate) bot_labels: Option<&'a Arc<BTreeMap<String, String>>>,
    pub(crate) idle_timeout: Duration,
    pub(crate) max_inline_bytes: usize,
}

/// Converged result of executing a batch of [`CapabilityCall`]s in deterministic `0..calls.len()` order.
#[derive(Debug)]
pub(crate) struct BatchOutcome {
    /// `(EventKind::CapabilityResult, interrupted)` pairs aligned 1:1 with input `calls`.
    pub(crate) results: Vec<(EventKind, bool)>,
    /// `true` when every call in the batch returned an error or cancellation.
    pub(crate) all_errored: bool,
}

/// Executes all `calls` concurrently while guaranteeing every `call_id` receives a paired
/// `EventKind::CapabilityResult` in `0..calls.len()` order (zero orphan `tool_use` blocks).
// Source: Anthropic Messages Tool-Use Pairing Invariant — https://docs.anthropic.com/en/docs/build-with-claude/tool-use
// Derived: every persisted `tool_use` (`CapabilityCall`) must be followed by a matching `tool_result`
// (`CapabilityResult`), even when cancelled or errored mid-batch, to prevent permanent HTTP 400 rejection.
pub(crate) async fn execute_batch(
    deps: BatchDeps<'_>,
    calls: &[CapabilityCall],
    caller: &Caller,
    cancel: &CancelToken,
) -> BatchOutcome {
    if cancel.is_cancelled() {
        return cancelled_batch(calls);
    }

    let mut outcomes: Vec<Option<CallOutcome>> = vec![None; calls.len()];
    let mut task_indices: HashMap<tokio::task::Id, usize> = HashMap::with_capacity(calls.len());
    let mut set = JoinSet::new();
    let shared_policy = deps.bot_policy.map(|p| Arc::new(p.clone()));
    let shared_labels = deps
        .bot_labels
        .map_or_else(|| Arc::clone(empty_bot_labels()), Arc::clone);

    for (idx, call) in calls.iter().enumerate() {
        let resolved = match prevalidate_call(deps.registry, call, caller, deps.bot_policy) {
            Ok(resolved) => resolved,
            Err(diagnostic) => {
                outcomes[idx] = Some(failed_outcome(deps.metrics, diagnostic));
                continue;
            }
        };

        let registry = Arc::clone(deps.registry);
        let hooks = Arc::clone(deps.hooks);
        let telemetry = Arc::clone(deps.telemetry);
        let clock = Arc::clone(deps.clock);
        let metrics = Arc::clone(deps.metrics);
        let idle_timeout = deps.idle_timeout;
        let max_inline_bytes = deps.max_inline_bytes;
        let call_id = call.call_id.clone();
        let call_name = call.name.clone();
        let args = call.args.clone();
        let invoke_ctx = InvokeContext::new(caller.clone(), Arc::clone(deps.blobs), cancel.child())
            .with_bot_policy(shared_policy.clone())
            .with_bot_labels(Arc::clone(&shared_labels));

        let abort_handle = set.spawn(async move {
            let outcome = execute_call(
                CallDeps {
                    registry: &registry,
                    hooks: &hooks,
                    telemetry: &telemetry,
                    clock: &clock,
                    metrics: &metrics,
                    idle_timeout,
                    max_inline_bytes,
                },
                &call_id,
                &call_name,
                resolved,
                args,
                invoke_ctx,
            )
            .await;
            (idx, outcome)
        });
        task_indices.insert(abort_handle.id(), idx);
    }

    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, outcome)) => outcomes[idx] = Some(outcome),
            Err(join_err) => {
                if let Some(&idx) = task_indices.get(&join_err.id()) {
                    let call_name = &calls[idx].name;
                    let fallback = if join_err.is_panic() {
                        failed_outcome(deps.metrics, format_panic(call_name))
                    } else {
                        cancelled_outcome(call_name)
                    };
                    outcomes[idx] = Some(fallback);
                }
            }
        }
    }

    let step_cancelled = cancel.is_cancelled();
    let mut all_errored = true;
    let mut results = Vec::with_capacity(calls.len());

    for (idx, call) in calls.iter().enumerate() {
        let single = outcomes[idx]
            .take()
            .unwrap_or_else(|| cancelled_outcome(&call.name));
        if !single.is_error {
            all_errored = false;
        }
        let interrupted = single.was_cancelled && step_cancelled;
        results.push((
            EventKind::CapabilityResult {
                call_id: call.call_id.clone(),
                parts: single.parts,
                is_error: single.is_error,
            },
            interrupted,
        ));
    }

    BatchOutcome {
        results,
        all_errored,
    }
}

/// Runs the single pre-execution choke point: caller resolution (exposure + `BotPolicy`),
/// honest JSON-object parse error short-circuit, and precompiled JSON Schema validation.
fn prevalidate_call(
    registry: &CapabilityRegistry,
    call: &CapabilityCall,
    caller: &Caller,
    bot_policy: Option<&BotPolicy>,
) -> std::result::Result<ResolvedCapability, String> {
    let resolved = registry
        .resolve_for_caller(&call.name, caller, bot_policy)
        .map_err(|rejection| format_resolve_rejection(&rejection))?;

    if let Some(parse_err) = call.args_parse_error.as_deref() {
        return Err(format_parse_error(&call.name, parse_err));
    }

    if let Some(schema) = resolved.schema.as_deref()
        && let Err(issues) = schema.validate(&call.args)
    {
        return Err(format_schema_errors(&call.name, &issues));
    }

    Ok(resolved)
}

struct CallDeps<'a> {
    registry: &'a Arc<CapabilityRegistry>,
    hooks: &'a Arc<HookRegistry>,
    telemetry: &'a Arc<dyn Telemetry>,
    clock: &'a Arc<dyn Clock>,
    metrics: &'a Arc<RuntimeMetrics>,
    idle_timeout: Duration,
    max_inline_bytes: usize,
}

async fn execute_call(
    deps: CallDeps<'_>,
    call_id: &str,
    encoded_name: &str,
    resolved: ResolvedCapability,
    args: Value,
    ctx: InvokeContext,
) -> CallOutcome {
    let actor = ctx.caller.to_actor();
    let effective_args = match run_before_capability(
        deps.hooks,
        BeforeCapabilityPayload {
            actor: actor.clone(),
            call_id: call_id.to_owned(),
            name: encoded_name.to_owned(),
            args,
        },
        &ctx.bot_labels,
        &ctx.cancel,
        deps.telemetry.as_ref(),
        deps.clock.as_ref(),
    )
    .await
    {
        BeforeCapabilityOutcome::Proceed(next_args) => next_args,
        BeforeCapabilityOutcome::ShortCircuit { parts, is_error } => {
            return finalize_call_outcome(
                &deps,
                actor,
                call_id,
                encoded_name,
                parts,
                is_error,
                &ctx.bot_labels,
                ctx.blobs.as_ref(),
                &ctx.cancel,
            )
            .await;
        }
        BeforeCapabilityOutcome::Denied { hook_id, reason } => {
            return failed_outcome(
                deps.metrics,
                format_hook_denied(encoded_name, &hook_id, &reason),
            );
        }
        BeforeCapabilityOutcome::Failed { hook_id, reason } => {
            return failed_outcome(
                deps.metrics,
                format_hook_failed(encoded_name, &hook_id, &reason),
            );
        }
        BeforeCapabilityOutcome::Cancelled => return cancelled_outcome(encoded_name),
    };

    let lock_keys = resolved.capability.locks(&effective_args);
    let lease_guard = match deps
        .registry
        .acquire_leases_for_epoch(
            resolved.scope.as_ref(),
            resolved.epoch,
            &lock_keys,
            &ctx.cancel,
        )
        .await
    {
        Ok(guard) => guard,
        Err(KernelError::Cancelled) => return cancelled_outcome(encoded_name),
        Err(err) => {
            return failed_outcome(deps.metrics, format_kernel_error(encoded_name, &err));
        }
    };

    let policy = resolved.capability.spec().interrupt_policy;
    let blobs = Arc::clone(&ctx.blobs);
    let caller_cancel = ctx.cancel.clone();
    await_capability_execution(
        &deps,
        actor,
        call_id,
        encoded_name,
        resolved.capability,
        effective_args,
        lease_guard,
        policy,
        blobs,
        caller_cancel,
        ctx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn await_capability_execution(
    deps: &CallDeps<'_>,
    actor: Actor,
    call_id: &str,
    encoded_name: &str,
    capability: Arc<dyn Capability>,
    effective_args: Value,
    lease_guard: crate::capability::lease::ResourceLease,
    policy: InterruptPolicy,
    blobs: Arc<dyn BlobStore>,
    caller_cancel: CancelToken,
    ctx: InvokeContext,
) -> CallOutcome {
    let heartbeat = ctx.heartbeat.clone();
    let bot_labels = Arc::clone(&ctx.bot_labels);
    let child_cancel = match policy {
        InterruptPolicy::Cancel => caller_cancel.child(),
        InterruptPolicy::Atomic | InterruptPolicy::Detach => CancelToken::new(),
    };
    let invoke_ctx = InvokeContext {
        cancel: child_cancel.clone(),
        ..ctx
    };

    let mut join_handle = tokio::spawn(async move {
        let _lease = lease_guard;
        capability.invoke(effective_args, invoke_ctx).await
    });

    let watched = if policy == InterruptPolicy::Detach {
        let Some(res) = caller_cancel
            .run_until_cancelled(run_with_idle_timeout(
                deps.idle_timeout,
                &heartbeat,
                &mut join_handle,
            ))
            .await
        else {
            return detached_outcome(encoded_name);
        };
        res
    } else {
        run_with_idle_timeout(deps.idle_timeout, &heartbeat, &mut join_handle).await
    };

    match watched {
        Ok(Ok(Ok(output))) => {
            finalize_call_outcome(
                deps,
                actor,
                call_id,
                encoded_name,
                output.parts,
                output.is_error,
                &bot_labels,
                blobs.as_ref(),
                &caller_cancel,
            )
            .await
        }
        Ok(Ok(Err(KernelError::Cancelled))) => cancelled_outcome(encoded_name),
        Ok(Ok(Err(err))) => {
            finalize_call_outcome(
                deps,
                actor,
                call_id,
                encoded_name,
                vec![Part::text(format_kernel_error(encoded_name, &err))],
                true,
                &bot_labels,
                blobs.as_ref(),
                &caller_cancel,
            )
            .await
        }
        Ok(Err(join_err)) => {
            child_cancel.cancel();
            if join_err.is_panic() {
                deps.telemetry.record(TelemetryEntry::Trace {
                    kind: "capability.panicked".to_owned(),
                    payload: json!({ "capability": encoded_name }),
                    created_at: deps.clock.now_ms(),
                });
                failed_outcome(deps.metrics, format_panic(encoded_name))
            } else {
                cancelled_outcome(encoded_name)
            }
        }
        Err(_idle_timed_out) => {
            if policy != InterruptPolicy::Detach {
                child_cancel.cancel();
                join_handle.abort();
                let _ = join_handle.await;
            }
            record_timeout_outcome(deps, encoded_name)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn finalize_call_outcome(
    deps: &CallDeps<'_>,
    actor: Actor,
    call_id: &str,
    encoded_name: &str,
    raw_parts: Vec<Part>,
    raw_is_error: bool,
    bot_labels: &Arc<BTreeMap<String, String>>,
    blobs: &dyn BlobStore,
    cancel: &CancelToken,
) -> CallOutcome {
    let (parts, is_error) = match run_after_capability(
        deps.hooks,
        AfterCapabilityPayload {
            actor,
            call_id: call_id.to_owned(),
            name: encoded_name.to_owned(),
            parts: raw_parts,
            is_error: raw_is_error,
        },
        bot_labels,
        cancel,
        deps.telemetry.as_ref(),
        deps.clock.as_ref(),
    )
    .await
    {
        AfterCapabilityOutcome::Resolved { parts, is_error } => (parts, is_error),
        AfterCapabilityOutcome::Failed { hook_id, reason } => {
            return failed_outcome(
                deps.metrics,
                format_hook_failed(encoded_name, &hook_id, &reason),
            );
        }
        AfterCapabilityOutcome::Cancelled => return cancelled_outcome(encoded_name),
    };

    deps.metrics.record_capability_outcome(is_error);
    let bounded = if encoded_name == ReadBlobCapability::NAME {
        parts
    } else {
        offload_oversized_parts(
            parts,
            blobs,
            deps.telemetry.as_ref(),
            deps.clock.as_ref(),
            deps.max_inline_bytes,
        )
        .await
    };
    CallOutcome {
        parts: bounded,
        is_error,
        was_cancelled: false,
    }
}

fn record_timeout_outcome(deps: &CallDeps<'_>, encoded_name: &str) -> CallOutcome {
    let timeout_ms = u64::try_from(deps.idle_timeout.as_millis()).unwrap_or(u64::MAX);
    deps.telemetry.record(TelemetryEntry::Trace {
        kind: "capability.timeout".to_owned(),
        payload: json!({
            "capability": encoded_name,
            "idle_timeout_ms": timeout_ms,
        }),
        created_at: deps.clock.now_ms(),
    });
    failed_outcome(deps.metrics, format_timeout_error(encoded_name, timeout_ms))
}

fn cancelled_batch(calls: &[CapabilityCall]) -> BatchOutcome {
    let results = calls
        .iter()
        .map(|call| {
            (
                EventKind::CapabilityResult {
                    call_id: call.call_id.clone(),
                    parts: vec![Part::text(format_cancelled(&call.name))],
                    is_error: true,
                },
                true,
            )
        })
        .collect();
    BatchOutcome {
        results,
        all_errored: true,
    }
}

fn detached_outcome(encoded_name: &str) -> CallOutcome {
    CallOutcome {
        parts: vec![Part::text(format_detached(encoded_name))],
        is_error: true,
        was_cancelled: true,
    }
}

fn cancelled_outcome(encoded_name: &str) -> CallOutcome {
    CallOutcome {
        parts: vec![Part::text(format_cancelled(encoded_name))],
        is_error: true,
        was_cancelled: true,
    }
}

fn failed_outcome(metrics: &RuntimeMetrics, message: String) -> CallOutcome {
    metrics.record_capability_outcome(true);
    CallOutcome {
        parts: vec![Part::text(message)],
        is_error: true,
        was_cancelled: false,
    }
}
