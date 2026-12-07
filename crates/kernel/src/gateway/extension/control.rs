// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetric Remote Bridge #3: [`RemoteControlNamespace`] forwarding `<namespace>.*` Control Plane
//! RPCs over `WS /v1/extension` with inherited deadlines, cascading cancellation, and causal
//! `parent_signal_id` propagation.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use proto::control::ControlServiceSpec;
use proto::wire::ExtensionServerFrame;
use proto::{SourceId, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::REMOTE_CANCEL_SEND_TIMEOUT;
use super::pending::{
    ActiveControlFrame, ActiveControlFrameGuard, PendingCallGuard, PendingCallTable, PendingEntry,
    PendingExtensionCalls,
};
use crate::error::{KernelError, Result};
use crate::gateway::control::{ControlContext, ControlNamespace};

const REMOTE_CONTROL_TIMEOUT: Duration = Duration::from_secs(60);

struct RemoteControlNamespace {
    namespace: String,
    source_id: SourceId,
    epoch: u64,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    table: Arc<PendingCallTable<(bool, Value)>>,
    control_frames: Arc<RwLock<HashMap<String, ActiveControlFrame>>>,
    call_seq: Arc<AtomicU64>,
}

#[async_trait]
impl ControlNamespace for RemoteControlNamespace {
    async fn handle(&self, action: &str, payload: Value, ctx: ControlContext) -> Result<Value> {
        let now = Instant::now();
        let deadline = ctx.deadline.unwrap_or(now + REMOTE_CONTROL_TIMEOUT);
        if now >= deadline {
            return Err(KernelError::ControlTimeout {
                namespace: self.namespace.clone(),
                action: action.to_owned(),
                timeout_ms: 0,
            });
        }
        let budget_ms =
            u64::try_from(deadline.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);

        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed);
        let call_id = format!("ctrl_{}_{}", self.epoch, seq);
        let (tx, rx) = oneshot::channel();

        let mut chain = ctx.call_chain;
        chain.push(self.source_id.clone());
        let _frame_guard = ActiveControlFrameGuard::insert(
            Arc::clone(&self.control_frames),
            call_id.clone(),
            ActiveControlFrame {
                target_source: self.source_id.clone(),
                epoch: self.epoch,
                hop: ctx.hop,
                chain,
                cancel: ctx.cancel.clone(),
                deadline,
                parent_signal_id: ctx.parent_signal_id.clone(),
            },
        );

        self.table.insert(
            call_id.clone(),
            PendingEntry {
                source_id: self.source_id.clone(),
                epoch: self.epoch,
                heartbeat: None,
                tx,
            },
        );
        let mut guard = PendingCallGuard::new(
            Arc::clone(&self.table),
            Some(self.outbound_tx.clone()),
            |id| ExtensionServerFrame::ControlCancel { call_id: id },
            call_id.clone(),
        );

        let frame = ExtensionServerFrame::ControlInvoke {
            call_id: call_id.clone(),
            actor: ctx.actor,
            namespace: self.namespace.clone(),
            action: action.to_owned(),
            payload,
            parent_signal_id: ctx.parent_signal_id,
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

        self.await_remote_control_result(
            action,
            call_id,
            rx,
            &ctx.cancel,
            deadline,
            budget_ms,
            &mut guard,
        )
        .await
    }
}

impl RemoteControlNamespace {
    #[allow(clippy::too_many_arguments)]
    async fn await_remote_control_result(
        &self,
        action: &str,
        call_id: String,
        rx: oneshot::Receiver<Result<(bool, Value)>>,
        cancel: &crate::cancel::CancelToken,
        deadline: Instant,
        budget_ms: u64,
        guard: &mut PendingCallGuard<(bool, Value)>,
    ) -> Result<Value> {
        let timed = tokio::time::timeout_at(deadline, rx);
        match cancel.run_until_cancelled(timed).await {
            Some(Ok(Ok(Ok((true, val))))) => {
                guard.disarm();
                Ok(val)
            }
            Some(Ok(Ok(Ok((false, err_payload))))) => {
                guard.disarm();
                Err(decode_remote_control_error(
                    &self.namespace,
                    action,
                    &err_payload,
                ))
            }
            Some(Ok(Ok(Err(err)))) => {
                guard.disarm();
                Err(err)
            }
            Some(Ok(Err(_))) => {
                guard.disarm();
                Err(KernelError::ExtensionDisconnected {
                    source_id: self.source_id.clone(),
                    call_id,
                })
            }
            Some(Err(_)) => {
                self.cancel_remote_call(&call_id, guard).await;
                Err(KernelError::ControlTimeout {
                    namespace: self.namespace.clone(),
                    action: action.to_owned(),
                    timeout_ms: budget_ms,
                })
            }
            None => {
                self.cancel_remote_call(&call_id, guard).await;
                Err(KernelError::Cancelled)
            }
        }
    }

    async fn cancel_remote_call(&self, call_id: &str, guard: &mut PendingCallGuard<(bool, Value)>) {
        let removed = self.table.remove_unconditional(call_id);
        guard.disarm();
        if removed.is_some() {
            let _ = tokio::time::timeout(
                REMOTE_CANCEL_SEND_TIMEOUT,
                self.outbound_tx.send(ExtensionServerFrame::ControlCancel {
                    call_id: call_id.to_owned(),
                }),
            )
            .await;
        }
    }
}

pub(super) fn build_remote_control_services(
    source_id: &SourceId,
    epoch: u64,
    services: Vec<ControlServiceSpec>,
    outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
    pending: &PendingExtensionCalls,
    call_seq: &Arc<AtomicU64>,
) -> Vec<(ControlServiceSpec, Arc<dyn ControlNamespace>)> {
    services
        .into_iter()
        .map(|spec| {
            let remote = Arc::new(RemoteControlNamespace {
                namespace: spec.namespace.clone(),
                source_id: source_id.clone(),
                epoch,
                outbound_tx: outbound_tx.clone(),
                table: Arc::clone(&pending.controls),
                control_frames: Arc::clone(&pending.control_frames),
                call_seq: Arc::clone(call_seq),
            }) as Arc<dyn ControlNamespace>;
            (spec, remote)
        })
        .collect()
}

fn decode_remote_control_error(namespace: &str, action: &str, payload: &Value) -> KernelError {
    let msg = payload
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("remote extension control error")
        .to_owned();
    match payload.get("code").and_then(Value::as_str) {
        Some("invalid_argument") => KernelError::InvalidArgument(msg),
        Some("unauthorized") => KernelError::Unauthorized(msg),
        Some("not_found") => KernelError::NotFound(msg),
        Some("capability_not_found") => KernelError::CapabilityNotFound { name: msg },
        Some("cancelled") => KernelError::Cancelled,
        Some("overloaded") => KernelError::ControlOverloaded {
            namespace: namespace.to_owned(),
            action: action.to_owned(),
            message: msg,
        },
        _ => KernelError::ControlFailed {
            namespace: namespace.to_owned(),
            action: action.to_owned(),
            message: msg,
        },
    }
}
