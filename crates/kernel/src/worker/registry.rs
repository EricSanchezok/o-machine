// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Copy-on-write `CapabilityRegistry`, universal `Capability` trait, and epoch-safe remote routing.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::event::{Part, Source};
use proto::wire::{CapabilityInbound, CapabilityOutbound};
use proto::{JobId, SourceId, Value};
use tokio::sync::{mpsc, oneshot};

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::store::BlobStore;
use crate::telemetry::RuntimeMetrics;
use crate::worker::lease::{LeaseManager, interpolate_locks};

/// Execution context passed to [`Capability::invoke`].
#[derive(Clone)]
pub struct InvokeContext {
    /// `None` when invoked directly by Foreground; `Some(job_id)` inside a background `Job`.
    pub job_id: Option<JobId>,
    /// Originating conversation `Source`, if any.
    pub source: Option<Source>,
    /// Shared binary asset store.
    pub blobs: Arc<dyn BlobStore>,
    /// Cooperative cancellation token for this invocation.
    pub cancel: CancelToken,
}

impl std::fmt::Debug for InvokeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvokeContext")
            .field("job_id", &self.job_id)
            .field("source", &self.source)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

/// Universal capability execution interface for built-ins, local plugins, MCP tools, and remote nodes.
#[async_trait]
pub trait Capability: Send + Sync {
    /// Returns the declarative specification of this capability.
    fn spec(&self) -> &CapabilitySpec;

    /// Computes local lock keys for `args` (defaults to interpolating `{field}` templates in `spec().locks`).
    fn locks(&self, args: &Value) -> Vec<String> {
        interpolate_locks(&self.spec().locks, args)
    }

    /// Executes the capability with validated JSON arguments and runtime context.
    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CapabilityKey {
    scope: Option<SourceId>,
    name: String,
}

struct PendingRemoteCall {
    source_id: SourceId,
    epoch: u64,
    policy: InterruptPolicy,
    tx: oneshot::Sender<Result<Vec<Part>>>,
}

struct RemoteCapability {
    spec: CapabilitySpec,
    source_id: SourceId,
    epoch: u64,
    inbound_tx: mpsc::Sender<CapabilityInbound>,
    pending: Arc<RwLock<HashMap<String, PendingRemoteCall>>>,
    next_seq: Arc<std::sync::atomic::AtomicU64>,
}

#[async_trait]
impl Capability for RemoteCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>> {
        let seq = self
            .next_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let call_id = format!("rcall_{}_{}", self.epoch, seq);
        let policy = self.spec.interrupt_policy;
        let (tx, rx) = oneshot::channel();

        if policy != InterruptPolicy::Detach {
            let mut map = self
                .pending
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(
                call_id.clone(),
                PendingRemoteCall {
                    source_id: self.source_id.clone(),
                    epoch: self.epoch,
                    policy,
                    tx,
                },
            );
        }

        let send_res = self
            .inbound_tx
            .send(CapabilityInbound::Invoke {
                call_id: call_id.clone(),
                name: self.spec.name.clone(),
                args,
            })
            .await;

        if send_res.is_err() {
            let mut map = self
                .pending
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.remove(&call_id);
            return Err(KernelError::CapabilityDisconnected {
                source_id: self.source_id.clone(),
                call_id,
            });
        }

        if policy == InterruptPolicy::Detach {
            return Ok(vec![Part::text(format!(
                "detached remote call '{call_id}' on '{}'",
                self.source_id
            ))]);
        }

        match policy {
            InterruptPolicy::Atomic => {
                // Atomic policy runs to completion unless the remote node disconnects.
                rx.await.unwrap_or_else(|_| {
                    Err(KernelError::CapabilityDisconnected {
                        source_id: self.source_id.clone(),
                        call_id,
                    })
                })
            }
            InterruptPolicy::Cancel | InterruptPolicy::Detach => {
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        let removed = self
                            .pending
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(&call_id);
                        if removed.is_some() {
                            let _ = self.inbound_tx.try_send(CapabilityInbound::Cancel { call_id });
                        }
                        Err(KernelError::Cancelled)
                    }
                    res = rx => {
                        res.unwrap_or_else(|_| Err(KernelError::CapabilityDisconnected {
                            source_id: self.source_id.clone(),
                            call_id,
                        }))
                    }
                }
            }
        }
    }
}

struct RegistryState {
    entries: HashMap<CapabilityKey, (Option<u64>, Arc<dyn Capability>)>,
    node_epochs: HashMap<SourceId, u64>,
    snapshot: Arc<[CapabilitySpec]>,
    next_epoch: u64,
}

impl Default for RegistryState {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            node_epochs: HashMap::new(),
            snapshot: Arc::from([]),
            next_epoch: 0,
        }
    }
}

impl RegistryState {
    fn rebuild_snapshot(&mut self) {
        let mut specs: Vec<CapabilitySpec> = self
            .entries
            .values()
            .map(|(_, cap)| cap.spec().clone())
            .collect();
        specs.sort_by(|a, b| a.scope.cmp(&b.scope).then_with(|| a.name.cmp(&b.name)));
        self.snapshot = Arc::from(specs);
    }
}

/// Active Capability Plane session handle returned when a remote capability node connects.
///
/// Dropping or calling [`CapabilitySession::disconnect`] cleans up only that connection epoch's
/// capabilities, leases, and in-flight calls without clobbering a newer reconnected session.
pub struct CapabilitySession {
    registry: Arc<CapabilityRegistry>,
    source_id: SourceId,
    epoch: u64,
    closed: bool,
}

impl std::fmt::Debug for CapabilitySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapabilitySession")
            .field("source_id", &self.source_id)
            .field("epoch", &self.epoch)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl CapabilitySession {
    /// Returns the authenticated [`SourceId`] bound to this remote capability session.
    #[inline]
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Returns the monotonic epoch assigned to this connection.
    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Explicitly disconnects this remote capability session and cleans up its epoch state.
    pub fn disconnect(mut self) {
        self.closed = true;
        self.registry
            .disconnect_remote_epoch(&self.source_id, self.epoch);
    }
}

impl Drop for CapabilitySession {
    fn drop(&mut self) {
        if !self.closed {
            self.registry
                .disconnect_remote_epoch(&self.source_id, self.epoch);
        }
    }
}

/// Copy-on-write online capability directory and scoped `Resource` lease coordinator.
pub struct CapabilityRegistry {
    state: RwLock<RegistryState>,
    leases: LeaseManager,
    metrics: Arc<RuntimeMetrics>,
    pending_remote: Arc<RwLock<HashMap<String, PendingRemoteCall>>>,
    remote_seq: Arc<std::sync::atomic::AtomicU64>,
}

impl std::fmt::Debug for CapabilityRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.snapshot();
        f.debug_struct("CapabilityRegistry")
            .field("capability_count", &snap.len())
            .field("active_leases", &self.leases.active_lease_count())
            .finish_non_exhaustive()
    }
}

impl Default for CapabilityRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityRegistry {
    /// Creates an empty [`CapabilityRegistry`] with a standalone metrics bank.
    pub fn new() -> Self {
        Self::with_metrics(Arc::new(RuntimeMetrics::new()))
    }

    /// Creates an empty [`CapabilityRegistry`] reporting live gauges into `metrics`.
    pub fn with_metrics(metrics: Arc<RuntimeMetrics>) -> Self {
        Self {
            state: RwLock::new(RegistryState::default()),
            leases: LeaseManager::with_metrics(Arc::clone(&metrics)),
            metrics,
            pending_remote: Arc::new(RwLock::new(HashMap::new())),
            remote_seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
        }
    }

    /// Returns the number of currently held [`crate::worker::Resource`] leases.
    #[inline]
    pub fn active_lease_count(&self) -> usize {
        self.leases.active_lease_count()
    }

    /// Returns an `O(1)` reference-counted snapshot of all currently online external capabilities.
    pub fn snapshot(&self) -> Arc<[CapabilitySpec]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot,
        )
    }

    /// Registers a local capability (cloud-global when `spec().scope` is `None`).
    pub fn register_local(&self, capability: Arc<dyn Capability>) {
        let spec = capability.spec();
        let key = CapabilityKey {
            scope: spec.scope.clone(),
            name: spec.name.clone(),
        };
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.entries.insert(key, (None, capability));
        state.rebuild_snapshot();
    }

    /// Unregisters a local capability by `(scope, name)`.
    pub fn unregister_local(&self, scope: Option<&SourceId>, name: &str) -> bool {
        let key = CapabilityKey {
            scope: scope.cloned(),
            name: name.to_owned(),
        };
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = state.entries.remove(&key).is_some();
        if removed {
            state.rebuild_snapshot();
        }
        removed
    }

    /// Registers a remote node's capabilities for `authenticated_source`, forcibly stamping
    /// `spec.scope = Some(authenticated_source.id)` and superseding any stale epoch for that node.
    pub fn register_remote(
        self: &Arc<Self>,
        authenticated_source: &Source,
        specs: Vec<CapabilitySpec>,
        inbound_tx: &mpsc::Sender<CapabilityInbound>,
    ) -> CapabilitySession {
        let source_id = authenticated_source.id.clone();
        let (epoch, superseded_epoch) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.next_epoch += 1;
            let epoch = state.next_epoch;
            let prev = state.node_epochs.insert(source_id.clone(), epoch);

            // Remove previous remote capabilities registered under `source_id`.
            state
                .entries
                .retain(|k, (ep, _)| !(k.scope.as_ref() == Some(&source_id) && ep.is_some()));

            for mut spec in specs {
                spec.scope = Some(source_id.clone());
                let key = CapabilityKey {
                    scope: Some(source_id.clone()),
                    name: spec.name.clone(),
                };
                let remote_cap = Arc::new(RemoteCapability {
                    spec,
                    source_id: source_id.clone(),
                    epoch,
                    inbound_tx: inbound_tx.clone(),
                    pending: Arc::clone(&self.pending_remote),
                    next_seq: Arc::clone(&self.remote_seq),
                });
                state.entries.insert(key, (Some(epoch), remote_cap));
            }
            state.rebuild_snapshot();
            self.metrics
                .set_active_capability_sessions(state.node_epochs.len());
            (epoch, prev)
        };

        if let Some(old_epoch) = superseded_epoch {
            self.fail_pending_calls(&source_id, old_epoch);
            self.leases.release_scope(&source_id);
        }

        CapabilitySession {
            registry: Arc::clone(self),
            source_id,
            epoch,
            closed: false,
        }
    }

    /// Resolves an incoming [`CapabilityOutbound::InvokeResult`] idempotently by `call_id`.
    /// Duplicate or already-cancelled `call_id`s are ignored cleanly as no-ops.
    pub fn complete_remote_call(&self, source_id: &SourceId, frame: CapabilityOutbound) -> bool {
        let CapabilityOutbound::InvokeResult {
            call_id,
            parts,
            is_error,
        } = frame
        else {
            return false;
        };

        let pending = {
            let mut map = self
                .pending_remote
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = map.get(&call_id) else {
                return false;
            };
            if &entry.source_id != source_id {
                return false;
            }
            map.remove(&call_id)
        };

        if let Some(entry) = pending {
            let outcome = if is_error {
                let msg = parts
                    .iter()
                    .find_map(|p| match p {
                        Part::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| format!("remote capability error on '{call_id}'"));
                Err(KernelError::CapabilityFailed(msg))
            } else {
                Ok(parts)
            };
            let _ = entry.tx.send(outcome);
            true
        } else {
            false
        }
    }

    /// Disconnects a remote node session only if `epoch` matches the currently active epoch.
    pub(crate) fn disconnect_remote_epoch(&self, source_id: &SourceId, epoch: u64) {
        let is_current = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.node_epochs.get(source_id).copied() == Some(epoch) {
                state.node_epochs.remove(source_id);
                state.entries.retain(|k, (ep, _)| {
                    !(k.scope.as_ref() == Some(source_id) && *ep == Some(epoch))
                });
                state.rebuild_snapshot();
                self.metrics
                    .set_active_capability_sessions(state.node_epochs.len());
                true
            } else {
                false
            }
        };

        self.fail_pending_calls(source_id, epoch);
        if is_current {
            self.leases.release_scope(source_id);
        }
    }

    fn fail_pending_calls(&self, source_id: &SourceId, epoch: u64) {
        let drained: Vec<(String, PendingRemoteCall)> = {
            let mut map = self
                .pending_remote
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let matching_keys: Vec<String> = map
                .iter()
                .filter(|(_, p)| &p.source_id == source_id && p.epoch == epoch)
                .map(|(k, _)| k.clone())
                .collect();
            matching_keys
                .into_iter()
                .filter_map(|k| map.remove(&k).map(|v| (k, v)))
                .collect()
        };

        for (call_id, pending) in drained {
            if pending.policy == InterruptPolicy::Detach {
                let _ = pending
                    .tx
                    .send(Ok(vec![Part::text("remote node detached")]));
            } else {
                let _ = pending.tx.send(Err(KernelError::CapabilityDisconnected {
                    source_id: source_id.clone(),
                    call_id,
                }));
            }
        }
    }

    /// Resolves a capability by `name`, explicit `call_target`, and optional `affinity_target`.
    pub fn resolve(
        &self,
        name: &str,
        call_target: Option<&SourceId>,
        affinity_target: Option<&SourceId>,
    ) -> Result<Arc<dyn Capability>> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(target) = call_target {
            let key = CapabilityKey {
                scope: Some(target.clone()),
                name: name.to_owned(),
            };
            return state
                .entries
                .get(&key)
                .map(|(_, cap)| Arc::clone(cap))
                .ok_or_else(|| KernelError::CapabilityNotFound {
                    name: name.to_owned(),
                    target: Some(target.clone()),
                });
        }

        if let Some(affinity) = affinity_target {
            let scoped_key = CapabilityKey {
                scope: Some(affinity.clone()),
                name: name.to_owned(),
            };
            if let Some((_, cap)) = state.entries.get(&scoped_key) {
                return Ok(Arc::clone(cap));
            }
        }

        let global_key = CapabilityKey {
            scope: None,
            name: name.to_owned(),
        };
        if let Some((_, cap)) = state.entries.get(&global_key) {
            return Ok(Arc::clone(cap));
        }

        // Fall back to a unique scoped provider if exactly one node exposes `name`.
        let mut candidates = state
            .entries
            .iter()
            .filter(|(k, _)| k.name == name)
            .map(|(_, (_, cap))| cap);
        if let Some(only) = candidates.next()
            && candidates.next().is_none()
        {
            return Ok(Arc::clone(only));
        }

        Err(KernelError::CapabilityNotFound {
            name: name.to_owned(),
            target: None,
        })
    }

    /// Acquires all sorted [`Resource`] leases required by `capability` for `args` and executes `invoke`.
    pub async fn invoke_with_leases(
        &self,
        capability: &dyn Capability,
        args: Value,
        ctx: InvokeContext,
    ) -> Result<Vec<Part>> {
        let lock_keys = capability.locks(&args);
        let scope = capability.spec().scope.as_ref();
        let _guard = self
            .leases
            .acquire(scope, &lock_keys, ctx.job_id.as_ref(), &ctx.cancel)
            .await?;
        capability.invoke(args, ctx).await
    }
}
