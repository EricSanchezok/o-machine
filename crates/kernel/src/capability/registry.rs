// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`-based copy-on-write `CapabilityRegistry`, `<group>__<tool>` collision-free
//! encoding, Stage-1 exposure gates, unforgeable `Caller` identity, and epoch-safe remote routing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use proto::capability::{
    CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy, KERNEL_GROUP_NAME,
    MAX_GROUP_NAME_LEN, encode_capability_name, is_valid_capability_name, is_valid_group_name,
    sanitize_group_segment,
};
use proto::event::{Part, Source};
use proto::wire::{CapabilityNodeFrame, CapabilityServerFrame};
use proto::{BotId, SourceId, Value};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::cancel::CancelToken;
use crate::capability::guard::Heartbeat;
use crate::capability::lease::{LeaseManager, ResourceLease, interpolate_locks};
use crate::error::{KernelError, Result};
use crate::store::BlobStore;
use crate::telemetry::RuntimeMetrics;

/// Unforgeable identity of the agent invoking a [`Capability`], injected by the kernel runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// Singleton Foreground mind.
    Foreground,
    /// Specialist `Bot` carrying its `id`, `name`, and current peer-to-peer `talk` hop depth.
    Bot {
        /// Invoking `Bot` identifier.
        id: BotId,
        /// Invoking `Bot` handle.
        name: String,
        /// Peer relay hop depth (`0` when triggered by Foreground; incremented on `Bot -> Bot` `talk`).
        hop: u8,
    },
}

impl Caller {
    /// Returns `true` when the caller is [`Caller::Foreground`].
    #[inline]
    pub const fn is_foreground(&self) -> bool {
        matches!(self, Self::Foreground)
    }

    /// Returns `true` when the caller is [`Caller::Bot`].
    #[inline]
    pub const fn is_bot(&self) -> bool {
        matches!(self, Self::Bot { .. })
    }
}

/// Execution context passed to [`Capability::invoke`].
#[derive(Clone)]
pub struct InvokeContext {
    /// Unforgeable caller identity.
    pub caller: Caller,
    /// Shared binary asset store.
    pub blobs: Arc<dyn BlobStore>,
    /// Cooperative cancellation token for this invocation.
    pub cancel: CancelToken,
    /// Liveness handle resetting the sliding `capability_idle_timeout` watchdog via [`Heartbeat::touch`].
    pub heartbeat: Heartbeat,
}

impl InvokeContext {
    /// Creates an [`InvokeContext`] with a fresh [`Heartbeat`] handle.
    #[must_use]
    pub fn new(caller: Caller, blobs: Arc<dyn BlobStore>, cancel: CancelToken) -> Self {
        Self {
            caller,
            blobs,
            cancel,
            heartbeat: Heartbeat::new(),
        }
    }
}

impl std::fmt::Debug for InvokeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvokeContext")
            .field("caller", &self.caller)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

/// Universal capability execution interface for built-ins, local plugins, MCP tools, and remote nodes.
#[async_trait]
pub trait Capability: Send + Sync {
    /// Returns the raw declarative specification of this capability within its group.
    fn spec(&self) -> &CapabilitySpec;

    /// Computes local lock keys for `args` (defaults to interpolating `{field}` templates in `spec().locks`).
    fn locks(&self, args: &Value) -> Vec<String> {
        interpolate_locks(&self.spec().locks, args)
    }

    /// Executes the capability with JSON arguments and runtime context.
    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>>;
}

/// Metadata header when registering a local [`CapabilityGroup`] into [`CapabilityRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityGroupMeta {
    /// Group identifier (`1..=30` ASCII `[a-zA-Z0-9_-]`, no `"__"`, not `"kernel"`).
    pub name: String,
    /// Stage-1 exposure gate (`Foreground`, `Bot`, or `Both`).
    pub exposure: CapabilityExposure,
    /// Concise capability claim surfaced in Foreground's `Zone 0B` when `exposure.allows_bot()`.
    pub claim: Option<String>,
    /// Operational instructions injected into Bot's `Zone B0C` when `exposure.allows_bot()`.
    pub instructions: Option<String>,
}

/// Sorted `(group, claim)` pair rendered into Foreground's `Zone 0B` system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupClaim {
    /// Registered group name.
    pub group: String,
    /// One-sentence capability summary.
    pub claim: String,
}

/// Sorted `(group, instructions)` pair rendered into a Bot's `Zone B0C` system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupInstructions {
    /// Registered group name.
    pub group: String,
    /// Group-level operational instructions.
    pub instructions: String,
}

const REMOTE_CANCEL_SEND_TIMEOUT: Duration = Duration::from_millis(50);

struct PendingRemoteCall {
    source_id: SourceId,
    epoch: u64,
    heartbeat: Heartbeat,
    tx: oneshot::Sender<Result<Vec<Part>>>,
}

struct PendingCallGuard {
    pending: Option<Arc<RwLock<HashMap<String, PendingRemoteCall>>>>,
    cancel_tx: Option<mpsc::Sender<CapabilityServerFrame>>,
    call_id: String,
}

impl PendingCallGuard {
    fn disarm(&mut self) {
        self.pending = None;
        self.cancel_tx = None;
    }
}

impl Drop for PendingCallGuard {
    fn drop(&mut self) {
        if let Some(map_lock) = self.pending.take()
            && let Ok(mut map) = map_lock.write()
            && map.remove(&self.call_id).is_some()
            && let Some(tx) = self.cancel_tx.take()
        {
            let _ = tx.try_send(CapabilityServerFrame::Cancel {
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
    inbound_tx: mpsc::Sender<CapabilityServerFrame>,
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

        self.pending
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                call_id.clone(),
                PendingRemoteCall {
                    source_id: self.source_id.clone(),
                    epoch: self.epoch,
                    heartbeat: ctx.heartbeat.clone(),
                    tx,
                },
            );
        let mut call_guard = PendingCallGuard {
            pending: Some(Arc::clone(&self.pending)),
            cancel_tx: (policy == InterruptPolicy::Cancel).then(|| self.inbound_tx.clone()),
            call_id: call_id.clone(),
        };

        let outbound_msg = CapabilityServerFrame::Invoke {
            call_id: call_id.clone(),
            group: self.raw_group.clone(),
            name: self.spec.name.clone(),
            args,
        };
        match ctx
            .cancel
            .run_until_cancelled(self.inbound_tx.send(outbound_msg))
            .await
        {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                // Invoke frame never reached remote node; suppress spurious Cancel on drop.
                call_guard.cancel_tx = None;
                return Err(KernelError::CapabilityDisconnected {
                    source_id: self.source_id.clone(),
                    call_id,
                });
            }
            None => {
                call_guard.cancel_tx = None;
                return Err(KernelError::Cancelled);
            }
        }

        await_remote_response(&self.source_id, call_id, policy, rx, self, &ctx, call_guard).await
    }
}

async fn await_remote_response(
    source_id: &SourceId,
    call_id: String,
    policy: InterruptPolicy,
    rx: oneshot::Receiver<Result<Vec<Part>>>,
    cap: &RemoteCapability,
    ctx: &InvokeContext,
    mut call_guard: PendingCallGuard,
) -> Result<Vec<Part>> {
    if policy == InterruptPolicy::Atomic {
        let res = rx.await.unwrap_or_else(|_| {
            Err(KernelError::CapabilityDisconnected {
                source_id: source_id.clone(),
                call_id,
            })
        });
        call_guard.disarm();
        return res;
    }

    if let Some(res) = ctx.cancel.run_until_cancelled(rx).await {
        call_guard.disarm();
        res.unwrap_or_else(|_| {
            Err(KernelError::CapabilityDisconnected {
                source_id: source_id.clone(),
                call_id,
            })
        })
    } else {
        let removed = cap
            .pending
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&call_id);
        call_guard.disarm();
        if removed.is_some() && policy == InterruptPolicy::Cancel {
            let _ = tokio::time::timeout(
                REMOTE_CANCEL_SEND_TIMEOUT,
                cap.inbound_tx
                    .send(CapabilityServerFrame::Cancel { call_id }),
            )
            .await;
        }
        Err(KernelError::Cancelled)
    }
}

#[derive(Clone)]
pub(super) struct ResolvedCapability {
    pub(super) scope: Option<SourceId>,
    pub(super) epoch: Option<u64>,
    pub(super) capability: Arc<dyn Capability>,
}

struct RegisteredCapability {
    encoded_spec: CapabilitySpec,
    exposure: CapabilityExposure,
    scope: Option<SourceId>,
    epoch: Option<u64>,
    capability: Arc<dyn Capability>,
}

struct RegisteredGroupRecord {
    exposure: CapabilityExposure,
    claim: Option<String>,
    instructions: Option<String>,
    owner_node: Option<(SourceId, u64)>,
    entries: Vec<RegisteredCapability>,
}

struct ActiveNodeSession {
    epoch: u64,
    token_id: String,
    revoked: CancelToken,
}

struct RegistryState {
    groups: BTreeMap<String, RegisteredGroupRecord>,
    by_encoded_name: HashMap<String, (CapabilityExposure, ResolvedCapability)>,
    node_sessions: HashMap<SourceId, ActiveNodeSession>,
    next_epoch: u64,
    foreground_specs: Arc<[CapabilitySpec]>,
    bot_specs: Arc<[CapabilitySpec]>,
    all_specs: Arc<[CapabilitySpec]>,
    bot_claims: Arc<[GroupClaim]>,
    bot_instructions: Arc<[GroupInstructions]>,
}

impl Default for RegistryState {
    fn default() -> Self {
        Self {
            groups: BTreeMap::new(),
            by_encoded_name: HashMap::new(),
            node_sessions: HashMap::new(),
            next_epoch: 0,
            foreground_specs: Arc::from([]),
            bot_specs: Arc::from([]),
            all_specs: Arc::from([]),
            bot_claims: Arc::from([]),
            bot_instructions: Arc::from([]),
        }
    }
}

impl RegistryState {
    fn rebuild_snapshots(&mut self) {
        self.by_encoded_name.clear();
        let mut foreground_specs = Vec::new();
        let mut bot_specs = Vec::new();
        let mut all_specs = Vec::new();
        let mut claims = Vec::new();
        let mut instructions = Vec::new();

        for (group_name, group) in &self.groups {
            if group.exposure.allows_bot() {
                if let Some(claim) = group
                    .claim
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    claims.push(GroupClaim {
                        group: group_name.clone(),
                        claim: claim.to_owned(),
                    });
                }
                if let Some(inst) = group
                    .instructions
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    instructions.push(GroupInstructions {
                        group: group_name.clone(),
                        instructions: inst.to_owned(),
                    });
                }
            }

            for entry in &group.entries {
                self.by_encoded_name.insert(
                    entry.encoded_spec.name.clone(),
                    (
                        entry.exposure,
                        ResolvedCapability {
                            scope: entry.scope.clone(),
                            epoch: entry.epoch,
                            capability: Arc::clone(&entry.capability),
                        },
                    ),
                );
                all_specs.push(entry.encoded_spec.clone());
                if entry.exposure.allows_foreground() {
                    foreground_specs.push(entry.encoded_spec.clone());
                }
                if entry.exposure.allows_bot() {
                    bot_specs.push(entry.encoded_spec.clone());
                }
            }
        }

        foreground_specs.sort_by(|a, b| a.name.cmp(&b.name));
        bot_specs.sort_by(|a, b| a.name.cmp(&b.name));
        all_specs.sort_by(|a, b| a.name.cmp(&b.name));

        self.foreground_specs = Arc::from(foreground_specs);
        self.bot_specs = Arc::from(bot_specs);
        self.all_specs = Arc::from(all_specs);
        self.bot_claims = Arc::from(claims);
        self.bot_instructions = Arc::from(instructions);
    }
}

/// Active Capability Plane session handle returned when a remote capability node connects.
pub struct CapabilitySession {
    registry: Arc<CapabilityRegistry>,
    source_id: SourceId,
    epoch: u64,
    revoked: CancelToken,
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

    /// Cancellation token fired immediately if the bearer token authenticating this session is revoked.
    #[inline]
    pub fn revoked_token(&self) -> &CancelToken {
        &self.revoked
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

/// Copy-on-write [`CapabilityGroup`] directory, Stage-1 exposure gate, and `Resource` lease coordinator.
pub struct CapabilityRegistry {
    state: RwLock<RegistryState>,
    leases: LeaseManager,
    metrics: Arc<RuntimeMetrics>,
    pending_remote: Arc<RwLock<HashMap<String, PendingRemoteCall>>>,
    remote_seq: Arc<std::sync::atomic::AtomicU64>,
}

impl std::fmt::Debug for CapabilityRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.online_capabilities();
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

    /// Returns the number of currently held [`crate::capability::Resource`] leases.
    #[inline]
    pub fn active_lease_count(&self) -> usize {
        self.leases.active_lease_count()
    }

    /// Returns an `O(1)` snapshot of all online encoded [`CapabilitySpec`]s across all groups.
    pub fn online_capabilities(&self) -> Arc<[CapabilitySpec]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .all_specs,
        )
    }

    /// Returns the Stage-1 filtered `Foreground | Both` [`CapabilitySpec`] set sorted by name.
    pub fn foreground_capabilities(&self) -> Arc<[CapabilitySpec]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .foreground_specs,
        )
    }

    /// Returns the Stage-1 filtered `Bot | Both` [`CapabilitySpec`] set sorted by name.
    pub fn bot_capabilities(&self) -> Arc<[CapabilitySpec]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bot_specs,
        )
    }

    /// Returns sorted `(group, claim)` declarations of online `Bot | Both` groups for Foreground's `Zone 0B`.
    pub fn bot_group_claims(&self) -> Arc<[GroupClaim]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bot_claims,
        )
    }

    /// Returns sorted `(group, instructions)` manuals of online `Bot | Both` groups for Bot's `Zone B0C`.
    pub fn bot_group_instructions(&self) -> Arc<[GroupInstructions]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bot_instructions,
        )
    }

    /// Registers the reserved `"kernel"` built-in capabilities (`(exposure, capability)` pairs).
    pub(crate) fn register_kernel_builtins(
        &self,
        builtins: Vec<(CapabilityExposure, Arc<dyn Capability>)>,
    ) {
        let entries = builtins
            .into_iter()
            .map(|(exposure, capability)| RegisteredCapability {
                encoded_spec: capability.spec().clone(),
                exposure,
                scope: None,
                epoch: None,
                capability,
            })
            .collect();

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.groups.insert(
            KERNEL_GROUP_NAME.to_owned(),
            RegisteredGroupRecord {
                exposure: CapabilityExposure::Both,
                claim: None,
                instructions: None,
                owner_node: None,
                entries,
            },
        );
        state.rebuild_snapshots();
    }

    /// Registers or replaces a local [`CapabilityGroup`] (e.g. an in-process plugin or MCP bridge).
    pub fn register_group(
        &self,
        meta: CapabilityGroupMeta,
        entries: Vec<Arc<dyn Capability>>,
    ) -> Result<()> {
        if meta.name == KERNEL_GROUP_NAME || !is_valid_group_name(&meta.name) {
            return Err(KernelError::InvalidArgument(format!(
                "invalid capability group name '{}' (must be 1..=30 ASCII [a-zA-Z0-9_-], without '__' or reserved 'kernel')",
                meta.name
            )));
        }

        let mut seen_names = HashSet::with_capacity(entries.len());
        let mut registered = Vec::with_capacity(entries.len());
        for capability in entries {
            let raw_spec = capability.spec();
            if !is_valid_capability_name(&raw_spec.name) {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid capability name '{}' in group '{}'",
                    raw_spec.name, meta.name
                )));
            }
            if !seen_names.insert(raw_spec.name.clone()) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate capability name '{}' in group '{}'",
                    raw_spec.name, meta.name
                )));
            }
            let mut encoded_spec = raw_spec.clone();
            encoded_spec.name = encode_capability_name(&meta.name, &raw_spec.name);
            registered.push(RegisteredCapability {
                encoded_spec,
                exposure: meta.exposure,
                scope: None,
                epoch: None,
                capability,
            });
        }

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = state.groups.get(&meta.name)
            && let Some((owner, _)) = &existing.owner_node
        {
            return Err(KernelError::InvalidArgument(format!(
                "local capability group '{}' conflicts with remote node '{}'",
                meta.name, owner
            )));
        }
        state.groups.insert(
            meta.name,
            RegisteredGroupRecord {
                exposure: meta.exposure,
                claim: meta.claim,
                instructions: meta.instructions,
                owner_node: None,
                entries: registered,
            },
        );
        state.rebuild_snapshots();
        Ok(())
    }

    /// Unregisters a local capability group by `group_name`.
    pub fn unregister_group(&self, group_name: &str) -> bool {
        if group_name == KERNEL_GROUP_NAME {
            return false;
        }
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .groups
            .get(group_name)
            .is_some_and(|g| g.owner_node.is_none())
        {
            state.groups.remove(group_name);
            state.rebuild_snapshots();
            true
        } else {
            false
        }
    }

    /// Registers a remote node's capability groups for `authenticated_source`, namespacing each group
    /// under `authenticated_source.id` and superseding any prior epoch for that node.
    pub(crate) fn register_remote(
        self: &Arc<Self>,
        token_id: String,
        authenticated_source: &Source,
        groups: Vec<CapabilityGroup>,
        inbound_tx: &mpsc::Sender<CapabilityServerFrame>,
    ) -> Result<CapabilitySession> {
        let source_id = authenticated_source.id.clone();
        let prepared = prepare_remote_groups(&source_id, groups)?;
        let revoked = CancelToken::new();

        let (epoch, superseded) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            check_remote_group_conflicts(&state.groups, &source_id, &prepared)?;

            state.next_epoch += 1;
            let epoch = state.next_epoch;
            let prev = state.node_sessions.insert(
                source_id.clone(),
                ActiveNodeSession {
                    epoch,
                    token_id,
                    revoked: revoked.clone(),
                },
            );

            state
                .groups
                .retain(|_, g| !matches!(&g.owner_node, Some((owner, _)) if owner == &source_id));

            for (namespaced_group, raw_group) in prepared {
                let mut entries = Vec::with_capacity(raw_group.entries.len());
                for raw_spec in raw_group.entries {
                    let mut encoded_spec = raw_spec.clone();
                    encoded_spec.name = encode_capability_name(&namespaced_group, &raw_spec.name);
                    let remote_cap = Arc::new(RemoteCapability {
                        spec: raw_spec,
                        raw_group: raw_group.name.clone(),
                        source_id: source_id.clone(),
                        epoch,
                        inbound_tx: inbound_tx.clone(),
                        pending: Arc::clone(&self.pending_remote),
                        next_seq: Arc::clone(&self.remote_seq),
                    });
                    entries.push(RegisteredCapability {
                        encoded_spec,
                        exposure: raw_group.exposure,
                        scope: Some(source_id.clone()),
                        epoch: Some(epoch),
                        capability: remote_cap,
                    });
                }
                state.groups.insert(
                    namespaced_group,
                    RegisteredGroupRecord {
                        exposure: raw_group.exposure,
                        claim: raw_group.claim,
                        instructions: raw_group.instructions,
                        owner_node: Some((source_id.clone(), epoch)),
                        entries,
                    },
                );
            }

            state.rebuild_snapshots();
            self.metrics
                .set_active_capability_sessions(state.node_sessions.len());
            (epoch, prev)
        };

        if let Some(old_session) = superseded {
            self.fail_pending_calls(&source_id, old_session.epoch);
            self.leases
                .release_remote_epoch(&source_id, old_session.epoch);
        }

        Ok(CapabilitySession {
            registry: Arc::clone(self),
            source_id,
            epoch,
            revoked,
            closed: false,
        })
    }

    /// Refreshes the liveness [`Heartbeat`] for an in-flight `call_id` owned by `source_id`.
    pub(crate) fn record_remote_progress(
        &self,
        source_id: &SourceId,
        call_id: &str,
        _message: Option<&str>,
    ) -> bool {
        let map = self
            .pending_remote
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

    /// Resolves an incoming [`CapabilityNodeFrame::InvokeResult`] idempotently by `call_id`.
    pub(crate) fn complete_remote_call(
        &self,
        source_id: &SourceId,
        frame: CapabilityNodeFrame,
    ) -> bool {
        let CapabilityNodeFrame::InvokeResult {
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
        } else {
            false
        }
    }

    pub(super) fn disconnect_remote_epoch(&self, source_id: &SourceId, epoch: u64) {
        {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state
                .node_sessions
                .get(source_id)
                .is_some_and(|s| s.epoch == epoch)
            {
                state.node_sessions.remove(source_id);
                state.groups.retain(|_, g| {
                    !matches!(&g.owner_node, Some((owner, ep)) if owner == source_id && *ep == epoch)
                });
                state.rebuild_snapshots();
                self.metrics
                    .set_active_capability_sessions(state.node_sessions.len());
            }
        }

        self.fail_pending_calls(source_id, epoch);
        self.leases.release_remote_epoch(source_id, epoch);
    }

    /// Evicts and disconnects every active remote capability session authenticated by `token_id`.
    pub(crate) fn disconnect_remote_token(&self, token_id: &str) -> usize {
        let evicted: Vec<(SourceId, u64, CancelToken)> = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let matches: Vec<(SourceId, u64, CancelToken)> = state
                .node_sessions
                .iter()
                .filter(|(_, s)| s.token_id == token_id)
                .map(|(src, s)| (src.clone(), s.epoch, s.revoked.clone()))
                .collect();
            if !matches.is_empty() {
                for (src, epoch, _) in &matches {
                    state.node_sessions.remove(src);
                    state.groups.retain(|_, g| {
                        !matches!(&g.owner_node, Some((owner, ep)) if owner == src && *ep == *epoch)
                    });
                }
                state.rebuild_snapshots();
                self.metrics
                    .set_active_capability_sessions(state.node_sessions.len());
            }
            matches
        };

        let count = evicted.len();
        for (src, epoch, revoked) in evicted {
            revoked.cancel();
            self.fail_pending_calls(&src, epoch);
            self.leases.release_remote_epoch(&src, epoch);
        }
        count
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
            let _ = pending.tx.send(Err(KernelError::CapabilityDisconnected {
                source_id: source_id.clone(),
                call_id,
            }));
        }
    }

    /// Resolves `encoded_name` while strictly enforcing Stage-1 exposure isolation for `caller`.
    pub(super) fn resolve_for_caller(
        &self,
        encoded_name: &str,
        caller: &Caller,
    ) -> Result<ResolvedCapability> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((exposure, resolved)) = state.by_encoded_name.get(encoded_name) else {
            return Err(KernelError::CapabilityNotFound {
                name: encoded_name.to_owned(),
            });
        };

        let allowed = match caller {
            Caller::Foreground => exposure.allows_foreground(),
            Caller::Bot { .. } => exposure.allows_bot(),
        };
        if !allowed {
            return Err(KernelError::Unauthorized(format!(
                "capability '{encoded_name}' is not exposed to this caller tier"
            )));
        }

        Ok(resolved.clone())
    }

    /// Acquires all sorted [`crate::capability::Resource`] leases required by `(scope, locks)` atomically.
    pub async fn acquire_leases(
        &self,
        scope: Option<&SourceId>,
        locks: &[String],
        cancel: &CancelToken,
    ) -> Result<ResourceLease> {
        self.leases.acquire(scope, None, locks, cancel).await
    }

    pub(crate) async fn acquire_leases_for_epoch(
        &self,
        scope: Option<&SourceId>,
        epoch: Option<u64>,
        locks: &[String],
        cancel: &CancelToken,
    ) -> Result<ResourceLease> {
        self.leases.acquire(scope, epoch, locks, cancel).await
    }
}

fn prepare_remote_groups(
    source_id: &SourceId,
    groups: Vec<CapabilityGroup>,
) -> Result<Vec<(String, CapabilityGroup)>> {
    let mut prepared = Vec::with_capacity(groups.len());
    let mut seen_groups = HashSet::with_capacity(groups.len());

    for group in groups {
        if !is_valid_group_name(&group.name) || group.name == KERNEL_GROUP_NAME {
            return Err(KernelError::InvalidArgument(format!(
                "invalid remote capability group name '{}'",
                group.name
            )));
        }
        let mut seen_entries = HashSet::with_capacity(group.entries.len());
        for entry in &group.entries {
            if !is_valid_capability_name(&entry.name) {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid remote capability name '{}' in group '{}'",
                    entry.name, group.name
                )));
            }
            if !seen_entries.insert(entry.name.as_str()) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate remote capability name '{}' in group '{}'",
                    entry.name, group.name
                )));
            }
        }
        let namespaced = namespace_remote_group(source_id, &group.name);
        if !seen_groups.insert(namespaced.clone()) {
            return Err(KernelError::InvalidArgument(format!(
                "duplicate remote capability group '{}' after namespacing",
                group.name
            )));
        }
        prepared.push((namespaced, group));
    }
    Ok(prepared)
}

fn check_remote_group_conflicts(
    existing_groups: &BTreeMap<String, RegisteredGroupRecord>,
    source_id: &SourceId,
    prepared: &[(String, CapabilityGroup)],
) -> Result<()> {
    for (namespaced_group, _) in prepared {
        if let Some(existing) = existing_groups.get(namespaced_group) {
            let owned_by_same_node =
                matches!(&existing.owner_node, Some((owner, _)) if owner == source_id);
            if !owned_by_same_node {
                return Err(KernelError::InvalidArgument(format!(
                    "remote capability group '{namespaced_group}' conflicts with an existing group owned by another provider"
                )));
            }
        }
    }
    Ok(())
}

fn fnv1a_32(parts: &[&str]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn namespace_remote_group(source_id: &SourceId, group_name: &str) -> String {
    let prefix = sanitize_group_segment(source_id.as_str());
    let suffix = sanitize_group_segment(group_name);
    let combined = format!("{prefix}_{suffix}");
    if combined.len() <= MAX_GROUP_NAME_LEN {
        return combined;
    }

    // Fold 32-bit FNV-1a into a deterministic 4-hex-char tag so long-prefix nodes never collide.
    let hash = fnv1a_32(&[source_id.as_str(), group_name]);
    let tag = format!("{:04x}", (hash >> 16) ^ (hash & 0xffff));

    if suffix.len().saturating_add(6) <= MAX_GROUP_NAME_LEN {
        let max_prefix = MAX_GROUP_NAME_LEN - suffix.len() - 6;
        let trimmed = prefix[..max_prefix.min(prefix.len())].trim_end_matches('_');
        if trimmed.is_empty() {
            format!("{tag}_{suffix}")
        } else {
            format!("{trimmed}_{tag}_{suffix}")
        }
    } else {
        let max_suffix = MAX_GROUP_NAME_LEN - 5;
        let trimmed = suffix[..max_suffix.min(suffix.len())]
            .trim_start_matches('_')
            .trim_end_matches('_');
        if trimmed.is_empty() {
            tag
        } else {
            format!("{tag}_{trimmed}")
        }
    }
}
