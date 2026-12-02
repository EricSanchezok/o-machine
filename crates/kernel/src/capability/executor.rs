// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-step concurrent capability batch executor (`execute_batch`) guaranteeing ordered
//! `Resource` lease safety, sliding `Heartbeat` idle watchdogs, and strict 1:1 `call_id` pairing.

use std::sync::Arc;
use std::time::Duration;

use proto::Value;
use proto::capability::CapabilityCall;
use proto::event::{EventKind, Part};
use serde_json::json;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::capability::guard::run_with_idle_timeout;
use crate::capability::offload::offload_oversized_parts;
use crate::capability::registry::{
    Caller, Capability, CapabilityRegistry, InvokeContext, ResolvedCapability,
};
use crate::clock::Clock;
use crate::error::KernelError;
use crate::store::BlobStore;
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry};

#[derive(Debug, Clone)]
struct SingleCallOutcome {
    parts: Vec<Part>,
    is_error: bool,
    was_cancelled: bool,
}

/// Shared execution dependencies passed to [`execute_batch`].
#[derive(Clone, Copy)]
pub(crate) struct BatchExecParams<'a> {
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
pub(crate) struct BatchExecOutcome {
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
    params: BatchExecParams<'_>,
    calls: &[CapabilityCall],
    caller: &Caller,
    cancel: &CancelToken,
) -> BatchExecOutcome {
    if cancel.is_cancelled() {
        let results = calls
            .iter()
            .map(|c| {
                (
                    EventKind::CapabilityResult {
                        call_id: c.call_id.clone(),
                        parts: vec![Part::text("[cancelled]")],
                        is_error: true,
                    },
                    true,
                )
            })
            .collect();
        return BatchExecOutcome {
            results,
            all_errored: true,
        };
    }

    let mut outcomes: Vec<Option<SingleCallOutcome>> = vec![None; calls.len()];
    let mut set = JoinSet::new();

    for (idx, call) in calls.iter().enumerate() {
        match params.registry.resolve_for_caller(&call.name, caller) {
            Ok(resolved) => {
                let reg = Arc::clone(params.registry);
                let tel = Arc::clone(params.telemetry);
                let clk = Arc::clone(params.clock);
                let met = Arc::clone(params.metrics);
                let idle_timeout = params.idle_timeout;
                let max_inline_bytes = params.max_inline_bytes;
                let call_name = call.name.clone();
                let args = call.args.clone();
                let invoke_ctx =
                    InvokeContext::new(caller.clone(), Arc::clone(params.blobs), cancel.child());

                set.spawn(async move {
                    let out = execute_one(
                        ExecuteOneDeps {
                            registry: &reg,
                            telemetry: &tel,
                            clock: &clk,
                            metrics: &met,
                            idle_timeout,
                            max_inline_bytes,
                        },
                        &call_name,
                        resolved,
                        args,
                        invoke_ctx,
                    )
                    .await;
                    (idx, out)
                });
            }
            Err(err) => {
                outcomes[idx] = Some(failed_outcome(params.metrics, err.to_string()));
            }
        }
    }

    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, out)) => outcomes[idx] = Some(out),
            Err(join_err) => {
                let fallback = if join_err.is_panic() {
                    failed_outcome(
                        params.metrics,
                        "capability task panicked unexpectedly".to_owned(),
                    )
                } else {
                    cancelled_outcome()
                };
                if let Some(slot) = outcomes.iter_mut().find(|s| s.is_none()) {
                    *slot = Some(fallback);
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

    BatchExecOutcome {
        results,
        all_errored,
    }
}

struct ExecuteOneDeps<'a> {
    registry: &'a Arc<CapabilityRegistry>,
    telemetry: &'a Arc<dyn Telemetry>,
    clock: &'a Arc<dyn Clock>,
    metrics: &'a Arc<RuntimeMetrics>,
    idle_timeout: Duration,
    max_inline_bytes: usize,
}

async fn execute_one(
    deps: ExecuteOneDeps<'_>,
    encoded_name: &str,
    resolved: ResolvedCapability,
    args: Value,
    ctx: InvokeContext,
) -> SingleCallOutcome {
    let lock_keys = resolved.capability.locks(&args);
    let _lease_guard = match deps
        .registry
        .acquire_leases(resolved.scope.as_ref(), &lock_keys, &ctx.cancel)
        .await
    {
        Ok(guard) => guard,
        Err(KernelError::Cancelled) => return cancelled_outcome(),
        Err(err) => return failed_outcome(deps.metrics, err.to_string()),
    };

    let blobs = Arc::clone(&ctx.blobs);
    let heartbeat = ctx.heartbeat.clone();
    let child_cancel = ctx.cancel.child();
    let invoke_ctx = InvokeContext {
        cancel: child_cancel.clone(),
        ..ctx
    };
    let cap: Arc<dyn Capability> = resolved.capability;

    let mut join_handle = tokio::spawn(async move { cap.invoke(args, invoke_ctx).await });
    let watched = run_with_idle_timeout(deps.idle_timeout, &heartbeat, &mut join_handle).await;

    match watched {
        Ok(Ok(Ok(raw_parts))) => {
            deps.metrics.record_capability_outcome(false);
            let bounded = offload_oversized_parts(
                raw_parts,
                blobs.as_ref(),
                deps.telemetry.as_ref(),
                deps.clock.as_ref(),
                deps.max_inline_bytes,
            )
            .await;
            SingleCallOutcome {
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
            child_cancel.cancel();
            join_handle.abort();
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
    }
}

fn cancelled_outcome() -> SingleCallOutcome {
    SingleCallOutcome {
        parts: vec![Part::text("[cancelled]")],
        is_error: true,
        was_cancelled: true,
    }
}

fn failed_outcome(metrics: &RuntimeMetrics, msg: String) -> SingleCallOutcome {
    metrics.record_capability_outcome(true);
    SingleCallOutcome {
        parts: vec![Part::text(msg)],
        is_error: true,
        was_cancelled: false,
    }
}
