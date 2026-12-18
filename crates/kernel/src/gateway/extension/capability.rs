// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetric Remote Bridge #1: [`RemoteCapability`] forwarding capability calls over `WS /v1/extension`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::capability::{
    CapabilityGroup, CapabilitySpec, InterruptPolicy, encode_remote_capability_name,
};
use proto::event::Part;
use proto::wire::ExtensionServerFrame;
use proto::{CapabilityOutput, SourceId, Value};
use tokio::sync::{mpsc, oneshot};

use super::pending::{PendingCallGuard, PendingCallTable, PendingEntry, PendingExtensionCalls};
use super::{ActiveSourceGuard, REMOTE_CANCEL_SEND_TIMEOUT};
use crate::capability::{Capability, InvokeContext, RemoteCapabilityGroup, format_detached};
use crate::error::{KernelError, Result};

struct RemoteCapability {
    spec: CapabilitySpec,
    raw_group: String,
    source_id: SourceId,
    epoch: u64,
    supports_detach: bool,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    table: Arc<PendingCallTable<CapabilityOutput>>,
    active_foreground_upcalls: Arc<RwLock<HashMap<SourceId, usize>>>,
    call_seq: Arc<AtomicU64>,
}

#[async_trait]
impl Capability for RemoteCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput> {
        let _foreground_upcall_guard = matches!(ctx.caller, crate::capability::Caller::Foreground)
            .then(|| {
                ActiveSourceGuard::enter(
                    Arc::clone(&self.active_foreground_upcalls),
                    self.source_id.clone(),
                )
            });
        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed);
        let call_id = format!("cap_{}_{}", self.epoch, seq);
        let policy = self.spec.interrupt_policy;
        let (tx, rx) = oneshot::channel();

        self.table.insert(
            call_id.clone(),
            PendingEntry {
                source_id: self.source_id.clone(),
                epoch: self.epoch,
                heartbeat: Some(ctx.heartbeat.clone()),
                tx,
            },
        );
        let mut guard = PendingCallGuard::new(
            Arc::clone(&self.table),
            (policy != InterruptPolicy::Atomic).then(|| self.outbound_tx.clone()),
            |id| ExtensionServerFrame::CapabilityCancel { call_id: id },
            call_id.clone(),
        );

        let frame = ExtensionServerFrame::CapabilityInvoke {
            call_id: call_id.clone(),
            actor: ctx.caller.to_actor(),
            group: self.raw_group.clone(),
            name: self.spec.name.clone(),
            args,
            bot_labels: (*ctx.bot_labels).clone(),
            invocation_channel: ctx.invocation_channel,
        };
        match ctx
            .cancel
            .run_until_cancelled(self.outbound_tx.send(frame))
            .await
        {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                guard.suppress_cancel();
                return Err(KernelError::ExtensionDisconnected {
                    source_id: self.source_id.clone(),
                    call_id,
                });
            }
            None => {
                guard.suppress_cancel();
                return Err(KernelError::Cancelled);
            }
        }

        await_capability_response(self, call_id, policy, rx, &ctx, guard).await
    }
}

async fn await_capability_response(
    cap: &RemoteCapability,
    call_id: String,
    policy: InterruptPolicy,
    mut rx: oneshot::Receiver<Result<CapabilityOutput>>,
    ctx: &InvokeContext,
    mut guard: PendingCallGuard<CapabilityOutput>,
) -> Result<CapabilityOutput> {
    if policy == InterruptPolicy::Atomic {
        let res = rx.await.unwrap_or_else(|_| {
            Err(KernelError::ExtensionDisconnected {
                source_id: cap.source_id.clone(),
                call_id,
            })
        });
        guard.disarm();
        return res;
    }

    if policy == InterruptPolicy::Detach {
        return await_detachable_capability_response(cap, call_id, rx, ctx, guard).await;
    }

    if let Some(res) = ctx.cancel.run_until_cancelled(&mut rx).await {
        guard.disarm();
        res.unwrap_or_else(|_| {
            Err(KernelError::ExtensionDisconnected {
                source_id: cap.source_id.clone(),
                call_id,
            })
        })
    } else {
        let removed = cap.table.remove_unconditional(&call_id);
        guard.disarm();
        if removed.is_some() {
            let _ = tokio::time::timeout(
                REMOTE_CANCEL_SEND_TIMEOUT,
                cap.outbound_tx
                    .send(ExtensionServerFrame::CapabilityCancel { call_id }),
            )
            .await;
        }
        Err(KernelError::Cancelled)
    }
}

async fn await_detachable_capability_response(
    cap: &RemoteCapability,
    call_id: String,
    mut rx: oneshot::Receiver<Result<CapabilityOutput>>,
    ctx: &InvokeContext,
    mut guard: PendingCallGuard<CapabilityOutput>,
) -> Result<CapabilityOutput> {
    let mut detach_sent = false;
    loop {
        tokio::select! {
            biased;
            res = &mut rx => {
                guard.disarm();
                return res.unwrap_or_else(|_| {
                    Err(KernelError::ExtensionDisconnected {
                        source_id: cap.source_id.clone(),
                        call_id,
                    })
                });
            }
            () = ctx.cancel.cancelled() => {
                let removed = cap.table.remove_unconditional(&call_id);
                guard.disarm();
                if removed.is_some() {
                    let _ = tokio::time::timeout(
                        REMOTE_CANCEL_SEND_TIMEOUT,
                        cap.outbound_tx
                            .send(ExtensionServerFrame::CapabilityCancel { call_id }),
                    )
                    .await;
                }
                return Err(KernelError::Cancelled);
            }
            () = ctx.detach.cancelled(), if !detach_sent => {
                detach_sent = true;
                if cap.supports_detach {
                    let sent = tokio::time::timeout(
                        REMOTE_CANCEL_SEND_TIMEOUT,
                        cap.outbound_tx.send(ExtensionServerFrame::CapabilityDetach {
                            call_id: call_id.clone(),
                        }),
                    )
                    .await;
                    if !matches!(sent, Ok(Ok(()))) {
                        let _ = cap.table.remove_unconditional(&call_id);
                        guard.disarm();
                        return Err(KernelError::ExtensionDisconnected {
                            source_id: cap.source_id.clone(),
                            call_id,
                        });
                    }
                } else {
                    // Legacy v0.1.0 wire compatibility: never emit `CapabilityDetach` to an
                    // extension that did not negotiate `"capability_detach"`; detach passively
                    // without sending `CapabilityCancel` so the remote process keeps running.
                    let _ = cap.table.remove_unconditional(&call_id);
                    guard.disarm();
                    let encoded = encode_remote_capability_name(
                        &cap.source_id,
                        &cap.raw_group,
                        &cap.spec.name,
                    );
                    return Ok(CapabilityOutput::error(vec![Part::text(format_detached(
                        &encoded,
                    ))]));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_remote_capability_groups(
    source_id: &SourceId,
    epoch: u64,
    supports_detach: bool,
    prepared: Vec<(String, CapabilityGroup)>,
    outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
    pending: &PendingExtensionCalls,
    active_foreground_upcalls: &Arc<RwLock<HashMap<SourceId, usize>>>,
    call_seq: &Arc<AtomicU64>,
) -> Vec<RemoteCapabilityGroup> {
    prepared
        .into_iter()
        .map(|(namespaced_name, raw_group)| {
            let handlers: Vec<Arc<dyn Capability>> = raw_group
                .entries
                .iter()
                .map(|raw_spec| {
                    Arc::new(RemoteCapability {
                        spec: raw_spec.clone(),
                        raw_group: raw_group.name.clone(),
                        source_id: source_id.clone(),
                        epoch,
                        supports_detach,
                        outbound_tx: outbound_tx.clone(),
                        table: Arc::clone(&pending.capabilities),
                        active_foreground_upcalls: Arc::clone(active_foreground_upcalls),
                        call_seq: Arc::clone(call_seq),
                    }) as Arc<dyn Capability>
                })
                .collect();
            RemoteCapabilityGroup {
                namespaced_name,
                group: raw_group,
                handlers,
            }
        })
        .collect()
}
