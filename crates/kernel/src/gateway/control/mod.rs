// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular Control Plane RPC router (`status`, `config.*`, `slot.*`, `state.*`, `secret.*`,
//! `timeline.*`, `inference.*`, `bot.*`, `skill.*`, `event.*`, `blob.*`, `metrics.*`, `usage.*`,
//! `trace.*`, `capability.*`, `hook.*`, `model.*`, `token.*`, `identity.*`, `pair.*`) plus
//! reserved-safe [`ControlNamespace`] extension dispatch.

mod auth;
mod authorize;
mod bot;
mod inference;
mod inference_limiter;
mod runtime;
mod secret;
mod skill;
mod slot;
mod state;
mod timeline;

use async_trait::async_trait;
pub use proto::permissions::{MAX_CONTROL_NAMESPACE_LEN, is_valid_control_namespace};
use proto::{Actor, Value};

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;

pub(super) use self::authorize::is_public_readonly_control_op;
pub(super) use self::inference_limiter::ExtensionInferenceLimiter;

/// Execution context passed to [`ControlNamespace::handle`], mirroring
/// [`crate::capability::InvokeContext`] and [`crate::hook::HookContext`].
#[derive(Clone)]
pub struct ControlContext {
    /// Unforgeable authenticated Control Plane caller (`Actor::Control` or `Actor::Extension`).
    pub actor: Actor,
    /// Cooperative cancellation token fired when the HTTP caller disconnects or cancels.
    pub cancel: CancelToken,
}

impl ControlContext {
    /// Creates a [`ControlContext`] from an authenticated caller [`Actor`] and [`CancelToken`].
    #[must_use]
    pub const fn new(actor: Actor, cancel: CancelToken) -> Self {
        Self { actor, cancel }
    }
}

impl std::fmt::Debug for ControlContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlContext")
            .field("actor", &self.actor)
            .field("cancelled", &self.cancel.is_cancelled())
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
    caller_token_id: &str,
    policy: &TokenPolicy,
    token_revoked: &CancelToken,
    cancel: &CancelToken,
    op: &str,
    payload: Value,
) -> Result<Value> {
    authorize::authorize_control_op(policy, op)?;

    match op {
        "status" | "config.get" | "config.patch" | "model.list" | "capability.list"
        | "hook.list" | "metrics.series" | "usage.list" | "usage.summary" | "trace.list"
        | "blob.head" | "blob.sweep" => runtime::dispatch(gw, op, payload).await,

        "slot.list" | "slot.put" | "slot.delete" => slot::dispatch(gw, policy, op, &payload).await,

        "state.get" | "state.set" | "state.cas" | "state.delete" | "state.scan" => {
            state::dispatch(gw, policy, op, &payload).await
        }

        "secret.get" | "secret.set" | "secret.cas" | "secret.delete" | "secret.list_keys" => {
            secret::dispatch(gw, policy, op, &payload).await
        }

        "timeline.submit" | "timeline.cancel" | "event.list" => {
            timeline::dispatch(gw, policy, op, &payload).await
        }

        "inference.generate" => {
            inference::dispatch(gw, policy, token_revoked, cancel, &payload).await
        }

        "bot.roster" | "bot.get" | "bot.query" | "bot.spawn" | "bot.patch" | "bot.talk"
        | "bot.stop" | "bot.close" => bot::dispatch(gw, policy, op, payload).await,

        "skill.list" | "skill.get" | "skill.put" | "skill.delete" => {
            skill::dispatch(gw, op, payload).await
        }

        "token.list"
        | "token.create"
        | "token.rotate"
        | "token.put"
        | "token.revoke"
        | "identity.get"
        | "identity.sign"
        | "identity.update_profile"
        | "pair.create"
        | "pair.list"
        | "pair.revoke" => auth::dispatch(gw, caller_token_id, policy, op, payload).await,

        other => {
            if let Some((namespace, action)) = other.split_once('.')
                && !action.is_empty()
                && let Some(handler) = gw.resolve_control_namespace(namespace)
            {
                let ctx = ControlContext::new(policy.to_actor(), cancel.clone());
                return handler.handle(action, payload, ctx).await;
            }
            Err(KernelError::InvalidArgument(format!(
                "unknown control operation '{other}'"
            )))
        }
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
