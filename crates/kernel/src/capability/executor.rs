// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-step concurrent capability batch executor (`execute_batch`) guaranteeing ordered
//! `Resource` lease safety, sliding `Heartbeat` idle watchdogs, and strict 1:1 `call_id` pairing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use proto::capability::{
    CapabilityCall, InterruptPolicy, InvocationChannel, KERNEL_CAPABILITY_READ_BLOB,
    resolve_lock_keys,
};
use proto::control::BotCapabilityInvokeResponse;
use proto::event::{EventKind, Part};
use proto::hook::{AfterCapabilityPayload, BeforeCapabilityPayload};
use proto::policy::BotPolicy;
use proto::{Actor, SourceId, Value};
use serde_json::json;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::capability::guard::run_with_idle_timeout;
use crate::capability::lease::Resource;
use crate::capability::offload::offload_oversized_parts;
use crate::capability::registry::{
    Caller, Capability, CapabilityRegistry, InvokeContext, ResolvedCapability,
};
use crate::capability::staging::{
    ExecutionMode, ResourceAccess, StagedAction, format_staged_receipt, resolve_scoped_access,
};
use crate::capability::validate::{
    format_cancelled, format_hook_denied, format_hook_failed, format_kernel_error, format_panic,
    format_parse_error, format_resolve_rejection, format_schema_errors, format_timeout_error,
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
    staged: bool,
    access: ResourceAccess,
    staged_action: Option<StagedAction>,
}

/// Per-batch interruption signals distinguishing hard turn abort (`hard_cancel`), `Urgent` step
/// preemption (`step_cancel`), and cooperative detach (`step_detach`, fired on `High` or `Urgent`).
#[derive(Clone)]
pub(crate) struct CallSignals {
    pub(crate) hard_cancel: CancelToken,
    pub(crate) step_cancel: CancelToken,
    pub(crate) step_detach: CancelToken,
}

impl CallSignals {
    fn single(cancel: &CancelToken) -> Self {
        Self {
            hard_cancel: cancel.child(),
            step_cancel: cancel.child(),
            step_detach: CancelToken::new(),
        }
    }

    fn tokens_for(&self, policy: InterruptPolicy) -> (CancelToken, CancelToken) {
        match policy {
            InterruptPolicy::Cancel => (self.step_cancel.child(), CancelToken::new()),
            InterruptPolicy::Detach => (self.hard_cancel.child(), self.step_detach.child()),
            InterruptPolicy::Atomic => (CancelToken::new(), CancelToken::new()),
        }
    }
}

/// Shared execution dependencies passed to [`execute_batch`] and [`execute_staged_action`].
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

/// Converged outcome for a single capability call inside a step batch.
#[derive(Debug)]
pub(crate) struct BatchCallOutcome {
    /// Paired `EventKind::CapabilityResult` payload (`call_id` matches the originating call).
    pub(crate) result: EventKind,
    /// `true` when the call was interrupted by step cancellation.
    pub(crate) interrupted: bool,
    /// `true` when the call was deferred into `StagedActionBuffer` under `ExecutionMode::Speculative`.
    pub(crate) staged: bool,
    /// Scoped resource access (`R^res`, `W^res`) resolved for this call.
    pub(crate) access: ResourceAccess,
    /// Deferred action payload populated iff `staged == true`.
    pub(crate) staged_action: Option<StagedAction>,
}

/// Converged result of executing a batch of [`CapabilityCall`]s in deterministic `0..calls.len()` order.
#[derive(Debug)]
pub(crate) enum BatchOutcome {
    /// Every call in the batch completed or was speculatively staged.
    Completed(Vec<BatchCallOutcome>),
    /// Under [`ExecutionMode::Speculative`], at least one valid call declared
    /// `CapabilityEffect::Immediate`. Zero calls were executed or staged so the host can acquire
    /// the execution lease and re-run the batch directly.
    ImmediateBarrier {
        /// Encoded tool names of the `Immediate` calls that triggered the barrier.
        immediate_names: Vec<String>,
    },
}

/// Executes all `calls` concurrently under `mode` while guaranteeing every `call_id` receives a
/// paired `EventKind::CapabilityResult` in `0..calls.len()` order (zero orphan `tool_use` blocks).
// Source: Anthropic Messages Tool-Use Pairing Invariant — https://docs.anthropic.com/en/docs/build-with-claude/tool-use
// Derived: every persisted `tool_use` (`CapabilityCall`) must be followed by a matching `tool_result`
// (`CapabilityResult`), even when cancelled or errored mid-batch, to prevent permanent HTTP 400 rejection.
pub(crate) async fn execute_batch(
    deps: BatchDeps<'_>,
    calls: &[CapabilityCall],
    caller: &Caller,
    mode: ExecutionMode,
    signals: &CallSignals,
) -> BatchOutcome {
    if signals.step_cancel.is_cancelled() {
        return BatchOutcome::Completed(cancelled_batch(calls));
    }

    let prevalidated: Vec<std::result::Result<ResolvedCapability, String>> = calls
        .iter()
        .map(|call| {
            prevalidate_call(
                deps.registry,
                call,
                caller,
                deps.bot_policy,
                InvocationChannel::DirectTool,
                None,
            )
        })
        .collect();

    if mode == ExecutionMode::Speculative {
        let immediate_names: Vec<String> = calls
            .iter()
            .zip(prevalidated.iter())
            .filter_map(|(call, res)| match res {
                Ok(resolved) if resolved.capability.spec().effect.is_immediate() => {
                    Some(call.name.clone())
                }
                _ => None,
            })
            .collect();
        if !immediate_names.is_empty() {
            return BatchOutcome::ImmediateBarrier { immediate_names };
        }
    }

    let mut outcomes: Vec<Option<CallOutcome>> = vec![None; calls.len()];
    let mut fallback_access: Vec<ResourceAccess> = vec![ResourceAccess::default(); calls.len()];
    let mut task_indices: HashMap<tokio::task::Id, usize> = HashMap::with_capacity(calls.len());
    let mut lock_frontiers: HashMap<Resource, watch::Receiver<bool>> = HashMap::new();
    let mut set = JoinSet::new();
    let shared_policy = deps.bot_policy.map(|p| Arc::new(p.clone()));
    let shared_labels = deps
        .bot_labels
        .map_or_else(|| Arc::clone(empty_bot_labels()), Arc::clone);

    for (idx, (call, pre)) in calls.iter().zip(prevalidated).enumerate() {
        let resolved = match pre {
            Ok(resolved) => resolved,
            Err(diagnostic) => {
                outcomes[idx] = Some(failed_outcome(deps.metrics, diagnostic));
                continue;
            }
        };

        let pre_access = resolve_scoped_access(
            resolved.scope.as_ref(),
            &resolved.capability.spec().effect,
            &call.args,
        );
        if mode == ExecutionMode::Speculative && resolved.capability.spec().effect.is_deferrable() {
            outcomes[idx] = Some(staged_call_outcome(call, pre_access));
            continue;
        }

        let (predecessors, done_signal) =
            chain_batch_lock_predecessors(&mut lock_frontiers, &resolved, &call.args);

        fallback_access[idx] = pre_access;
        let (call_cancel, call_detach) =
            signals.tokens_for(resolved.capability.spec().interrupt_policy);
        let invoke_ctx = InvokeContext::new(caller.clone(), Arc::clone(deps.blobs), call_cancel)
            .with_detach(call_detach)
            .with_bot_policy(shared_policy.clone())
            .with_bot_labels(Arc::clone(&shared_labels));
        let abort_handle = spawn_batch_call(
            &mut set,
            deps,
            idx,
            call,
            resolved,
            invoke_ctx,
            predecessors,
            done_signal,
        );
        task_indices.insert(abort_handle.id(), idx);
    }

    collect_batch_tasks(
        deps,
        calls,
        &mut set,
        &task_indices,
        &mut outcomes,
        &fallback_access,
    )
    .await;
    BatchOutcome::Completed(assemble_batch_outcomes(
        calls,
        outcomes,
        signals.step_cancel.is_cancelled(),
    ))
}

/// Executes one previously staged `Deferrable` [`StagedAction`] directly through the full
/// `prevalidate_call` → `BeforeCapability` → lease → `invoke` → `AfterCapability` pipeline.
pub(crate) async fn execute_staged_action(
    deps: BatchDeps<'_>,
    action: &StagedAction,
    caller: &Caller,
    cancel: &CancelToken,
) -> BatchCallOutcome {
    if cancel.is_cancelled() {
        return BatchCallOutcome {
            result: EventKind::CapabilityResult {
                call_id: action.call_id.clone(),
                parts: vec![Part::text(format_cancelled(&action.name))],
                is_error: true,
            },
            interrupted: true,
            staged: false,
            access: action.access.clone(),
            staged_action: None,
        };
    }

    let call = CapabilityCall::new(
        action.call_id.clone(),
        action.name.clone(),
        action.args.clone(),
    );
    let outcome = match prevalidate_call(
        deps.registry,
        &call,
        caller,
        deps.bot_policy,
        InvocationChannel::DirectTool,
        None,
    ) {
        Ok(resolved) => {
            let shared_policy = deps.bot_policy.map(|p| Arc::new(p.clone()));
            let shared_labels = deps
                .bot_labels
                .map_or_else(|| Arc::clone(empty_bot_labels()), Arc::clone);
            let signals = CallSignals::single(cancel);
            let (call_cancel, call_detach) =
                signals.tokens_for(resolved.capability.spec().interrupt_policy);
            let invoke_ctx =
                InvokeContext::new(caller.clone(), Arc::clone(deps.blobs), call_cancel)
                    .with_detach(call_detach)
                    .with_bot_policy(shared_policy)
                    .with_bot_labels(shared_labels);
            execute_call(
                CallDeps {
                    registry: deps.registry,
                    hooks: deps.hooks,
                    telemetry: deps.telemetry,
                    clock: deps.clock,
                    metrics: deps.metrics,
                    idle_timeout: deps.idle_timeout,
                    max_inline_bytes: deps.max_inline_bytes,
                },
                &action.call_id,
                &action.name,
                resolved,
                action.args.clone(),
                invoke_ctx,
            )
            .await
        }
        Err(diagnostic) => failed_outcome(deps.metrics, diagnostic),
    };

    let interrupted = outcome.was_cancelled && cancel.is_cancelled();
    BatchCallOutcome {
        result: EventKind::CapabilityResult {
            call_id: action.call_id.clone(),
            parts: outcome.parts,
            is_error: outcome.is_error,
        },
        interrupted,
        staged: false,
        access: outcome.access,
        staged_action: None,
    }
}

/// Monotonic synthetic `call_id` counter for out-of-turn `CliBridge` invocations so hooks and
/// telemetry receive a unique non-empty correlation ID without touching `EventStore`.
static NEXT_BRIDGE_CALL_ID: AtomicU64 = AtomicU64::new(1);

/// Hard inline-payload ceiling (`1 MiB`) for `CliBridge` (`capability.bot_invoke`) responses so
/// structured script outputs (such as terrain height grids) stream raw to `stdout` without
/// premature blob offloading while remaining well inside the `2 MiB` Control Plane frame limit.
pub(crate) const MAX_CLI_BRIDGE_INLINE_BYTES: usize = 1024 * 1024;

/// Executes one Bot capability directly through the canonical
/// `prevalidate_call(CliBridge)` → `BeforeCapability` → lease → `invoke` → `AfterCapability`
/// pipeline without appending polling noise onto `Timeline::Bot`.
pub(crate) async fn execute_bot_capability(
    deps: BatchDeps<'_>,
    capability_name: &str,
    args: Value,
    caller: &Caller,
    caller_source: Option<&SourceId>,
    cancel: &CancelToken,
) -> BotCapabilityInvokeResponse {
    if cancel.is_cancelled() {
        return BotCapabilityInvokeResponse {
            parts: vec![Part::text(format_cancelled(capability_name))],
            is_error: true,
        };
    }

    let seq = NEXT_BRIDGE_CALL_ID.fetch_add(1, Ordering::Relaxed);
    let call_id = format!("cli_bridge_{seq}");
    let call = CapabilityCall::new(call_id.clone(), capability_name.to_owned(), args);
    let outcome = match prevalidate_call(
        deps.registry,
        &call,
        caller,
        deps.bot_policy,
        InvocationChannel::CliBridge,
        caller_source,
    ) {
        Ok(resolved) => {
            let shared_policy = deps.bot_policy.map(|p| Arc::new(p.clone()));
            let shared_labels = deps
                .bot_labels
                .map_or_else(|| Arc::clone(empty_bot_labels()), Arc::clone);
            let signals = CallSignals::single(cancel);
            let (call_cancel, call_detach) =
                signals.tokens_for(resolved.capability.spec().interrupt_policy);
            let invoke_ctx =
                InvokeContext::new(caller.clone(), Arc::clone(deps.blobs), call_cancel)
                    .with_detach(call_detach)
                    .with_bot_policy(shared_policy)
                    .with_bot_labels(shared_labels)
                    .with_invocation_channel(InvocationChannel::CliBridge);
            execute_call(
                CallDeps {
                    registry: deps.registry,
                    hooks: deps.hooks,
                    telemetry: deps.telemetry,
                    clock: deps.clock,
                    metrics: deps.metrics,
                    idle_timeout: deps.idle_timeout,
                    max_inline_bytes: deps.max_inline_bytes.max(MAX_CLI_BRIDGE_INLINE_BYTES),
                },
                &call_id,
                capability_name,
                resolved,
                call.args,
                invoke_ctx,
            )
            .await
        }
        Err(diagnostic) => failed_outcome(deps.metrics, diagnostic),
    };

    BotCapabilityInvokeResponse {
        parts: outcome.parts,
        is_error: outcome.is_error,
    }
}

fn staged_call_outcome(call: &CapabilityCall, access: ResourceAccess) -> CallOutcome {
    let staged_action = StagedAction {
        call_id: call.call_id.clone(),
        name: call.name.clone(),
        args: call.args.clone(),
        access: access.clone(),
    };
    CallOutcome {
        parts: vec![Part::text(format_staged_receipt(&call.name))],
        is_error: false,
        was_cancelled: false,
        staged: true,
        access,
        staged_action: Some(staged_action),
    }
}

struct BatchLockSignal(Option<watch::Sender<bool>>);

impl Drop for BatchLockSignal {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(true);
        }
    }
}

/// Chains FIFO predecessor handles for calls sharing any resolved lock resource while leaving
/// lock-disjoint calls completely unconstrained and concurrent.
fn chain_batch_lock_predecessors(
    frontiers: &mut HashMap<Resource, watch::Receiver<bool>>,
    resolved: &ResolvedCapability,
    args: &Value,
) -> (Vec<watch::Receiver<bool>>, BatchLockSignal) {
    let lock_resources = resolve_batch_lock_resources(resolved, args);
    if lock_resources.is_empty() {
        return (Vec::new(), BatchLockSignal(None));
    }
    let mut predecessors = Vec::new();
    for res in &lock_resources {
        if let Some(prev) = frontiers.get(res) {
            predecessors.push(prev.clone());
        }
    }
    let (tx, rx) = watch::channel(false);
    for res in lock_resources {
        frontiers.insert(res, rx.clone());
    }
    (predecessors, BatchLockSignal(Some(tx)))
}

fn resolve_batch_lock_resources(resolved: &ResolvedCapability, args: &Value) -> BTreeSet<Resource> {
    let locks = &resolved.capability.spec().locks;
    if locks.is_empty() {
        return BTreeSet::new();
    }
    resolve_lock_keys(locks, args)
        .into_iter()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
        .map(|key| Resource {
            scope: resolved.scope.clone(),
            key,
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn spawn_batch_call(
    set: &mut JoinSet<(usize, CallOutcome)>,
    deps: BatchDeps<'_>,
    idx: usize,
    call: &CapabilityCall,
    resolved: ResolvedCapability,
    invoke_ctx: InvokeContext,
    predecessors: Vec<watch::Receiver<bool>>,
    done_signal: BatchLockSignal,
) -> tokio::task::AbortHandle {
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

    set.spawn(async move {
        let _done_guard = done_signal;
        for mut pred in predecessors {
            let waited = invoke_ctx
                .cancel
                .run_until_cancelled(pred.wait_for(|done| *done))
                .await;
            if waited.is_none() {
                return (idx, cancelled_outcome(&call_name));
            }
        }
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
    })
}

async fn collect_batch_tasks(
    deps: BatchDeps<'_>,
    calls: &[CapabilityCall],
    set: &mut JoinSet<(usize, CallOutcome)>,
    task_indices: &HashMap<tokio::task::Id, usize>,
    outcomes: &mut [Option<CallOutcome>],
    fallback_access: &[ResourceAccess],
) {
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, outcome)) => outcomes[idx] = Some(outcome),
            Err(join_err) => {
                if let Some(&idx) = task_indices.get(&join_err.id()) {
                    let call_name = &calls[idx].name;
                    let mut fallback = if join_err.is_panic() {
                        failed_outcome(deps.metrics, format_panic(call_name))
                    } else {
                        cancelled_outcome(call_name)
                    };
                    fallback.access = fallback_access[idx].clone();
                    outcomes[idx] = Some(fallback);
                }
            }
        }
    }
}

fn assemble_batch_outcomes(
    calls: &[CapabilityCall],
    mut outcomes: Vec<Option<CallOutcome>>,
    step_cancelled: bool,
) -> Vec<BatchCallOutcome> {
    let mut results = Vec::with_capacity(calls.len());
    for (idx, call) in calls.iter().enumerate() {
        let single = outcomes[idx]
            .take()
            .unwrap_or_else(|| cancelled_outcome(&call.name));
        let interrupted = single.was_cancelled && step_cancelled;
        results.push(BatchCallOutcome {
            result: EventKind::CapabilityResult {
                call_id: call.call_id.clone(),
                parts: single.parts,
                is_error: single.is_error,
            },
            interrupted,
            staged: single.staged,
            access: single.access,
            staged_action: single.staged_action,
        });
    }
    results
}

/// Runs the single pre-execution choke point: caller resolution (exposure + `BotPolicy` +
/// prerequisites + invocation channel), honest JSON-object parse error short-circuit, and
/// precompiled JSON Schema validation.
fn prevalidate_call(
    registry: &CapabilityRegistry,
    call: &CapabilityCall,
    caller: &Caller,
    bot_policy: Option<&BotPolicy>,
    channel: InvocationChannel,
    caller_source: Option<&SourceId>,
) -> std::result::Result<ResolvedCapability, String> {
    let resolved = registry
        .resolve_for_caller(&call.name, caller, bot_policy, channel, caller_source)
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

    let effective_access = resolve_scoped_access(
        resolved.scope.as_ref(),
        &resolved.capability.spec().effect,
        &effective_args,
    );
    let lock_keys = resolved.capability.locks(&effective_args);
    let lease_guard = match tokio::time::timeout(
        deps.idle_timeout,
        deps.registry.acquire_leases_for_epoch(
            resolved.scope.as_ref(),
            resolved.epoch,
            &lock_keys,
            &ctx.cancel,
        ),
    )
    .await
    {
        Ok(Ok(guard)) => guard,
        Ok(Err(KernelError::Cancelled)) => return cancelled_outcome(encoded_name),
        Ok(Err(err)) => {
            return failed_outcome(deps.metrics, format_kernel_error(encoded_name, &err));
        }
        Err(_) => {
            let timeout_ms = u64::try_from(deps.idle_timeout.as_millis()).unwrap_or(u64::MAX);
            return failed_outcome(deps.metrics, format_timeout_error(encoded_name, timeout_ms));
        }
    };

    let blobs = Arc::clone(&ctx.blobs);
    let mut outcome = await_capability_execution(
        &deps,
        actor,
        call_id,
        encoded_name,
        resolved.capability,
        effective_args,
        lease_guard,
        blobs,
        ctx,
    )
    .await;
    outcome.access = effective_access;
    outcome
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
    blobs: Arc<dyn BlobStore>,
    ctx: InvokeContext,
) -> CallOutcome {
    let heartbeat = ctx.heartbeat.clone();
    let bot_labels = Arc::clone(&ctx.bot_labels);
    let child_cancel = ctx.cancel.clone();

    let mut join_handle = tokio::spawn(async move {
        let _lease = lease_guard;
        capability.invoke(effective_args, ctx).await
    });

    let watched = run_with_idle_timeout(deps.idle_timeout, &heartbeat, &mut join_handle).await;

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
                &child_cancel,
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
                &child_cancel,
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
            child_cancel.cancel();
            join_handle.abort();
            let _ = join_handle.await;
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
    let bounded = if matches!(
        encoded_name,
        KERNEL_CAPABILITY_READ_BLOB | proto::capability::KERNEL_CAPABILITY_READ_SKILL
    ) {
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
        staged: false,
        access: ResourceAccess::default(),
        staged_action: None,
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

fn cancelled_batch(calls: &[CapabilityCall]) -> Vec<BatchCallOutcome> {
    calls
        .iter()
        .map(|call| BatchCallOutcome {
            result: EventKind::CapabilityResult {
                call_id: call.call_id.clone(),
                parts: vec![Part::text(format_cancelled(&call.name))],
                is_error: true,
            },
            interrupted: true,
            staged: false,
            access: ResourceAccess::default(),
            staged_action: None,
        })
        .collect()
}

fn cancelled_outcome(encoded_name: &str) -> CallOutcome {
    CallOutcome {
        parts: vec![Part::text(format_cancelled(encoded_name))],
        is_error: true,
        was_cancelled: true,
        staged: false,
        access: ResourceAccess::default(),
        staged_action: None,
    }
}

fn failed_outcome(metrics: &RuntimeMetrics, message: String) -> CallOutcome {
    metrics.record_capability_outcome(true);
    CallOutcome {
        parts: vec![Part::text(message)],
        is_error: true,
        was_cancelled: false,
        staged: false,
        access: ResourceAccess::default(),
        staged_action: None,
    }
}
