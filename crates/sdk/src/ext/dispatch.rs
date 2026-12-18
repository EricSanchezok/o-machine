// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded concurrent Upcall dispatcher (`Capability`, `Hook`, `Control`) with non-blocking
//! admission shedding, cooperative cancellation (`*Cancel`), and per-call panic isolation.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use gateway::{CancelToken, ExtensionSender, OMachineClient, Result};
use proto::capability::format_capability_error;
use proto::event::Part;
use proto::hook::HookInput;
use proto::wire::ExtensionServerFrame;
use proto::{Actor, InvocationChannel, Value};
use tokio::sync::Semaphore;

use super::ExtensionHandler;
use super::config::LiveExtensionConfig;
use super::context::{CallContextInit, CallKind, ExtensionCallContext};

const MAX_CONCURRENT_SHED_REPLIES: usize = 64;

/// Bounded concurrent dispatcher for synchronous/RPC Upcalls (`Capability`, `Hook`, `Control`).
pub(super) struct UpcallDispatcher<H> {
    handler: Arc<H>,
    omachine: OMachineClient,
    sender: ExtensionSender,
    config: LiveExtensionConfig,
    inflight: InflightRegistry,
    exec_semaphore: Arc<Semaphore>,
    admission: Arc<Semaphore>,
    shed_semaphore: Arc<Semaphore>,
}

impl<H: ExtensionHandler> UpcallDispatcher<H> {
    pub(super) fn new(
        handler: Arc<H>,
        omachine: OMachineClient,
        sender: ExtensionSender,
        config: LiveExtensionConfig,
        max_concurrency: usize,
    ) -> Self {
        let exec_cap = max_concurrency.max(1);
        let max_queued = exec_cap.saturating_mul(2).max(16);
        let admission_cap = exec_cap.saturating_add(max_queued);
        Self {
            handler,
            omachine,
            sender,
            config,
            inflight: InflightRegistry::default(),
            exec_semaphore: Arc::new(Semaphore::new(exec_cap)),
            admission: Arc::new(Semaphore::new(admission_cap)),
            shed_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_SHED_REPLIES)),
        }
    }

    pub(super) fn dispatch_frame(&self, frame: ExtensionServerFrame) {
        match frame {
            ExtensionServerFrame::CapabilityInvoke {
                call_id,
                actor,
                group,
                name,
                args,
                bot_labels,
                invocation_channel,
            } => {
                self.spawn_upcall_job(UpcallJob::Capability {
                    call_id,
                    actor,
                    group,
                    name,
                    args,
                    bot_labels,
                    invocation_channel,
                });
            }
            ExtensionServerFrame::HookInvoke {
                call_id,
                hook_id,
                input,
                bot_labels,
            } => {
                self.spawn_upcall_job(UpcallJob::Hook {
                    call_id,
                    hook_id,
                    input,
                    bot_labels,
                });
            }
            ExtensionServerFrame::ControlInvoke {
                call_id,
                actor,
                namespace,
                action,
                payload,
                parent_signal_id,
            } => {
                self.spawn_upcall_job(UpcallJob::Control {
                    call_id,
                    actor,
                    namespace,
                    action,
                    payload,
                    parent_signal_id,
                });
            }
            ExtensionServerFrame::CapabilityDetach { call_id } => {
                self.inflight.detach_one(&call_id);
            }
            ExtensionServerFrame::CapabilityCancel { call_id }
            | ExtensionServerFrame::HookCancel { call_id }
            | ExtensionServerFrame::ControlCancel { call_id } => {
                self.inflight.cancel_one(&call_id);
            }
            ExtensionServerFrame::Registered { .. }
            | ExtensionServerFrame::Shutdown { .. }
            | ExtensionServerFrame::ConfigChanged { .. }
            | ExtensionServerFrame::Signal { .. }
            | ExtensionServerFrame::SignalLagged { .. } => {}
        }
    }

    pub(super) fn cancel_all(&self) {
        self.inflight.cancel_all();
    }

    fn spawn_upcall_job(&self, job: UpcallJob) {
        let Ok(admission_permit) = Arc::clone(&self.admission).try_acquire_owned() else {
            self.shed_overloaded(&job);
            return;
        };

        let call_id = job.call_id().to_owned();
        let kind = job.kind();
        let actor = job.actor();
        let bot_labels = job.bot_labels();
        let invocation_channel = job.invocation_channel();
        let parent_signal_id = job.parent_signal_id().map(str::to_owned);
        let (cancel, detach) = self.inflight.register(&call_id);
        let call_ctx = ExtensionCallContext::new(CallContextInit {
            call_id: call_id.clone(),
            kind,
            actor,
            bot_labels,
            invocation_channel,
            parent_signal_id,
            cancel: cancel.clone(),
            detach,
            sender: self.sender.clone(),
            omachine: self.omachine.clone(),
            config: self.config.clone(),
        });
        let handler = Arc::clone(&self.handler);
        let sender = self.sender.clone();
        let inflight = self.inflight.clone();
        let exec_semaphore = Arc::clone(&self.exec_semaphore);

        tokio::spawn(async move {
            let _admission = admission_permit;
            let _guard = InflightGuard {
                inflight,
                call_id: call_id.clone(),
            };
            let Some(Ok(_exec_permit)) = cancel
                .run_until_cancelled(exec_semaphore.acquire_owned())
                .await
            else {
                return;
            };

            let send_res = execute_upcall_job(job, handler, call_ctx, &sender).await;
            if let Err(err) = send_res {
                tracing::warn!(
                    call_id = %call_id,
                    error = %err,
                    "failed to deliver extension upcall response"
                );
            }
        });
    }

    fn shed_overloaded(&self, job: &UpcallJob) {
        let call_id = job.call_id().to_owned();
        let kind = job.kind();
        tracing::warn!(
            call_id = %call_id,
            "extension upcall admission queue saturated; shedding overload"
        );
        let Ok(shed_permit) = Arc::clone(&self.shed_semaphore).try_acquire_owned() else {
            return;
        };
        let sender = self.sender.clone();
        tokio::spawn(async move {
            let _permit = shed_permit;
            let _ = match kind {
                CallKind::Capability => {
                    sender
                        .send_capability_result(
                            call_id,
                            vec![Part::text(format_capability_error(
                                "overloaded",
                                "extension overloaded; retry later",
                            ))],
                            true,
                        )
                        .await
                }
                CallKind::Hook => {
                    sender
                        .send_hook_result(
                            call_id,
                            None,
                            Some("extension overloaded; retry later".to_owned()),
                        )
                        .await
                }
                CallKind::Control => {
                    sender
                        .send_control_error(
                            call_id,
                            "overloaded",
                            "extension upcall queue saturated; retry later",
                        )
                        .await
                }
            };
        });
    }
}

#[derive(Clone)]
struct InflightTokens {
    cancel: CancelToken,
    detach: CancelToken,
}

#[derive(Clone, Default)]
struct InflightRegistry {
    map: Arc<RwLock<HashMap<String, InflightTokens>>>,
}

impl InflightRegistry {
    fn register(&self, call_id: &str) -> (CancelToken, CancelToken) {
        let tokens = InflightTokens {
            cancel: CancelToken::new(),
            detach: CancelToken::new(),
        };
        self.map
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(call_id.to_owned(), tokens.clone());
        (tokens.cancel, tokens.detach)
    }

    fn detach_one(&self, call_id: &str) {
        // Keep the entry registered so a subsequent hard `CapabilityCancel` or disconnect
        // still cancels `tokens.cancel` while the handler is winding down.
        let tok = self
            .map
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(call_id)
            .map(|t| t.detach.clone());
        if let Some(tok) = tok {
            tok.cancel();
        }
    }

    fn cancel_one(&self, call_id: &str) {
        if let Some(tokens) = self
            .map
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(call_id)
        {
            tokens.cancel.cancel();
        }
    }

    fn remove(&self, call_id: &str) {
        self.map
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(call_id);
    }

    fn cancel_all(&self) {
        let tokens: Vec<InflightTokens> = self
            .map
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, tok)| tok)
            .collect();
        for tok in tokens {
            tok.cancel.cancel();
        }
    }
}

struct InflightGuard {
    inflight: InflightRegistry,
    call_id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.inflight.remove(&self.call_id);
    }
}

enum UpcallJob {
    Capability {
        call_id: String,
        actor: Actor,
        group: String,
        name: String,
        args: Value,
        bot_labels: BTreeMap<String, String>,
        invocation_channel: InvocationChannel,
    },
    Hook {
        call_id: String,
        hook_id: String,
        input: HookInput,
        bot_labels: BTreeMap<String, String>,
    },
    Control {
        call_id: String,
        actor: Actor,
        namespace: String,
        action: String,
        payload: Value,
        parent_signal_id: Option<String>,
    },
}

impl UpcallJob {
    fn call_id(&self) -> &str {
        match self {
            Self::Capability { call_id, .. }
            | Self::Hook { call_id, .. }
            | Self::Control { call_id, .. } => call_id,
        }
    }

    const fn kind(&self) -> CallKind {
        match self {
            Self::Capability { .. } => CallKind::Capability,
            Self::Hook { .. } => CallKind::Hook,
            Self::Control { .. } => CallKind::Control,
        }
    }

    fn actor(&self) -> Option<Actor> {
        match self {
            Self::Capability { actor, .. } | Self::Control { actor, .. } => Some(actor.clone()),
            Self::Hook { input, .. } => input.actor().cloned(),
        }
    }

    fn bot_labels(&self) -> BTreeMap<String, String> {
        match self {
            Self::Capability { bot_labels, .. } | Self::Hook { bot_labels, .. } => {
                bot_labels.clone()
            }
            Self::Control { .. } => BTreeMap::new(),
        }
    }

    const fn invocation_channel(&self) -> InvocationChannel {
        match self {
            Self::Capability {
                invocation_channel, ..
            } => *invocation_channel,
            Self::Hook { .. } | Self::Control { .. } => InvocationChannel::DirectTool,
        }
    }

    fn parent_signal_id(&self) -> Option<&str> {
        match self {
            Self::Control {
                parent_signal_id, ..
            } => parent_signal_id.as_deref(),
            Self::Capability { .. } | Self::Hook { .. } => None,
        }
    }
}

async fn execute_upcall_job<H: ExtensionHandler>(
    job: UpcallJob,
    handler: Arc<H>,
    call_ctx: ExtensionCallContext,
    sender: &ExtensionSender,
) -> Result<()> {
    match job {
        UpcallJob::Capability {
            call_id,
            actor: _,
            group,
            name,
            args,
            bot_labels: _,
            invocation_channel: _,
        } => dispatch_capability_job(call_id, group, name, args, handler, call_ctx, sender).await,
        UpcallJob::Hook {
            call_id,
            hook_id,
            input,
            bot_labels: _,
        } => {
            let res =
                tokio::spawn(async move { handler.invoke_hook(&hook_id, input, call_ctx).await })
                    .await;
            match res {
                Ok(Ok(output)) => sender.send_hook_result(call_id, Some(output), None).await,
                Ok(Err(err)) => {
                    sender
                        .send_hook_result(call_id, None, Some(err.message))
                        .await
                }
                Err(join_err) => {
                    tracing::error!(call_id = %call_id, error = %join_err, "hook handler panicked");
                    sender
                        .send_hook_result(
                            call_id,
                            None,
                            Some("extension hook handler panicked".to_owned()),
                        )
                        .await
                }
            }
        }
        UpcallJob::Control {
            call_id,
            actor: _,
            namespace,
            action,
            payload,
            parent_signal_id: _,
        } => {
            let res = tokio::spawn(async move {
                handler
                    .invoke_control(&namespace, &action, payload, call_ctx)
                    .await
            })
            .await;
            match res {
                Ok(Ok(val)) => sender.send_control_result(call_id, val).await,
                Ok(Err(err)) => {
                    sender
                        .send_control_error(call_id, &err.code, err.message)
                        .await
                }
                Err(join_err) => {
                    tracing::error!(call_id = %call_id, error = %join_err, "control handler panicked");
                    sender
                        .send_control_error(
                            call_id,
                            "control_failed",
                            "extension control handler panicked",
                        )
                        .await
                }
            }
        }
    }
}

async fn dispatch_capability_job<H: ExtensionHandler>(
    call_id: String,
    group: String,
    name: String,
    args: proto::Value,
    handler: Arc<H>,
    call_ctx: ExtensionCallContext,
    sender: &ExtensionSender,
) -> Result<()> {
    let res = tokio::spawn(async move {
        handler
            .invoke_capability(&group, &name, args, call_ctx)
            .await
    })
    .await;
    match res {
        Ok(Ok(output)) => {
            sender
                .send_capability_result(call_id, output.parts, output.is_error)
                .await
        }
        Ok(Err(err)) => {
            sender
                .send_capability_result(
                    call_id,
                    vec![Part::text(format_capability_error(&err.code, &err.message))],
                    true,
                )
                .await
        }
        Err(join_err) => {
            tracing::error!(call_id = %call_id, error = %join_err, "capability handler panicked");
            sender
                .send_capability_result(
                    call_id,
                    vec![Part::text(format_capability_error(
                        "internal_error",
                        "extension capability handler panicked",
                    ))],
                    true,
                )
                .await
        }
    }
}
