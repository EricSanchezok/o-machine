// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-step concurrent capability batch executor (`execute_batch`) guaranteeing ordered
//! `Resource` lease safety, sliding `Heartbeat` idle watchdogs, and strict 1:1 `call_id` pairing.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use proto::Value;
use proto::capability::{CapabilityCall, InterruptPolicy};
use proto::event::{EventKind, Part};
use serde_json::json;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::capability::guard::run_with_idle_timeout;
use crate::capability::offload::{ReadBlobCapability, offload_oversized_parts};
use crate::capability::registry::{
    Caller, Capability, CapabilityRegistry, InvokeContext, ResolvedCapability,
};
use crate::clock::Clock;
use crate::error::KernelError;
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
    pub(crate) blobs: &'a Arc<dyn BlobStore>,
    pub(crate) telemetry: &'a Arc<dyn Telemetry>,
    pub(crate) clock: &'a Arc<dyn Clock>,
    pub(crate) metrics: &'a Arc<RuntimeMetrics>,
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

    for (idx, call) in calls.iter().enumerate() {
        match deps.registry.resolve_for_caller(&call.name, caller) {
            Ok(resolved) => {
                let registry = Arc::clone(deps.registry);
                let telemetry = Arc::clone(deps.telemetry);
                let clock = Arc::clone(deps.clock);
                let metrics = Arc::clone(deps.metrics);
                let idle_timeout = deps.idle_timeout;
                let max_inline_bytes = deps.max_inline_bytes;
                let call_name = call.name.clone();
                let args = call.args.clone();
                let invoke_ctx =
                    InvokeContext::new(caller.clone(), Arc::clone(deps.blobs), cancel.child());

                let abort_handle = set.spawn(async move {
                    let outcome = execute_call(
                        CallDeps {
                            registry: &registry,
                            telemetry: &telemetry,
                            clock: &clock,
                            metrics: &metrics,
                            idle_timeout,
                            max_inline_bytes,
                        },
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
            Err(err) => {
                outcomes[idx] = Some(failed_outcome(deps.metrics, err.to_string()));
            }
        }
    }

    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, outcome)) => outcomes[idx] = Some(outcome),
            Err(join_err) => {
                let fallback = if join_err.is_panic() {
                    failed_outcome(
                        deps.metrics,
                        "capability task panicked unexpectedly".to_owned(),
                    )
                } else {
                    cancelled_outcome()
                };
                if let Some(&idx) = task_indices.get(&join_err.id()) {
                    outcomes[idx] = Some(fallback);
                }
            }
        }
    }

    let step_cancelled = cancel.is_cancelled();
    let mut all_errored = true;
    let mut results = Vec::with_capacity(calls.len());

    for (idx, call) in calls.iter().enumerate() {
        let single = outcomes[idx].take().unwrap_or_else(cancelled_outcome);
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

struct CallDeps<'a> {
    registry: &'a Arc<CapabilityRegistry>,
    telemetry: &'a Arc<dyn Telemetry>,
    clock: &'a Arc<dyn Clock>,
    metrics: &'a Arc<RuntimeMetrics>,
    idle_timeout: Duration,
    max_inline_bytes: usize,
}

async fn execute_call(
    deps: CallDeps<'_>,
    encoded_name: &str,
    resolved: ResolvedCapability,
    args: Value,
    ctx: InvokeContext,
) -> CallOutcome {
    let lock_keys = resolved.capability.locks(&args);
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
        Err(KernelError::Cancelled) => return cancelled_outcome(),
        Err(err) => return failed_outcome(deps.metrics, err.to_string()),
    };

    let policy = resolved.capability.spec().interrupt_policy;
    let blobs = Arc::clone(&ctx.blobs);
    let heartbeat = ctx.heartbeat.clone();
    let caller_cancel = ctx.cancel.clone();
    let child_cancel = match policy {
        InterruptPolicy::Cancel => caller_cancel.child(),
        InterruptPolicy::Atomic | InterruptPolicy::Detach => CancelToken::new(),
    };
    let invoke_ctx = InvokeContext {
        cancel: child_cancel.clone(),
        ..ctx
    };
    let capability: Arc<dyn Capability> = resolved.capability;

    let mut join_handle = tokio::spawn(async move {
        let _lease = lease_guard;
        capability.invoke(args, invoke_ctx).await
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
            return detached_outcome();
        };
        res
    } else {
        run_with_idle_timeout(deps.idle_timeout, &heartbeat, &mut join_handle).await
    };

    match watched {
        Ok(Ok(Ok(raw_parts))) => {
            deps.metrics.record_capability_outcome(false);
            let bounded = if encoded_name == ReadBlobCapability::NAME {
                raw_parts
            } else {
                offload_oversized_parts(
                    raw_parts,
                    blobs.as_ref(),
                    deps.telemetry.as_ref(),
                    deps.clock.as_ref(),
                    deps.max_inline_bytes,
                )
                .await
            };
            CallOutcome {
                parts: bounded,
                is_error: false,
                was_cancelled: false,
            }
        }
        Ok(Ok(Err(KernelError::Cancelled))) => cancelled_outcome(),
        Ok(Ok(Err(err))) => failed_outcome(deps.metrics, err.to_string()),
        Ok(Err(join_err)) => {
            child_cancel.cancel();
            if join_err.is_panic() {
                deps.telemetry.record(TelemetryEntry::Trace {
                    kind: "capability.panicked".to_owned(),
                    payload: json!({ "capability": encoded_name }),
                    created_at: deps.clock.now_ms(),
                });
                failed_outcome(
                    deps.metrics,
                    format!("capability '{encoded_name}' panicked during execution"),
                )
            } else {
                cancelled_outcome()
            }
        }
        Err(_idle_timed_out) => {
            if policy != InterruptPolicy::Detach {
                child_cancel.cancel();
                join_handle.abort();
                let _ = join_handle.await;
            }
            record_timeout_outcome(&deps, encoded_name)
        }
    }
}

fn record_timeout_outcome(deps: &CallDeps<'_>, encoded_name: &str) -> CallOutcome {
    let timeout_ms = u64::try_from(deps.idle_timeout.as_millis()).unwrap_or(u64::MAX);
    let err = KernelError::CapabilityTimeout {
        name: encoded_name.to_owned(),
        timeout_ms,
    };
    deps.telemetry.record(TelemetryEntry::Trace {
        kind: "capability.timeout".to_owned(),
        payload: json!({
            "capability": encoded_name,
            "idle_timeout_ms": timeout_ms,
        }),
        created_at: deps.clock.now_ms(),
    });
    failed_outcome(deps.metrics, err.to_string())
}

fn cancelled_batch(calls: &[CapabilityCall]) -> BatchOutcome {
    let results = calls
        .iter()
        .map(|call| {
            (
                EventKind::CapabilityResult {
                    call_id: call.call_id.clone(),
                    parts: vec![Part::text("[cancelled]")],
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

fn detached_outcome() -> CallOutcome {
    CallOutcome {
        parts: vec![Part::text("[detached]")],
        is_error: true,
        was_cancelled: true,
    }
}

fn cancelled_outcome() -> CallOutcome {
    CallOutcome {
        parts: vec![Part::text("[cancelled]")],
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
