// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular Control Plane RPC router (`status`, `config.*`, `slot.*`, `state.*`, `secret.*`,
//! `timeline.*`, `inference.*`, `bot.*`, `skill.*`, `signal.*`, `event.*`, `blob.*`, `metrics.*`, `usage.*`,
//! `trace.*`, `capability.*`, `hook.*`, `model.*`, `token.*`, `identity.*`, `pair.*`) plus
//! reserved-safe [`ControlNamespace`] extension dispatch with multi-hop cancellation cascades,
//! deadline inheritance, and cross-channel `parent_signal_id` propagation.

mod auth;
mod authorize;
mod bot;
pub(super) mod catalog;
pub(super) mod ext;
mod inference;
mod inference_limiter;
mod runtime;
mod secret;
mod signal;
mod signal_guard;
mod skill;
mod slot;
mod state;
mod timeline;

use std::future::Future;

use async_trait::async_trait;
pub use proto::permissions::{MAX_CONTROL_NAMESPACE_LEN, is_valid_control_namespace};
use proto::wire::ControlRequest;
use proto::{Actor, PresentationFormats, SourceId, Value};
use tokio::time::Instant;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::AuthenticatedToken;

pub(super) use self::inference_limiter::ExtensionInferenceLimiter;
pub(super) use self::signal_guard::{
    SignalCausalTracker, SignalEmitLimiter, json_serialized_len_bounded,
};

/// Execution context passed to [`ControlNamespace::handle`], mirroring
/// [`crate::capability::InvokeContext`] and [`crate::hook::HookContext`].
#[derive(Clone)]
pub struct ControlContext {
    /// Unforgeable authenticated Control Plane caller (`Actor::Control` or `Actor::Extension`).
    pub actor: Actor,
    /// Cooperative cancellation token fired when the HTTP caller disconnects, cancels, has its
    /// token/session revoked, or an upstream multi-hop parent call cancels.
    pub cancel: CancelToken,
    /// Cross-extension Control Plane relay hop depth (`0` for top-level calls).
    pub(crate) hop: u8,
    /// Ordered call chain of active [`SourceId`]s leading into this invocation.
    pub(crate) call_chain: Vec<SourceId>,
    /// Inherited end-to-end deadline across multi-hop `A -> B -> C` Control RPCs.
    pub(crate) deadline: Option<Instant>,
    /// Optional parent custom signal ID propagated across `Signal -> Control -> Signal` bridges.
    pub(crate) parent_signal_id: Option<String>,
}

impl ControlContext {
    /// Creates a [`ControlContext`] from an authenticated caller [`Actor`] and [`CancelToken`].
    #[must_use]
    pub const fn new(actor: Actor, cancel: CancelToken) -> Self {
        Self {
            actor,
            cancel,
            hop: 0,
            call_chain: Vec::new(),
            deadline: None,
            parent_signal_id: None,
        }
    }

    pub(crate) fn with_chain(
        mut self,
        hop: u8,
        call_chain: Vec<SourceId>,
        deadline: Option<Instant>,
        parent_signal_id: Option<String>,
    ) -> Self {
        self.hop = hop;
        self.call_chain = call_chain;
        self.deadline = deadline;
        self.parent_signal_id = parent_signal_id;
        self
    }
}

impl std::fmt::Debug for ControlContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlContext")
            .field("actor", &self.actor)
            .field("cancelled", &self.cancel.is_cancelled())
            .field("hop", &self.hop)
            .field("call_chain", &self.call_chain)
            .field("has_deadline", &self.deadline.is_some())
            .field("parent_signal_id", &self.parent_signal_id)
            .finish()
    }
}

/// Extension handler mounted under a non-reserved `<namespace>.*` Control Plane prefix.
///
/// Authentication (`planes.control`), request size limits, and structured [`ControlResponse`]
/// error envelopes remain centralized in [`Gateway::handle_control`]. Implementations must never
/// hold strong `Arc<Gateway>` or `Arc<Kernel>` references to preserve runtime `Arc` acyclicity.
///
/// [`ControlResponse`]: proto::wire::ControlResponse
#[async_trait]
pub trait ControlNamespace: Send + Sync {
    /// Executes `action` (the suffix after `<namespace>.`) with JSON `payload` and [`ControlContext`].
    async fn handle(&self, action: &str, payload: Value, ctx: ControlContext) -> Result<Value>;
}

pub(super) async fn dispatch_control_op(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    cancel: &CancelToken,
    request: ControlRequest,
    formats: &PresentationFormats,
) -> Result<Value> {
    let op = request.op.as_str();
    let payload = request.payload;
    let parent_call_id = request.parent_call_id.as_deref();
    let parent_signal_id = request.parent_signal_id.as_deref();
    let policy = &caller.policy;
    authorize::authorize_control_op(gw, policy, op)?;

    match op {
        "status"
        | "config.get"
        | "config.patch"
        | "model.list"
        | "capability.list"
        | "capability.bot_list"
        | "capability.bot_invoke"
        | "control.list"
        | "hook.list"
        | "metrics.series"
        | "usage.list"
        | "usage.summary"
        | "trace.list"
        | "blob.head"
        | "blob.presign"
        | "blob.sweep" => runtime::dispatch(gw, caller, cancel, op, payload).await,

        "slot.list" | "slot.put" | "slot.delete" => slot::dispatch(gw, policy, op, &payload).await,

        "state.get" | "state.set" | "state.cas" | "state.delete" | "state.scan" => {
            state::dispatch(gw, policy, op, &payload).await
        }

        "secret.get" | "secret.set" | "secret.cas" | "secret.delete" | "secret.list_keys" => {
            secret::dispatch(gw, policy, op, &payload).await
        }

        "timeline.submit" | "timeline.cancel" | "timeline.context" | "timeline.compact"
        | "timeline.surface" | "timeline.channels" | "event.list" | "event.get"
        | "event.search" | "event.append" => {
            timeline::dispatch(gw, policy, cancel, parent_call_id, op, &payload, formats).await
        }

        "inference.generate" => {
            inference::dispatch(gw, policy, &caller.revoked, cancel, &payload).await
        }

        "bot.roster" | "bot.get" | "bot.query" | "bot.spawn" | "bot.patch" | "bot.talk"
        | "bot.stop" | "bot.close" => bot::dispatch(gw, policy, op, payload, formats).await,

        "skill.list" | "skill.get" | "skill.put" | "skill.delete" => {
            skill::dispatch(gw, op, payload).await
        }

        "signal.list" | "signal.emit" => {
            let inherited_signal = resolve_signal_context_from_call(
                gw,
                &policy.source_id,
                parent_call_id,
                parent_signal_id,
            )?;
            signal::dispatch(gw, policy, op, payload, inherited_signal.as_deref())
        }

        "token.whoami"
        | "token.list"
        | "token.create"
        | "token.rotate"
        | "token.put"
        | "token.revoke"
        | "identity.get"
        | "identity.sign"
        | "identity.update_profile"
        | "pair.create"
        | "pair.list"
        | "pair.revoke" => auth::dispatch(gw, caller, op, payload).await,

        op if op.starts_with("ext.") => dispatch_ext_op(gw, caller, cancel, op, payload).await,

        other => {
            dispatch_control_service_op(
                gw,
                caller,
                cancel,
                other,
                payload,
                parent_call_id,
                parent_signal_id,
            )
            .await
        }
    }
}

async fn dispatch_ext_op(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    cancel: &CancelToken,
    op: &str,
    payload: Value,
) -> Result<Value> {
    let policy = &caller.policy;
    let effective_cancel = cancel.child();
    let session_revoked = policy
        .extension
        .as_ref()
        .and_then(|_| gw.extension_session_revoked(&policy.source_id));
    if caller.revoked.is_cancelled()
        || session_revoked
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
    {
        effective_cancel.cancel();
        return Err(KernelError::Cancelled);
    }
    let ctx = ControlContext::new(policy.to_actor(), effective_cancel.clone());
    run_with_linked_cancel(
        &effective_cancel,
        &caller.revoked,
        session_revoked.as_ref(),
        None,
        ext::dispatch(gw, policy, op, payload, ctx),
    )
    .await
}

async fn dispatch_control_service_op(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    cancel: &CancelToken,
    op: &str,
    payload: Value,
    parent_call_id: Option<&str>,
    parent_signal_id: Option<&str>,
) -> Result<Value> {
    let Some((namespace, action)) = op.split_once('.') else {
        return Err(KernelError::InvalidArgument(format!(
            "unknown control operation '{op}'"
        )));
    };
    if action.is_empty() {
        return Err(KernelError::InvalidArgument(format!(
            "unknown control operation '{op}'"
        )));
    }
    let Some((handler, target_owner)) = gw.resolve_control_service_entry(namespace) else {
        return Err(KernelError::InvalidArgument(format!(
            "unknown control operation '{op}'"
        )));
    };
    let policy = &caller.policy;
    let chain = resolve_control_chain(
        gw,
        &policy.source_id,
        namespace,
        action,
        target_owner.as_ref(),
        parent_call_id,
        parent_signal_id,
    )?;
    let session_revoked = policy
        .extension
        .as_ref()
        .and_then(|_| gw.extension_session_revoked(&policy.source_id));
    let effective_cancel = cancel.child();
    if caller.revoked.is_cancelled()
        || session_revoked
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        || chain
            .parent_cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
    {
        effective_cancel.cancel();
        return Err(KernelError::Cancelled);
    }
    tracing::debug!(
        caller = %policy.source_id,
        op,
        hop = chain.hop,
        parent_call_id = ?parent_call_id,
        parent_signal_id = ?chain.parent_signal_id,
        "dispatching control service rpc"
    );
    let ctx = ControlContext::new(policy.to_actor(), effective_cancel.clone()).with_chain(
        chain.hop,
        chain.call_chain,
        chain.deadline,
        chain.parent_signal_id,
    );
    run_with_linked_cancel(
        &effective_cancel,
        &caller.revoked,
        session_revoked.as_ref(),
        chain.parent_cancel.as_ref(),
        handler.handle(action, payload, ctx),
    )
    .await
}

struct ResolvedControlChain {
    hop: u8,
    call_chain: Vec<SourceId>,
    parent_cancel: Option<CancelToken>,
    deadline: Option<Instant>,
    parent_signal_id: Option<String>,
}

fn resolve_control_chain(
    gw: &Gateway,
    caller_source: &SourceId,
    namespace: &str,
    action: &str,
    target_owner: Option<&SourceId>,
    parent_call_id: Option<&str>,
    req_parent_signal_id: Option<&str>,
) -> Result<ResolvedControlChain> {
    let normalized_req_signal = normalize_opt_signal_id(req_parent_signal_id)?;

    // Reject loopback self-calls immediately even without `parent_call_id` to prevent 60s self-deadlocks.
    if target_owner == Some(caller_source) {
        let chain = format!("{caller_source} -> {caller_source}");
        tracing::warn!(
            caller = %caller_source,
            namespace,
            action,
            chain = %chain,
            "rejected self-entrant extension control call"
        );
        return Err(KernelError::ControlCycleDetected { chain });
    }

    let Some(raw_pid) = parent_call_id else {
        return Ok(ResolvedControlChain {
            hop: 0,
            call_chain: vec![caller_source.clone()],
            parent_cancel: None,
            deadline: None,
            parent_signal_id: normalized_req_signal,
        });
    };
    let pid = raw_pid.trim();
    if pid.is_empty() {
        return Err(KernelError::InvalidArgument(
            "'parent_call_id' must not be empty".to_owned(),
        ));
    }
    let frame = gw.lookup_active_control_frame(pid).ok_or_else(|| {
        KernelError::InvalidArgument(format!("unknown or completed parent_call_id '{pid}'"))
    })?;
    if &frame.target_source != caller_source {
        return Err(KernelError::Unauthorized(format!(
            "caller '{caller_source}' is not authorized to propagate parent_call_id '{pid}'"
        )));
    }
    if Instant::now() >= frame.deadline {
        return Err(KernelError::ControlTimeout {
            namespace: namespace.to_owned(),
            action: action.to_owned(),
            timeout_ms: 0,
        });
    }
    let next_hop = frame.hop.saturating_add(1);
    let max_hops = gw.live_config.snapshot().control_max_hops;
    if next_hop > max_hops {
        tracing::warn!(
            caller = %caller_source,
            parent_call_id = pid,
            hop = next_hop,
            max_hops,
            "rejected cross-extension control call exceeding control_max_hops"
        );
        return Err(KernelError::ControlHopLimitExceeded { max_hops });
    }
    if let Some(target) = target_owner
        && frame.chain.contains(target)
    {
        let mut display: Vec<&str> = frame.chain.iter().map(SourceId::as_str).collect();
        display.push(target.as_str());
        let chain = display.join(" -> ");
        tracing::warn!(
            caller = %caller_source,
            parent_call_id = pid,
            chain = %chain,
            "rejected synchronous cross-extension control cycle"
        );
        return Err(KernelError::ControlCycleDetected { chain });
    }
    let merged_signal = merge_parent_signal_ids(frame.parent_signal_id, normalized_req_signal)?;
    Ok(ResolvedControlChain {
        hop: next_hop,
        call_chain: frame.chain,
        parent_cancel: Some(frame.cancel),
        deadline: Some(frame.deadline),
        parent_signal_id: merged_signal,
    })
}

fn resolve_signal_context_from_call(
    gw: &Gateway,
    caller_source: &SourceId,
    parent_call_id: Option<&str>,
    req_parent_signal_id: Option<&str>,
) -> Result<Option<String>> {
    let normalized_req = normalize_opt_signal_id(req_parent_signal_id)?;
    let Some(raw_pid) = parent_call_id else {
        return Ok(normalized_req);
    };
    let pid = raw_pid.trim();
    if pid.is_empty() {
        return Err(KernelError::InvalidArgument(
            "'parent_call_id' must not be empty".to_owned(),
        ));
    }
    let frame = gw.lookup_active_control_frame(pid).ok_or_else(|| {
        KernelError::InvalidArgument(format!("unknown or completed parent_call_id '{pid}'"))
    })?;
    if &frame.target_source != caller_source {
        return Err(KernelError::Unauthorized(format!(
            "caller '{caller_source}' is not authorized to propagate parent_call_id '{pid}'"
        )));
    }
    merge_parent_signal_ids(frame.parent_signal_id, normalized_req)
}

fn normalize_opt_signal_id(raw: Option<&str>) -> Result<Option<String>> {
    match raw {
        None => Ok(None),
        Some(val) => {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "'parent_signal_id' must not be empty".to_owned(),
                ));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

fn merge_parent_signal_ids(
    from_frame: Option<String>,
    from_req: Option<String>,
) -> Result<Option<String>> {
    match (from_frame, from_req) {
        (Some(f), Some(r)) if f != r => Err(KernelError::InvalidArgument(format!(
            "conflicting parent_signal_id '{r}' does not match active call causal signal '{f}'"
        ))),
        (Some(f), _) => Ok(Some(f)),
        (None, Some(r)) => Ok(Some(r)),
        (None, None) => Ok(None),
    }
}

/// Drives `fut` while cascading cancellation from `token_revoked`, optional `session_revoked`,
/// and optional `parent_cancel` into `effective_cancel` with zero background task spawns.
pub(super) async fn run_with_linked_cancel<T>(
    effective_cancel: &CancelToken,
    token_revoked: &CancelToken,
    session_revoked: Option<&CancelToken>,
    parent_cancel: Option<&CancelToken>,
    fut: impl Future<Output = T>,
) -> T {
    tokio::pin!(fut);
    let wait_any = async {
        tokio::select! {
            () = token_revoked.cancelled() => {}
            () = cancel_opt(session_revoked), if session_revoked.is_some() => {}
            () = cancel_opt(parent_cancel), if parent_cancel.is_some() => {}
        }
    };
    tokio::select! {
        biased;
        res = &mut fut => res,
        () = wait_any => {
            effective_cancel.cancel();
            fut.await
        }
    }
}

async fn cancel_opt(tok: Option<&CancelToken>) {
    match tok {
        Some(t) => t.cancelled().await,
        None => std::future::pending().await,
    }
}

pub(super) fn parse_time_window(payload: &Value) -> (i64, i64) {
    let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
    let end_ms = payload
        .get("end_ms")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    (start_ms, end_ms)
}

pub(super) fn parse_limit(payload: &Value, default: usize, max: usize) -> usize {
    payload
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
        .clamp(1, max)
}

pub(super) fn required_str<'a>(payload: &'a Value, field: &str) -> Result<&'a str> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| KernelError::InvalidArgument(format!("missing non-empty string '{field}'")))
}
