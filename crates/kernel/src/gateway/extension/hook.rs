// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetric Remote Bridge #2: [`RemoteHook`] forwarding synchronous boundary hooks over
//! `WS /v1/extension` with `BeforeInput` re-entrancy tracking.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::SourceId;
use proto::hook::{HookInput, HookMeta, HookOutput, HookPoint};
use proto::wire::ExtensionServerFrame;
use tokio::sync::{mpsc, oneshot};

use super::pending::{PendingCallGuard, PendingCallTable, PendingEntry, PendingExtensionCalls};
use super::{ActiveSourceGuard, REMOTE_CANCEL_SEND_TIMEOUT};
use crate::error::{KernelError, Result};
use crate::hook::{Hook, HookContext};

struct RemoteHook {
    hook_id: String,
    point: HookPoint,
    allow_heartbeat: bool,
    source_id: SourceId,
    epoch: u64,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    table: Arc<PendingCallTable<HookOutput>>,
    active_before_input: Arc<RwLock<HashMap<SourceId, usize>>>,
    active_foreground_upcalls: Arc<RwLock<HashMap<SourceId, usize>>>,
    call_seq: Arc<AtomicU64>,
}

#[async_trait]
impl Hook for RemoteHook {
    async fn call(&self, input: HookInput, ctx: HookContext) -> Result<HookOutput> {
        let _reentrancy_guard = (self.point == HookPoint::BeforeInput).then(|| {
            ActiveSourceGuard::enter(
                Arc::clone(&self.active_before_input),
                self.source_id.clone(),
            )
        });
        let _foreground_upcall_guard =
            input
                .actor()
                .is_some_and(proto::Actor::is_foreground)
                .then(|| {
                    ActiveSourceGuard::enter(
                        Arc::clone(&self.active_foreground_upcalls),
                        self.source_id.clone(),
                    )
                });

        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed);
        let call_id = format!("hook_{}_{}", self.epoch, seq);
        let (tx, rx) = oneshot::channel();

        self.table.insert(
            call_id.clone(),
            PendingEntry {
                source_id: self.source_id.clone(),
                epoch: self.epoch,
                heartbeat: self.allow_heartbeat.then(|| ctx.heartbeat.clone()),
                tx,
            },
        );
        let mut guard = PendingCallGuard::new(
            Arc::clone(&self.table),
            Some(self.outbound_tx.clone()),
            |id| ExtensionServerFrame::HookCancel { call_id: id },
            call_id.clone(),
        );

        let frame = ExtensionServerFrame::HookInvoke {
            call_id: call_id.clone(),
            hook_id: self.hook_id.clone(),
            input,
            bot_labels: (*ctx.bot_labels).clone(),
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

        if let Some(res) = ctx.cancel.run_until_cancelled(rx).await {
            guard.disarm();
            let output = res.unwrap_or_else(|_| {
                Err(KernelError::ExtensionDisconnected {
                    source_id: self.source_id.clone(),
                    call_id: call_id.clone(),
                })
            })?;
            if output.point() != self.point {
                return Err(KernelError::HookFailed {
                    hook_id: self.hook_id.clone(),
                    message: format!(
                        "remote hook '{}' returned mismatched point '{}' (expected '{}')",
                        self.source_id,
                        output.point().as_str(),
                        self.point.as_str()
                    ),
                });
            }
            Ok(output)
        } else {
            let removed = self.table.remove_unconditional(&call_id);
            guard.disarm();
            if removed.is_some() {
                let _ = tokio::time::timeout(
                    REMOTE_CANCEL_SEND_TIMEOUT,
                    self.outbound_tx
                        .send(ExtensionServerFrame::HookCancel { call_id }),
                )
                .await;
            }
            Err(KernelError::Cancelled)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_remote_hooks(
    source_id: &SourceId,
    epoch: u64,
    hooks: Vec<HookMeta>,
    outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
    pending: &PendingExtensionCalls,
    active_before_input: &Arc<RwLock<HashMap<SourceId, usize>>>,
    active_foreground_upcalls: &Arc<RwLock<HashMap<SourceId, usize>>>,
    call_seq: &Arc<AtomicU64>,
) -> Vec<(HookMeta, Arc<dyn Hook>)> {
    hooks
        .into_iter()
        .map(|meta| {
            let remote = Arc::new(RemoteHook {
                hook_id: meta.hook_id.clone(),
                point: meta.point,
                allow_heartbeat: meta.allow_heartbeat,
                source_id: source_id.clone(),
                epoch,
                outbound_tx: outbound_tx.clone(),
                table: Arc::clone(&pending.hooks),
                active_before_input: Arc::clone(active_before_input),
                active_foreground_upcalls: Arc::clone(active_foreground_upcalls),
                call_seq: Arc::clone(call_seq),
            }) as Arc<dyn Hook>;
            (meta, remote)
        })
        .collect()
}
