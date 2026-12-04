// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified Extension Plane session lifecycle ([`ExtensionSession`]), least-privilege Upcall
//! authorization, monotonic `epoch` takeover, and symmetric remote bridges ([`RemoteCapability`],
//! [`RemoteHook`], [`RemoteControlNamespace`]) plus `Observe` streaming coordination.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use proto::capability::{CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::Part;
use proto::hook::{HookInput, HookMeta, HookOutput, HookPoint};
use proto::wire::{
    EXTENSION_PROTOCOL_VERSION, ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame,
};
use proto::{ExtensionPermissions, SourceId, Value};
use tokio::sync::{mpsc, oneshot};

use crate::cancel::{CancelToken, Heartbeat};
use crate::capability::{Capability, InvokeContext, RemoteCapabilityGroup};
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::control::ControlNamespace;
use crate::hook::{Hook, HookContext, HookRegistry};
use crate::observe::ObserveSubscription;

const EXTENSION_CHANNEL_CAPACITY: usize = 256;
const REMOTE_CANCEL_SEND_TIMEOUT: Duration = Duration::from_millis(50);
const REMOTE_CONTROL_TIMEOUT: Duration = Duration::from_secs(60);

struct ActiveExtensionSession {
    epoch: u64,
    token_id: String,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    revoked: CancelToken,
}

struct PendingCapabilityCall {
    source_id: SourceId,
    epoch: u64,
    heartbeat: Heartbeat,
    tx: oneshot::Sender<Result<Vec<Part>>>,
}

struct PendingHookCall {
    source_id: SourceId,
    epoch: u64,
    allow_heartbeat: bool,
    heartbeat: Heartbeat,
    tx: oneshot::Sender<Result<HookOutput>>,
}

struct PendingControlCall {
    source_id: SourceId,
    epoch: u64,
    tx: oneshot::Sender<Result<Value>>,
}

#[derive(Default)]
struct PendingExtensionCalls {
    capabilities: RwLock<HashMap<String, PendingCapabilityCall>>,
    hooks: RwLock<HashMap<String, PendingHookCall>>,
    controls: RwLock<HashMap<String, PendingControlCall>>,
}

impl PendingExtensionCalls {
    fn fail_epoch(&self, source_id: &SourceId, epoch: u64) {
        fail_pending_map(&self.capabilities, source_id, epoch, |entry, call_id| {
            let _ = entry.tx.send(Err(KernelError::ExtensionDisconnected {
                source_id: source_id.clone(),
                call_id,
            }));
        });
        fail_pending_map(&self.hooks, source_id, epoch, |entry, call_id| {
            let _ = entry.tx.send(Err(KernelError::ExtensionDisconnected {
                source_id: source_id.clone(),
                call_id,
            }));
        });
        fail_pending_map(&self.controls, source_id, epoch, |entry, call_id| {
            let _ = entry.tx.send(Err(KernelError::ExtensionDisconnected {
                source_id: source_id.clone(),
                call_id,
            }));
        });
    }
}

trait EpochScoped {
    fn matches_epoch(&self, source_id: &SourceId, epoch: u64) -> bool;
}

impl EpochScoped for PendingCapabilityCall {
    fn matches_epoch(&self, source_id: &SourceId, epoch: u64) -> bool {
        &self.source_id == source_id && self.epoch == epoch
    }
}

impl EpochScoped for PendingHookCall {
    fn matches_epoch(&self, source_id: &SourceId, epoch: u64) -> bool {
        &self.source_id == source_id && self.epoch == epoch
    }
}

impl EpochScoped for PendingControlCall {
    fn matches_epoch(&self, source_id: &SourceId, epoch: u64) -> bool {
        &self.source_id == source_id && self.epoch == epoch
    }
}

fn fail_pending_map<T: EpochScoped>(
    lock: &RwLock<HashMap<String, T>>,
    source_id: &SourceId,
    epoch: u64,
    send_err: impl Fn(T, String),
) {
    let drained: Vec<(String, T)> = {
        let mut map = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let keys: Vec<String> = map
            .iter()
            .filter(|(_, entry)| entry.matches_epoch(source_id, epoch))
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|k| map.remove(&k).map(|v| (k, v)))
            .collect()
    };
    for (call_id, entry) in drained {
        send_err(entry, call_id);
    }
}

/// Extension Plane registry state owned by [`Gateway`] (symmetric with `DataPlaneState`).
pub(super) struct ExtensionPlaneState {
    next_epoch: u64,
    sessions: HashMap<SourceId, ActiveExtensionSession>,
    pending: Arc<PendingExtensionCalls>,
    call_seq: Arc<AtomicU64>,
}

impl Default for ExtensionPlaneState {
    fn default() -> Self {
        Self {
            next_epoch: 0,
            sessions: HashMap::new(),
            pending: Arc::new(PendingExtensionCalls::default()),
            call_seq: Arc::new(AtomicU64::new(1)),
        }
    }
}

/// Result returned by [`Gateway::handle_extension_frame`].
#[derive(Debug)]
pub enum ExtensionFrameAction {
    /// Normal frame handled (`true` when a pending call or capability state was updated).
    Handled(bool),
    /// Extension updated its live `Observe` subscription (`None` unsubscribes).
    SetObserve(Option<ObserveSubscription>),
}

/// Active Extension Plane session handle returned when a local extension or remote node connects.
pub struct ExtensionSession {
    gateway: Arc<Gateway>,
    source_id: SourceId,
    epoch: u64,
    permissions: Option<ExtensionPermissions>,
    revoked: CancelToken,
    closed: bool,
}

impl std::fmt::Debug for ExtensionSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionSession")
            .field("source_id", &self.source_id)
            .field("epoch", &self.epoch)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl ExtensionSession {
    /// Returns the authenticated [`SourceId`] bound to this extension session.
    #[inline]
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Returns the monotonic `epoch` assigned to this connection.
    #[inline]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns the least-privilege [`ExtensionPermissions`] bound to this session (`None` = full device/operator token).
    #[inline]
    pub const fn permissions(&self) -> Option<&ExtensionPermissions> {
        self.permissions.as_ref()
    }

    /// Cancellation token fired immediately if the bearer token is revoked or superseded by a newer epoch.
    #[inline]
    pub fn revoked_token(&self) -> &CancelToken {
        &self.revoked
    }

    /// Explicitly disconnects this session and atomically cleans up all four Upcall registries.
    pub fn disconnect(mut self) {
        self.closed = true;
        self.gateway
            .disconnect_extension_epoch(&self.source_id, self.epoch);
    }
}

impl Drop for ExtensionSession {
    fn drop(&mut self) {
        if !self.closed {
            self.gateway
                .disconnect_extension_epoch(&self.source_id, self.epoch);
        }
    }
}

// ── Symmetric Remote Bridge #1: RemoteCapability ─────────────────────────────

struct PendingCapabilityGuard {
    pending: Option<Arc<PendingExtensionCalls>>,
    cancel_tx: Option<mpsc::Sender<ExtensionServerFrame>>,
    call_id: String,
}

impl PendingCapabilityGuard {
    fn disarm(&mut self) {
        self.pending = None;
        self.cancel_tx = None;
    }
}

impl Drop for PendingCapabilityGuard {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take()
            && let Ok(mut map) = pending.capabilities.write()
            && map.remove(&self.call_id).is_some()
            && let Some(tx) = self.cancel_tx.take()
        {
            let _ = tx.try_send(ExtensionServerFrame::CapabilityCancel {
                call_id: self.call_id.clone(),
            });
        }
    }
}

struct RemoteCapability {
    spec: CapabilitySpec,
    raw_group: String,
    source_id: SourceId,
    epoch: u64,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    pending: Arc<PendingExtensionCalls>,
    call_seq: Arc<AtomicU64>,
}

#[async_trait]
impl Capability for RemoteCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>> {
        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed);
        let call_id = format!("cap_{}_{}", self.epoch, seq);
        let policy = self.spec.interrupt_policy;
        let (tx, rx) = oneshot::channel();

        self.pending
            .capabilities
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                call_id.clone(),
                PendingCapabilityCall {
                    source_id: self.source_id.clone(),
                    epoch: self.epoch,
                    heartbeat: ctx.heartbeat.clone(),
                    tx,
                },
            );
        let mut guard = PendingCapabilityGuard {
            pending: Some(Arc::clone(&self.pending)),
            cancel_tx: (policy == InterruptPolicy::Cancel).then(|| self.outbound_tx.clone()),
            call_id: call_id.clone(),
        };

        let frame = ExtensionServerFrame::CapabilityInvoke {
            call_id: call_id.clone(),
            group: self.raw_group.clone(),
            name: self.spec.name.clone(),
            args,
        };
        match ctx
            .cancel
            .run_until_cancelled(self.outbound_tx.send(frame))
            .await
        {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                guard.cancel_tx = None;
                return Err(KernelError::ExtensionDisconnected {
                    source_id: self.source_id.clone(),
                    call_id,
                });
            }
            None => {
                guard.cancel_tx = None;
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
    rx: oneshot::Receiver<Result<Vec<Part>>>,
    ctx: &InvokeContext,
    mut guard: PendingCapabilityGuard,
) -> Result<Vec<Part>> {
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

    if let Some(res) = ctx.cancel.run_until_cancelled(rx).await {
        guard.disarm();
        res.unwrap_or_else(|_| {
            Err(KernelError::ExtensionDisconnected {
                source_id: cap.source_id.clone(),
                call_id,
            })
        })
    } else {
        let removed = cap
            .pending
            .capabilities
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&call_id);
        guard.disarm();
        if removed.is_some() && policy == InterruptPolicy::Cancel {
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

// ── Symmetric Remote Bridge #2: RemoteHook ───────────────────────────────────

struct PendingHookGuard {
    pending: Option<Arc<PendingExtensionCalls>>,
    cancel_tx: Option<mpsc::Sender<ExtensionServerFrame>>,
    call_id: String,
}

impl PendingHookGuard {
    fn disarm(&mut self) {
        self.pending = None;
        self.cancel_tx = None;
    }
}

impl Drop for PendingHookGuard {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take()
            && let Ok(mut map) = pending.hooks.write()
            && map.remove(&self.call_id).is_some()
            && let Some(tx) = self.cancel_tx.take()
        {
            let _ = tx.try_send(ExtensionServerFrame::HookCancel {
                call_id: self.call_id.clone(),
            });
        }
    }
}

struct RemoteHook {
    hook_id: String,
    point: HookPoint,
    allow_heartbeat: bool,
    source_id: SourceId,
    epoch: u64,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    pending: Arc<PendingExtensionCalls>,
    call_seq: Arc<AtomicU64>,
}

#[async_trait]
impl Hook for RemoteHook {
    async fn call(&self, input: HookInput, ctx: HookContext) -> Result<HookOutput> {
        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed);
        let call_id = format!("hook_{}_{}", self.epoch, seq);
        let (tx, rx) = oneshot::channel();

        self.pending
            .hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                call_id.clone(),
                PendingHookCall {
                    source_id: self.source_id.clone(),
                    epoch: self.epoch,
                    allow_heartbeat: self.allow_heartbeat,
                    heartbeat: ctx.heartbeat.clone(),
                    tx,
                },
            );
        let mut guard = PendingHookGuard {
            pending: Some(Arc::clone(&self.pending)),
            cancel_tx: Some(self.outbound_tx.clone()),
            call_id: call_id.clone(),
        };

        let frame = ExtensionServerFrame::HookInvoke {
            call_id: call_id.clone(),
            hook_id: self.hook_id.clone(),
            input,
        };
        match ctx
            .cancel
            .run_until_cancelled(self.outbound_tx.send(frame))
            .await
        {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                guard.cancel_tx = None;
                return Err(KernelError::ExtensionDisconnected {
                    source_id: self.source_id.clone(),
                    call_id,
                });
            }
            None => {
                guard.cancel_tx = None;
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
                return Err(KernelError::CapabilityFailed(format!(
                    "remote hook '{}:{}' returned mismatched point '{}' (expected '{}')",
                    self.source_id,
                    self.hook_id,
                    output.point().as_str(),
                    self.point.as_str()
                )));
            }
            Ok(output)
        } else {
            let removed = self
                .pending
                .hooks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&call_id);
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

// ── Symmetric Remote Bridge #3: RemoteControlNamespace ───────────────────────

struct PendingControlGuard {
    pending: Option<Arc<PendingExtensionCalls>>,
    cancel_tx: Option<mpsc::Sender<ExtensionServerFrame>>,
    call_id: String,
}

impl PendingControlGuard {
    fn disarm(&mut self) {
        self.pending = None;
        self.cancel_tx = None;
    }
}

impl Drop for PendingControlGuard {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take()
            && let Ok(mut map) = pending.controls.write()
            && map.remove(&self.call_id).is_some()
            && let Some(tx) = self.cancel_tx.take()
        {
            let _ = tx.try_send(ExtensionServerFrame::ControlCancel {
                call_id: self.call_id.clone(),
            });
        }
    }
}

struct RemoteControlNamespace {
    namespace: String,
    source_id: SourceId,
    epoch: u64,
    outbound_tx: mpsc::Sender<ExtensionServerFrame>,
    pending: Arc<PendingExtensionCalls>,
    call_seq: Arc<AtomicU64>,
}

#[async_trait]
impl ControlNamespace for RemoteControlNamespace {
    async fn handle(&self, action: &str, payload: Value) -> Result<Value> {
        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed);
        let call_id = format!("ctrl_{}_{}", self.epoch, seq);
        let (tx, rx) = oneshot::channel();

        self.pending
            .controls
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                call_id.clone(),
                PendingControlCall {
                    source_id: self.source_id.clone(),
                    epoch: self.epoch,
                    tx,
                },
            );
        let mut guard = PendingControlGuard {
            pending: Some(Arc::clone(&self.pending)),
            cancel_tx: Some(self.outbound_tx.clone()),
            call_id: call_id.clone(),
        };

        let frame = ExtensionServerFrame::ControlInvoke {
            call_id: call_id.clone(),
            namespace: self.namespace.clone(),
            action: action.to_owned(),
            payload,
        };
        if self.outbound_tx.send(frame).await.is_err() {
            guard.cancel_tx = None;
            return Err(KernelError::ExtensionDisconnected {
                source_id: self.source_id.clone(),
                call_id,
            });
        }

        match tokio::time::timeout(REMOTE_CONTROL_TIMEOUT, rx).await {
            Ok(Ok(result)) => {
                guard.disarm();
                result
            }
            Ok(Err(_)) => {
                guard.disarm();
                Err(KernelError::ExtensionDisconnected {
                    source_id: self.source_id.clone(),
                    call_id,
                })
            }
            Err(_) => {
                let removed = self
                    .pending
                    .controls
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&call_id);
                guard.disarm();
                if removed.is_some() {
                    let _ = tokio::time::timeout(
                        REMOTE_CANCEL_SEND_TIMEOUT,
                        self.outbound_tx
                            .send(ExtensionServerFrame::ControlCancel { call_id }),
                    )
                    .await;
                }
                Err(KernelError::CapabilityTimeout {
                    name: format!("{}.{action}", self.namespace),
                    timeout_ms: u64::try_from(REMOTE_CONTROL_TIMEOUT.as_millis())
                        .unwrap_or(u64::MAX),
                })
            }
        }
    }
}

// ── Gateway Extension Plane Entrypoints ──────────────────────────────────────

impl Gateway {
    /// Authenticates an Extension Plane connection, enforces least-privilege [`ExtensionPermissions`],
    /// transactionally mounts all declared Upcalls across the four kernel registries, and returns
    /// the session handle, outbound frame receiver (seeded with `Registered`), and optional
    /// `Observe` subscription.
    pub fn connect_extension(
        self: &Arc<Self>,
        token: &str,
        registration: ExtensionRegistration,
    ) -> Result<(
        ExtensionSession,
        mpsc::Receiver<ExtensionServerFrame>,
        Option<ObserveSubscription>,
    )> {
        let (token_id, policy) = self.tokens.authenticate_with_id(token)?;
        if !policy.planes.extension {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks extension-plane permission",
                policy.source_id
            )));
        }
        if policy.source_id != registration.source.id {
            return Err(KernelError::Unauthorized(format!(
                "token bound to '{}' cannot register extension as '{}'",
                policy.source_id, registration.source.id
            )));
        }
        if registration.protocol_version != EXTENSION_PROTOCOL_VERSION {
            return Err(KernelError::InvalidArgument(format!(
                "unsupported extension protocol_version '{}' (expected '{EXTENSION_PROTOCOL_VERSION}')",
                registration.protocol_version
            )));
        }
        authorize_registration(policy.extension.as_ref(), &registration)?;

        let source_id = registration.source.id.clone();
        let prepared_groups = self
            .capabilities
            .validate_remote_groups(&source_id, registration.capability_groups)?;
        HookRegistry::validate_remote_hooks(&registration.hooks)?;
        self.validate_remote_control_namespaces(&source_id, &registration.control_namespaces)?;

        let (outbound_tx, outbound_rx) = mpsc::channel(EXTENSION_CHANNEL_CAPACITY);
        let revoked = CancelToken::new();

        let (epoch, pending, call_seq, superseded) = {
            let mut plane = self
                .extension_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            plane.next_epoch += 1;
            let epoch = plane.next_epoch;
            let prev = plane.sessions.insert(
                source_id.clone(),
                ActiveExtensionSession {
                    epoch,
                    token_id,
                    outbound_tx: outbound_tx.clone(),
                    revoked: revoked.clone(),
                },
            );
            self.metrics
                .set_active_extension_sessions(plane.sessions.len());
            (
                epoch,
                Arc::clone(&plane.pending),
                Arc::clone(&plane.call_seq),
                prev,
            )
        };

        if let Err(err) = self.mount_extension_upcalls(
            &source_id,
            epoch,
            prepared_groups,
            registration.hooks,
            registration.control_namespaces,
            &outbound_tx,
            &pending,
            &call_seq,
        ) {
            self.disconnect_extension_epoch(&source_id, epoch);
            return Err(err);
        }

        if let Some(old) = superseded {
            old.revoked.cancel();
            pending.fail_epoch(&source_id, old.epoch);
            self.capabilities
                .release_remote_epoch_leases(&source_id, old.epoch);
        }

        let observe_sub = registration.observe.map(|f| self.observe.subscribe(f));
        let _ = outbound_tx.try_send(ExtensionServerFrame::Registered {
            protocol_version: EXTENSION_PROTOCOL_VERSION.to_owned(),
            epoch,
        });

        let session = ExtensionSession {
            gateway: Arc::clone(self),
            source_id,
            epoch,
            permissions: policy.extension,
            revoked,
            closed: false,
        };
        Ok((session, outbound_rx, observe_sub))
    }

    #[allow(clippy::too_many_arguments)]
    fn mount_extension_upcalls(
        &self,
        source_id: &SourceId,
        epoch: u64,
        prepared_groups: Vec<(String, CapabilityGroup)>,
        hooks: Vec<HookMeta>,
        control_namespaces: Vec<String>,
        outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
        pending: &Arc<PendingExtensionCalls>,
        call_seq: &Arc<AtomicU64>,
    ) -> Result<()> {
        let cap_groups = build_remote_capability_groups(
            source_id,
            epoch,
            prepared_groups,
            outbound_tx,
            pending,
            call_seq,
        );
        let hook_entries =
            build_remote_hooks(source_id, epoch, hooks, outbound_tx, pending, call_seq);
        let control_entries = build_remote_control_namespaces(
            source_id,
            epoch,
            control_namespaces,
            outbound_tx,
            pending,
            call_seq,
        );
        self.capabilities
            .replace_remote_groups(source_id, epoch, cap_groups)?;
        self.hooks
            .replace_remote_hooks(source_id, epoch, hook_entries)?;
        self.replace_remote_control_namespaces(source_id, epoch, control_entries)?;
        Ok(())
    }

    /// Processes an inbound client frame from an authenticated [`ExtensionSession`].
    pub fn handle_extension_frame(
        &self,
        session: &ExtensionSession,
        frame: ExtensionClientFrame,
    ) -> Result<ExtensionFrameAction> {
        match frame {
            ExtensionClientFrame::Register(_) => Err(KernelError::InvalidArgument(
                "initial registration already completed; reconnect or use capabilities_sync / observe_subscribe"
                    .to_owned(),
            )),
            ExtensionClientFrame::CapabilitiesSync { groups } => {
                if let Some(perms) = session.permissions()
                    && !perms.upcalls.capability
                {
                    return Err(KernelError::Unauthorized(format!(
                        "extension '{}' lacks 'capability' upcall permission",
                        perms.extension_id
                    )));
                }
                self.sync_extension_capabilities(session.source_id(), session.epoch(), groups)?;
                Ok(ExtensionFrameAction::Handled(true))
            }
            ExtensionClientFrame::CapabilityProgress { call_id, .. } => {
                let touched = self.record_capability_progress(session.source_id(), &call_id);
                Ok(ExtensionFrameAction::Handled(touched))
            }
            ExtensionClientFrame::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let done =
                    self.complete_capability_call(session.source_id(), &call_id, parts, is_error);
                Ok(ExtensionFrameAction::Handled(done))
            }
            ExtensionClientFrame::HookProgress { call_id, .. } => {
                let touched = self.record_hook_progress(session.source_id(), &call_id);
                Ok(ExtensionFrameAction::Handled(touched))
            }
            ExtensionClientFrame::HookResult {
                call_id,
                output,
                error,
            } => {
                let done = self.complete_hook_call(session.source_id(), &call_id, output, error);
                Ok(ExtensionFrameAction::Handled(done))
            }
            ExtensionClientFrame::ObserveSubscribe { filter } => {
                if filter.is_some()
                    && let Some(perms) = session.permissions()
                    && !perms.upcalls.observe
                {
                    return Err(KernelError::Unauthorized(format!(
                        "extension '{}' lacks 'observe' upcall permission",
                        perms.extension_id
                    )));
                }
                let next_sub = filter.map(|f| self.observe.subscribe(f));
                Ok(ExtensionFrameAction::SetObserve(next_sub))
            }
            ExtensionClientFrame::ControlResult {
                call_id,
                ok,
                payload,
            } => {
                let done = self.complete_control_call(session.source_id(), &call_id, ok, payload);
                Ok(ExtensionFrameAction::Handled(done))
            }
        }
    }

    /// Returns the active monotonic `epoch` if `source_id` currently has a live Extension Plane session.
    #[must_use]
    pub fn extension_session_epoch(&self, source_id: &SourceId) -> Option<u64> {
        self.extension_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .get(source_id)
            .map(|s| s.epoch)
    }

    fn sync_extension_capabilities(
        &self,
        source_id: &SourceId,
        epoch: u64,
        groups: Vec<CapabilityGroup>,
    ) -> Result<()> {
        let (outbound_tx, pending, call_seq) = {
            let plane = self
                .extension_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(active) = plane.sessions.get(source_id) else {
                return Err(KernelError::ExtensionDisconnected {
                    source_id: source_id.clone(),
                    call_id: "capabilities_sync".to_owned(),
                });
            };
            if active.epoch != epoch {
                return Ok(());
            }
            (
                active.outbound_tx.clone(),
                Arc::clone(&plane.pending),
                Arc::clone(&plane.call_seq),
            )
        };

        let prepared = self
            .capabilities
            .validate_remote_groups(source_id, groups)?;
        let built = build_remote_capability_groups(
            source_id,
            epoch,
            prepared,
            &outbound_tx,
            &pending,
            &call_seq,
        );
        self.capabilities
            .replace_remote_groups(source_id, epoch, built)
    }

    fn record_capability_progress(&self, source_id: &SourceId, call_id: &str) -> bool {
        let pending = self.pending_calls();
        let map = pending
            .capabilities
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = map.get(call_id) else {
            return false;
        };
        if &entry.source_id != source_id {
            return false;
        }
        entry.heartbeat.touch();
        true
    }

    fn complete_capability_call(
        &self,
        source_id: &SourceId,
        call_id: &str,
        parts: Vec<Part>,
        is_error: bool,
    ) -> bool {
        let pending = self.pending_calls();
        let entry = {
            let mut map = pending
                .capabilities
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.get(call_id).is_none_or(|e| &e.source_id != source_id) {
                return false;
            }
            map.remove(call_id)
        };
        let Some(entry) = entry else {
            return false;
        };
        let outcome = if is_error {
            let text_segments: Vec<&str> = parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } if !text.is_empty() => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let msg = if text_segments.is_empty() {
                format!("remote capability error on '{call_id}'")
            } else {
                text_segments.join("\n")
            };
            Err(KernelError::CapabilityFailed(msg))
        } else {
            Ok(parts)
        };
        let _ = entry.tx.send(outcome);
        true
    }

    fn record_hook_progress(&self, source_id: &SourceId, call_id: &str) -> bool {
        let pending = self.pending_calls();
        let map = pending
            .hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = map.get(call_id) else {
            return false;
        };
        if &entry.source_id != source_id || !entry.allow_heartbeat {
            return false;
        }
        entry.heartbeat.touch();
        true
    }

    fn complete_hook_call(
        &self,
        source_id: &SourceId,
        call_id: &str,
        output: Option<HookOutput>,
        error: Option<String>,
    ) -> bool {
        let pending = self.pending_calls();
        let entry = {
            let mut map = pending
                .hooks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.get(call_id).is_none_or(|e| &e.source_id != source_id) {
                return false;
            }
            map.remove(call_id)
        };
        let Some(entry) = entry else {
            return false;
        };
        let outcome = match (output, error) {
            (_, Some(err)) => Err(KernelError::CapabilityFailed(err)),
            (Some(out), None) => Ok(out),
            (None, None) => Err(KernelError::CapabilityFailed(format!(
                "remote hook '{call_id}' returned neither output nor error"
            ))),
        };
        let _ = entry.tx.send(outcome);
        true
    }

    fn complete_control_call(
        &self,
        source_id: &SourceId,
        call_id: &str,
        ok: bool,
        payload: Value,
    ) -> bool {
        let pending = self.pending_calls();
        let entry = {
            let mut map = pending
                .controls
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.get(call_id).is_none_or(|e| &e.source_id != source_id) {
                return false;
            }
            map.remove(call_id)
        };
        let Some(entry) = entry else {
            return false;
        };
        let outcome = if ok {
            Ok(payload)
        } else {
            Err(decode_remote_control_error(&payload))
        };
        let _ = entry.tx.send(outcome);
        true
    }

    pub(super) fn disconnect_extension_epoch(&self, source_id: &SourceId, epoch: u64) {
        let pending = {
            let mut plane = self
                .extension_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if plane
                .sessions
                .get(source_id)
                .is_some_and(|s| s.epoch == epoch)
            {
                plane.sessions.remove(source_id);
                self.metrics
                    .set_active_extension_sessions(plane.sessions.len());
            }
            Arc::clone(&plane.pending)
        };

        self.capabilities.unregister_remote_epoch(source_id, epoch);
        let _ = self.hooks.unregister_remote_epoch(source_id, epoch);
        let _ = self.unregister_remote_control_namespaces(source_id, epoch);
        pending.fail_epoch(source_id, epoch);
    }

    pub(super) fn disconnect_extension_sessions_for_token(&self, token_id: &str) -> usize {
        let (evicted, pending) = {
            let mut plane = self
                .extension_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let matches: Vec<(SourceId, u64, CancelToken)> = plane
                .sessions
                .iter()
                .filter(|(_, s)| s.token_id == token_id)
                .map(|(src, s)| (src.clone(), s.epoch, s.revoked.clone()))
                .collect();
            for (src, _, _) in &matches {
                plane.sessions.remove(src);
            }
            if !matches.is_empty() {
                self.metrics
                    .set_active_extension_sessions(plane.sessions.len());
            }
            (matches, Arc::clone(&plane.pending))
        };

        let count = evicted.len();
        for (src, epoch, revoked) in evicted {
            revoked.cancel();
            self.capabilities.unregister_remote_epoch(&src, epoch);
            let _ = self.hooks.unregister_remote_epoch(&src, epoch);
            let _ = self.unregister_remote_control_namespaces(&src, epoch);
            pending.fail_epoch(&src, epoch);
        }
        count
    }

    fn pending_calls(&self) -> Arc<PendingExtensionCalls> {
        Arc::clone(
            &self
                .extension_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pending,
        )
    }
}

fn authorize_registration(
    permissions: Option<&ExtensionPermissions>,
    reg: &ExtensionRegistration,
) -> Result<()> {
    let Some(perms) = permissions else {
        return Ok(());
    };
    let ext_id = &perms.extension_id;
    if !reg.capability_groups.is_empty() && !perms.upcalls.capability {
        return Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' lacks 'capability' upcall permission"
        )));
    }
    if !reg.hooks.is_empty() {
        if !perms.upcalls.hook {
            return Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' lacks 'hook' upcall permission"
            )));
        }
        for hook in &reg.hooks {
            if !perms.allows_hook_point(hook.point) {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{ext_id}' is not authorized to register hook at '{}'",
                    hook.point.as_str()
                )));
            }
        }
    }
    if reg.observe.is_some() && !perms.upcalls.observe {
        return Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' lacks 'observe' upcall permission"
        )));
    }
    if !reg.control_namespaces.is_empty() {
        if !perms.upcalls.control {
            return Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' lacks 'control' upcall permission"
            )));
        }
        for ns in &reg.control_namespaces {
            if !perms.allows_control_namespace(ns) {
                return Err(KernelError::Unauthorized(format!(
                    "extension '{ext_id}' is not authorized to register control namespace '{ns}'"
                )));
            }
        }
    }
    Ok(())
}

fn build_remote_capability_groups(
    source_id: &SourceId,
    epoch: u64,
    prepared: Vec<(String, CapabilityGroup)>,
    outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
    pending: &Arc<PendingExtensionCalls>,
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
                        outbound_tx: outbound_tx.clone(),
                        pending: Arc::clone(pending),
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

fn build_remote_hooks(
    source_id: &SourceId,
    epoch: u64,
    hooks: Vec<HookMeta>,
    outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
    pending: &Arc<PendingExtensionCalls>,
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
                pending: Arc::clone(pending),
                call_seq: Arc::clone(call_seq),
            }) as Arc<dyn Hook>;
            (meta, remote)
        })
        .collect()
}

fn build_remote_control_namespaces(
    source_id: &SourceId,
    epoch: u64,
    namespaces: Vec<String>,
    outbound_tx: &mpsc::Sender<ExtensionServerFrame>,
    pending: &Arc<PendingExtensionCalls>,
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
                pending: Arc::clone(pending),
                call_seq: Arc::clone(call_seq),
            }) as Arc<dyn ControlNamespace>;
            (namespace, remote)
        })
        .collect()
}

fn decode_remote_control_error(payload: &Value) -> KernelError {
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
        _ => KernelError::CapabilityFailed(msg),
    }
}
