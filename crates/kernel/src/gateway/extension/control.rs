// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetric Remote Bridge #3: [`RemoteControlNamespace`] forwarding `<namespace>.*` Control Plane
//! RPCs over `WS /v1/extension`.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use proto::wire::ExtensionServerFrame;
use proto::{SourceId, Value};
use tokio::sync::{mpsc, oneshot};

use super::REMOTE_CANCEL_SEND_TIMEOUT;
use super::pending::{PendingCallGuard, PendingCallTable, PendingEntry, PendingExtensionCalls};
use crate::error::{KernelError, Result};
use crate::gateway::control::{ControlContext, ControlNamespace};

const REMOTE_CONTROL_TIMEOUT: Duration = Duration::from_secs(60);

struct RemoteControlNamespace {
    namespace: String,
    source_id: SourceId,
    epoch: u64,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    table: Arc<PendingCallTable<Value>>,
    call_seq: Arc<AtomicU64>,
}

#[async_trait]
impl ControlNamespace for RemoteControlNamespace {
    async fn handle(&self, action: &str, payload: Value, ctx: ControlContext) -> Result<Value> {
        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed);
        let call_id = format!("ctrl_{}_{}", self.epoch, seq);
        let (tx, rx) = oneshot::channel();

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

        let timed = tokio::time::timeout(REMOTE_CONTROL_TIMEOUT, rx);
        match ctx.cancel.run_until_cancelled(timed).await {
            Some(Ok(Ok(result))) => {
                guard.disarm();
                result
            }
            Some(Ok(Err(_))) => {
                guard.disarm();
                Err(KernelError::ExtensionDisconnected {
                    source_id: self.source_id.clone(),
                    call_id,
                })
            }
            Some(Err(_)) => {
                let removed = self.table.remove_unconditional(&call_id);
                guard.disarm();
                if removed.is_some() {
                    let _ = tokio::time::timeout(
                        REMOTE_CANCEL_SEND_TIMEOUT,
                        self.outbound_tx
                            .send(ExtensionServerFrame::ControlCancel { call_id }),
                    )
                    .await;
                }
                Err(KernelError::ControlTimeout {
                    namespace: self.namespace.clone(),
                    action: action.to_owned(),
                    timeout_ms: u64::try_from(REMOTE_CONTROL_TIMEOUT.as_millis())
                        .unwrap_or(u64::MAX),
                })
            }
            None => {
                let removed = self.table.remove_unconditional(&call_id);
                guard.disarm();
                if removed.is_some() {
                    let _ = tokio::time::timeout(
                        REMOTE_CANCEL_SEND_TIMEOUT,
                        self.outbound_tx
                            .send(ExtensionServerFrame::ControlCancel { call_id }),
                    )
                    .await;
                }
                Err(KernelError::Cancelled)
            }
        }
    }
}

pub(super) fn build_remote_control_namespaces(
    source_id: &SourceId,
    epoch: u64,
    namespaces: Vec<String>,
    outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
    pending: &PendingExtensionCalls,
    call_seq: &Arc<AtomicU64>,
) -> Vec<(String, Arc<dyn ControlNamespace>)> {
    let mut unique = HashSet::with_capacity(namespaces.len());
    namespaces
        .into_iter()
        .filter(|ns| unique.insert(ns.clone()))
        .map(|namespace| {
            let remote = Arc::new(RemoteControlNamespace {
                namespace: namespace.clone(),
                source_id: source_id.clone(),
                epoch,
                outbound_tx: outbound_tx.clone(),
                table: Arc::clone(&pending.controls),
                call_seq: Arc::clone(call_seq),
            }) as Arc<dyn ControlNamespace>;
            (namespace, remote)
        })
        .collect()
}

pub(super) fn decode_remote_control_error(payload: &Value) -> KernelError {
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
        _ => KernelError::ControlFailed {
            namespace: "extension".to_owned(),
            action: "remote".to_owned(),
            message: msg,
        },
    }
}
