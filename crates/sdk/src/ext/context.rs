// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetric handler execution contexts ([`ExtensionCallContext`] and [`ExtensionSignalContext`])
//! supplied to [`super::ExtensionHandler`] callbacks.

use std::collections::BTreeMap;
use std::sync::Arc;

use gateway::{
    CancelToken, ControlCallMeta, ExtensionSender, OMachineClient, Result, SignalEmitReceipt,
    SignalEmitRequest,
};
use proto::{Actor, BotId, ExtensionConfigSnapshot, InvocationChannel, Value};

use super::config::LiveExtensionConfig;

#[derive(Clone, Copy)]
pub(super) enum CallKind {
    Capability,
    Hook,
    Control,
}

pub(super) struct CallContextInit {
    pub(super) call_id: String,
    pub(super) kind: CallKind,
    pub(super) actor: Option<Actor>,
    pub(super) bot_labels: BTreeMap<String, String>,
    pub(super) invocation_channel: InvocationChannel,
    pub(super) parent_signal_id: Option<String>,
    pub(super) cancel: CancelToken,
    pub(super) detach: CancelToken,
    pub(super) sender: ExtensionSender,
    pub(super) omachine: OMachineClient,
    pub(super) config: LiveExtensionConfig,
}

/// Execution context supplied to [`super::ExtensionHandler`] callbacks for a single Upcall invocation.
#[derive(Clone)]
pub struct ExtensionCallContext {
    call_id: String,
    kind: CallKind,
    actor: Option<Actor>,
    bot_labels: BTreeMap<String, String>,
    invocation_channel: InvocationChannel,
    parent_signal_id: Option<String>,
    cancel: CancelToken,
    detach: CancelToken,
    sender: ExtensionSender,
    omachine: OMachineClient,
    config: LiveExtensionConfig,
}

impl ExtensionCallContext {
    pub(super) fn new(init: CallContextInit) -> Self {
        Self {
            call_id: init.call_id,
            kind: init.kind,
            actor: init.actor,
            bot_labels: init.bot_labels,
            invocation_channel: init.invocation_channel,
            parent_signal_id: init.parent_signal_id,
            cancel: init.cancel,
            detach: init.detach,
            sender: init.sender,
            omachine: init.omachine,
            config: init.config,
        }
    }

    /// Returns the server-assigned correlation `call_id`.
    #[inline]
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Returns the unforgeable calling [`Actor`] injected by the kernel:
    /// - `Some(&Actor::Foreground | &Actor::Bot { .. })` for Upcall #1 (`Capability`).
    /// - `Some(&Actor)` for `BeforeInfer` / `BeforeCapability` / `AfterCapability` hooks, and
    ///   `None` for external channel ingestion (`BeforeInput`) (Upcall #3 `Hook`).
    /// - `Some(&Actor::Control { .. } | &Actor::Extension { .. })` for Upcall #5 (`Control`).
    #[inline]
    #[must_use]
    pub const fn actor(&self) -> Option<&Actor> {
        self.actor.as_ref()
    }

    /// Returns the invoking specialist [`BotId`] when this call originated from an [`Actor::Bot`].
    #[inline]
    #[must_use]
    pub const fn bot_id(&self) -> Option<&BotId> {
        match self.actor.as_ref() {
            Some(actor) => actor.bot_id(),
            None => None,
        }
    }

    /// Returns the authoritative read-only `Bot.labels` snapshot propagated by the kernel for
    /// specialist `Bot` capability and hook invocations (always empty for `Foreground`,
    /// `BeforeInput`, and `Control` upcalls).
    #[inline]
    #[must_use]
    pub const fn bot_labels(&self) -> &BTreeMap<String, String> {
        &self.bot_labels
    }

    /// Returns the execution channel through which this capability invocation arrived
    /// (`DirectTool` for LLM JSON tool calls inside a turn, or `CliBridge` for workspace `om-call`).
    #[inline]
    #[must_use]
    pub const fn invocation_channel(&self) -> InvocationChannel {
        self.invocation_channel
    }

    /// Returns the propagated causal custom signal ID when this Control RPC was invoked inside
    /// a `Signal -> Control -> Signal` reaction chain.
    #[inline]
    #[must_use]
    pub fn parent_signal_id(&self) -> Option<&str> {
        self.parent_signal_id.as_deref()
    }

    /// Returns the cooperative [`CancelToken`] fired when the server sends `*Cancel` or disconnects.
    #[inline]
    pub fn cancel(&self) -> &CancelToken {
        &self.cancel
    }

    /// Returns the cooperative detach [`CancelToken`] fired when the server sends
    /// `CapabilityDetach` for an `InterruptPolicy::Detach` capability so the handler can hand off
    /// work to background and return its normal handle payload without terminating the job.
    #[inline]
    pub fn detach(&self) -> &CancelToken {
        &self.detach
    }

    /// Returns the authenticated [`OMachineClient`] for invoking host Syscalls and blob uploads.
    #[inline]
    pub fn omachine(&self) -> &OMachineClient {
        &self.omachine
    }

    /// Returns the latest cached host-managed [`ExtensionConfigSnapshot`] in `O(1)`.
    #[inline]
    #[must_use]
    pub fn config(&self) -> Arc<ExtensionConfigSnapshot> {
        self.config.current()
    }

    /// Invokes a Control Plane RPC (including another extension's `<namespace>.<action>`),
    /// automatically propagating `parent_call_id` (when running inside an active `Control` Upcall)
    /// and any inherited `parent_signal_id` for cycle detection, cancel/deadline cascades, and
    /// cross-channel signal hop enforcement.
    pub async fn call_control(&self, op: &str, payload: Value) -> Result<Value> {
        self.omachine
            .control_ok_with_meta(op, payload, self.call_meta())
            .await
    }

    /// Emits a custom broadcast signal on the unified `SignalBus` via Control Plane `signal.emit`,
    /// automatically propagating any inherited `parent_signal_id` and `parent_call_id`.
    ///
    /// Requires the extension's `signal_emit` manifest permission to authorize the signal namespace.
    pub async fn emit_signal(
        &self,
        name: impl Into<String>,
        payload: Value,
    ) -> Result<SignalEmitReceipt> {
        self.omachine
            .signals()
            .emit_with_meta(
                &SignalEmitRequest {
                    name: name.into(),
                    payload,
                    parent_signal_id: self.parent_signal_id.clone(),
                },
                self.call_meta(),
            )
            .await
    }

    /// Emits a liveness heartbeat resetting the server's sliding idle timeout for this invocation.
    pub async fn progress(&self, message: Option<String>) -> Result<()> {
        match self.kind {
            CallKind::Capability => {
                self.sender
                    .send_capability_progress(self.call_id.clone(), message)
                    .await
            }
            CallKind::Hook => {
                self.sender
                    .send_hook_progress(self.call_id.clone(), message)
                    .await
            }
            CallKind::Control => Ok(()),
        }
    }

    fn call_meta(&self) -> ControlCallMeta {
        ControlCallMeta {
            parent_call_id: matches!(self.kind, CallKind::Control).then(|| self.call_id.clone()),
            parent_signal_id: self.parent_signal_id.clone(),
        }
    }
}

/// Execution context supplied to [`super::ExtensionHandler::on_signal`] callbacks.
///
/// Symmetric with [`ExtensionCallContext`]: exposes [`Self::cancel`] (fired immediately on
/// graceful shutdown or terminal disconnect) and propagates `parent_signal_id` across both
/// [`Self::emit_signal`] and [`Self::call_control`] (`Signal -> Control -> Signal` chains).
#[derive(Clone)]
pub struct ExtensionSignalContext {
    omachine: OMachineClient,
    cancel: CancelToken,
    parent_signal_id: Option<String>,
    config: LiveExtensionConfig,
}

impl ExtensionSignalContext {
    pub(super) const fn new(
        omachine: OMachineClient,
        cancel: CancelToken,
        parent_signal_id: Option<String>,
        config: LiveExtensionConfig,
    ) -> Self {
        Self {
            omachine,
            cancel,
            parent_signal_id,
            config,
        }
    }

    /// Returns the authenticated [`OMachineClient`] for host Syscalls and Control Plane APIs.
    #[inline]
    pub fn omachine(&self) -> &OMachineClient {
        &self.omachine
    }

    /// Returns the latest cached host-managed [`ExtensionConfigSnapshot`] in `O(1)`.
    #[inline]
    #[must_use]
    pub fn config(&self) -> Arc<ExtensionConfigSnapshot> {
        self.config.current()
    }

    /// Returns the cooperative [`CancelToken`] fired when the extension is shutting down or
    /// permanently disconnected, allowing long-running `on_signal` handlers to abort promptly.
    #[inline]
    pub fn cancel(&self) -> &CancelToken {
        &self.cancel
    }

    /// Returns the triggering custom signal's server-assigned ID when reacting to [`proto::signal::Signal::Custom`].
    #[inline]
    #[must_use]
    pub fn parent_signal_id(&self) -> Option<&str> {
        self.parent_signal_id.as_deref()
    }

    /// Emits a custom signal, automatically propagating `parent_signal_id` when reacting to
    /// [`proto::signal::Signal::Custom`].
    pub async fn emit_signal(
        &self,
        name: impl Into<String>,
        payload: Value,
    ) -> Result<SignalEmitReceipt> {
        self.omachine
            .signals()
            .emit_with_meta(
                &SignalEmitRequest {
                    name: name.into(),
                    payload,
                    parent_signal_id: self.parent_signal_id.clone(),
                },
                ControlCallMeta {
                    parent_call_id: None,
                    parent_signal_id: self.parent_signal_id.clone(),
                },
            )
            .await
    }

    /// Invokes any Control Plane RPC (including another extension's `<namespace>.<action>`)
    /// from within a signal handler, propagating `parent_signal_id` across the hop so downstream
    /// `signal.emit` calls stay bounded by `signal_max_hops`.
    pub async fn call_control(&self, op: &str, payload: Value) -> Result<Value> {
        self.omachine
            .control_ok_with_meta(
                op,
                payload,
                ControlCallMeta {
                    parent_call_id: None,
                    parent_signal_id: self.parent_signal_id.clone(),
                },
            )
            .await
    }
}
