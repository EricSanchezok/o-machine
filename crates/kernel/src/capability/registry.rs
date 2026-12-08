// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`-based copy-on-write `CapabilityRegistry`, `<group>__<tool>` collision-free
//! encoding, Stage-1 exposure gates, unforgeable `Caller` identity, and epoch-safe remote groups.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::capability::{
    AgentExposure, CapabilityGroup, CapabilityGroupSummary, CapabilitySpec, KERNEL_GROUP_NAME,
    decode_capability_name, encode_capability_name, is_valid_capability_name, is_valid_group_name,
    namespace_remote_group,
};
use proto::policy::BotPolicy;
use proto::{Actor, BotId, CapabilityOutput, SourceId, Value};
use serde::{Deserialize, Serialize};

use crate::cancel::CancelToken;
use crate::capability::guard::Heartbeat;
use crate::capability::lease::{LeaseManager, ResourceLease, interpolate_locks};
use crate::capability::validate::{CapabilityRejection, CompiledSchema, build_not_found_rejection};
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

    /// Converts this kernel-internal [`Caller`] into its canonical wire [`Actor`].
    #[must_use]
    pub fn to_actor(&self) -> Actor {
        match self {
            Self::Foreground => Actor::Foreground,
            Self::Bot { id, name, hop } => Actor::Bot {
                id: id.clone(),
                name: name.clone(),
                role: None,
                hop: *hop,
            },
        }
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
    /// Optional active [`BotPolicy`] when invoked by a specialist `Bot` (`None` for Foreground).
    pub bot_policy: Option<Arc<BotPolicy>>,
    /// Authoritative read-only `Bot.labels` snapshot when invoked by a specialist `Bot`
    /// (empty map for Foreground).
    pub bot_labels: Arc<BTreeMap<String, String>>,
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
            bot_policy: None,
            bot_labels: Arc::clone(crate::hook::empty_bot_labels()),
        }
    }

    /// Attaches the calling specialist `Bot`'s active [`BotPolicy`] for runtime enforcement.
    #[must_use]
    pub fn with_bot_policy(mut self, policy: Option<Arc<BotPolicy>>) -> Self {
        self.bot_policy = policy;
        self
    }

    /// Attaches the calling specialist `Bot`'s authoritative read-only coordinate labels.
    #[must_use]
    pub fn with_bot_labels(mut self, labels: Arc<BTreeMap<String, String>>) -> Self {
        self.bot_labels = labels;
        self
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

/// Universal capability execution interface for built-ins, local plugins, and remote extensions.
#[async_trait]
pub trait Capability: Send + Sync {
    /// Returns the raw declarative specification of this capability within its group.
    fn spec(&self) -> &CapabilitySpec;

    /// Computes local lock keys for `args` (defaults to interpolating `{field}` templates in `spec().locks`).
    fn locks(&self, args: &Value) -> Vec<String> {
        interpolate_locks(&self.spec().locks, args)
    }

    /// Executes the capability with JSON arguments and runtime context, returning multimodal
    /// [`CapabilityOutput`] (`parts` + domain `is_error` flag) or a kernel/transport [`KernelError`].
    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<CapabilityOutput>;
}

/// Metadata header when registering a local [`CapabilityGroup`] into [`CapabilityRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityGroupMeta {
    /// Group identifier (`1..=30` ASCII `[a-zA-Z0-9_-]`, no `"__"`, not `"kernel"`).
    pub name: String,
    /// Stage-1 exposure gate (`Foreground`, `Bot`, or `Both`).
    pub exposure: AgentExposure,
    /// Concise capability claim surfaced in Foreground's `Zone 0B` when `exposure.allows_bot()`.
    pub claim: Option<String>,
    /// Operational instructions injected into Bot's `Zone B0C` when `exposure.allows_bot()`.
    pub instructions: Option<String>,
}

pub use proto::capability::GroupClaim;

/// Sorted `(group, instructions)` pair rendered into a Bot's `Zone B0C` system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupInstructions {
    /// Registered group name.
    pub group: String,
    /// Group-level operational instructions.
    pub instructions: String,
}

/// Validated remote capability group plus its constructed [`Capability`] bridges.
pub(crate) struct RemoteCapabilityGroup {
    pub(crate) namespaced_name: String,
    pub(crate) group: CapabilityGroup,
    pub(crate) handlers: Vec<Arc<dyn Capability>>,
}

#[derive(Clone)]
pub(super) struct ResolvedCapability {
    pub(super) scope: Option<SourceId>,
    pub(super) epoch: Option<u64>,
    pub(super) schema: Option<Arc<CompiledSchema>>,
    pub(super) capability: Arc<dyn Capability>,
}

struct RegisteredCapability {
    encoded_spec: CapabilitySpec,
    exposure: AgentExposure,
    scope: Option<SourceId>,
    epoch: Option<u64>,
    schema: Option<Arc<CompiledSchema>>,
    capability: Arc<dyn Capability>,
}

struct RegisteredGroupRecord {
    exposure: AgentExposure,
    claim: Option<String>,
    instructions: Option<String>,
    owner_node: Option<(SourceId, u64)>,
    entries: Vec<RegisteredCapability>,
}

struct RegistryState {
    groups: BTreeMap<String, RegisteredGroupRecord>,
    by_encoded_name: HashMap<String, (AgentExposure, ResolvedCapability)>,
    foreground_specs: Arc<[CapabilitySpec]>,
    bot_specs: Arc<[CapabilitySpec]>,
    all_specs: Arc<[CapabilitySpec]>,
    group_summaries: Arc<[CapabilityGroupSummary]>,
    bot_claims: Arc<[GroupClaim]>,
    bot_instructions: Arc<[GroupInstructions]>,
}

impl Default for RegistryState {
    fn default() -> Self {
        Self {
            groups: BTreeMap::new(),
            by_encoded_name: HashMap::new(),
            foreground_specs: Arc::from([]),
            bot_specs: Arc::from([]),
            all_specs: Arc::from([]),
            group_summaries: Arc::from([]),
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
        let mut group_summaries = Vec::with_capacity(self.groups.len());
        let mut claims = Vec::new();
        let mut instructions = Vec::new();

        for (group_name, group) in &self.groups {
            let clean_claim = group
                .claim
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let clean_instructions = group
                .instructions
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);

            if group.exposure.allows_bot() {
                if let Some(claim) = &clean_claim {
                    claims.push(GroupClaim {
                        group: group_name.clone(),
                        claim: claim.clone(),
                    });
                }
                if let Some(inst) = &clean_instructions {
                    instructions.push(GroupInstructions {
                        group: group_name.clone(),
                        instructions: inst.clone(),
                    });
                }
            }

            let mut group_entries = Vec::with_capacity(group.entries.len());
            for entry in &group.entries {
                self.by_encoded_name.insert(
                    entry.encoded_spec.name.clone(),
                    (
                        entry.exposure,
                        ResolvedCapability {
                            scope: entry.scope.clone(),
                            epoch: entry.epoch,
                            schema: entry.schema.clone(),
                            capability: Arc::clone(&entry.capability),
                        },
                    ),
                );
                all_specs.push(entry.encoded_spec.clone());
                group_entries.push(entry.encoded_spec.clone());
                if entry.exposure.allows_foreground() {
                    foreground_specs.push(entry.encoded_spec.clone());
                }
                if entry.exposure.allows_bot() {
                    bot_specs.push(entry.encoded_spec.clone());
                }
            }
            group_entries.sort_by(|a, b| a.name.cmp(&b.name));
            group_summaries.push(CapabilityGroupSummary {
                name: group_name.clone(),
                owner: group.owner_node.as_ref().map(|(src, _)| src.clone()),
                exposure: group.exposure,
                claim: clean_claim,
                instructions: clean_instructions,
                entries: group_entries,
            });
        }

        foreground_specs.sort_by(|a, b| a.name.cmp(&b.name));
        bot_specs.sort_by(|a, b| a.name.cmp(&b.name));
        all_specs.sort_by(|a, b| a.name.cmp(&b.name));

        self.foreground_specs = Arc::from(foreground_specs);
        self.bot_specs = Arc::from(bot_specs);
        self.all_specs = Arc::from(all_specs);
        self.group_summaries = Arc::from(group_summaries);
        self.bot_claims = Arc::from(claims);
        self.bot_instructions = Arc::from(instructions);
    }
}

/// Copy-on-write [`CapabilityGroup`] directory, Stage-1 exposure gate, and `Resource` lease coordinator.
pub struct CapabilityRegistry {
    state: RwLock<RegistryState>,
    leases: LeaseManager,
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

    /// Creates an empty [`CapabilityRegistry`] reporting live lease gauges into `metrics`.
    pub fn with_metrics(metrics: Arc<RuntimeMetrics>) -> Self {
        Self {
            state: RwLock::new(RegistryState::default()),
            leases: LeaseManager::with_metrics(metrics),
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

    /// Returns structured summaries of all online capability groups (with owner, exposure, claim,
    /// instructions, and entries) sorted deterministically by group name.
    pub fn online_groups(&self) -> Arc<[CapabilityGroupSummary]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .group_summaries,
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

    /// Returns the sorted `Bot | Both` [`CapabilitySpec`] set permitted by `policy`
    /// (`AgentExposure::allows_bot()` intersected with every layer in `policy.layers`).
    pub fn bot_capabilities_for(&self, policy: &BotPolicy) -> Arc<[CapabilitySpec]> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if policy.is_unrestricted_capabilities() {
            return Arc::clone(&state.bot_specs);
        }
        let mut specs = Vec::new();
        for (group_name, group) in &state.groups {
            for entry in &group.entries {
                if entry.exposure.allows_bot()
                    && policy.allows_capability(
                        &entry.encoded_spec.name,
                        group_name,
                        entry.scope.as_ref(),
                    )
                {
                    specs.push(entry.encoded_spec.clone());
                }
            }
        }
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        Arc::from(specs)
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

    /// Returns sorted `(group, instructions)` manuals restricted to groups that have at least one
    /// capability permitted by `policy`.
    pub fn bot_group_instructions_for(&self, policy: &BotPolicy) -> Arc<[GroupInstructions]> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if policy.is_unrestricted_capabilities() {
            return Arc::clone(&state.bot_instructions);
        }
        let mut instructions = Vec::new();
        for (group_name, group) in &state.groups {
            if !group.exposure.allows_bot() {
                continue;
            }
            let Some(inst) = group
                .instructions
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let has_allowed_entry = group.entries.iter().any(|entry| {
                entry.exposure.allows_bot()
                    && policy.allows_capability(
                        &entry.encoded_spec.name,
                        group_name,
                        entry.scope.as_ref(),
                    )
            });
            if has_allowed_entry {
                instructions.push(GroupInstructions {
                    group: group_name.clone(),
                    instructions: inst.to_owned(),
                });
            }
        }
        Arc::from(instructions)
    }

    /// Registers the reserved `"kernel"` built-in capabilities (`(exposure, capability)` pairs).
    pub(crate) fn register_kernel_builtins(
        &self,
        builtins: Vec<(AgentExposure, Arc<dyn Capability>)>,
    ) {
        let entries = builtins
            .into_iter()
            .map(|(exposure, capability)| {
                let encoded_spec = capability.spec().clone();
                let schema =
                    CompiledSchema::compile(&encoded_spec.name, &encoded_spec.params_schema)
                        .map(Arc::new);
                RegisteredCapability {
                    encoded_spec,
                    exposure,
                    scope: None,
                    epoch: None,
                    schema,
                    capability,
                }
            })
            .collect();

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.groups.insert(
            KERNEL_GROUP_NAME.to_owned(),
            RegisteredGroupRecord {
                exposure: AgentExposure::Both,
                claim: None,
                instructions: None,
                owner_node: None,
                entries,
            },
        );
        state.rebuild_snapshots();
    }

    /// Registers or replaces a local [`CapabilityGroup`] (e.g. an in-process plugin).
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
            let schema = CompiledSchema::compile(&encoded_spec.name, &encoded_spec.params_schema)
                .map(Arc::new);
            registered.push(RegisteredCapability {
                encoded_spec,
                exposure: meta.exposure,
                scope: None,
                epoch: None,
                schema,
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
                "local capability group '{}' conflicts with remote extension '{}'",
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

    /// Pre-validates remote [`CapabilityGroup`] definitions and checks for cross-owner conflicts
    /// before mutating any kernel registry.
    pub(crate) fn validate_remote_groups(
        &self,
        source_id: &SourceId,
        groups: Vec<CapabilityGroup>,
    ) -> Result<Vec<(String, CapabilityGroup)>> {
        let prepared = prepare_remote_groups(source_id, groups)?;
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        check_remote_group_conflicts(&state.groups, source_id, &prepared)?;
        Ok(prepared)
    }

    /// Atomically replaces every remote [`CapabilityGroup`] owned by `source_id` under `epoch`.
    pub(crate) fn replace_remote_groups(
        &self,
        source_id: &SourceId,
        epoch: u64,
        groups: Vec<RemoteCapabilityGroup>,
    ) -> Result<bool> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for item in &groups {
            if let Some(existing) = state.groups.get(&item.namespaced_name) {
                let owned_by_same =
                    matches!(&existing.owner_node, Some((owner, _)) if owner == source_id);
                if !owned_by_same {
                    return Err(KernelError::InvalidArgument(format!(
                        "remote capability group '{}' conflicts with an existing group owned by another provider",
                        item.namespaced_name
                    )));
                }
            }
        }

        let had_existing = state
            .groups
            .values()
            .any(|g| matches!(&g.owner_node, Some((owner, _)) if owner == source_id));
        let has_new = !groups.is_empty();
        state
            .groups
            .retain(|_, g| !matches!(&g.owner_node, Some((owner, _)) if owner == source_id));

        for RemoteCapabilityGroup {
            namespaced_name,
            group: raw_group,
            handlers,
        } in groups
        {
            let mut entries = Vec::with_capacity(handlers.len());
            for capability in handlers {
                let mut encoded_spec = capability.spec().clone();
                encoded_spec.name = encode_capability_name(&namespaced_name, &encoded_spec.name);
                let schema =
                    CompiledSchema::compile(&encoded_spec.name, &encoded_spec.params_schema)
                        .map(Arc::new);
                entries.push(RegisteredCapability {
                    encoded_spec,
                    exposure: raw_group.exposure,
                    scope: Some(source_id.clone()),
                    epoch: Some(epoch),
                    schema,
                    capability,
                });
            }
            state.groups.insert(
                namespaced_name,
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
        Ok(had_existing || has_new)
    }

    /// Atomically removes remote groups and releases held leases bound to `(source_id, epoch)`.
    /// Returns `true` when at least one remote group was removed.
    pub(crate) fn unregister_remote_epoch(&self, source_id: &SourceId, epoch: u64) -> bool {
        let removed = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = state.groups.len();
            state.groups.retain(|_, g| {
                !matches!(&g.owner_node, Some((owner, ep)) if owner == source_id && *ep == epoch)
            });
            let changed = state.groups.len() != before;
            if changed {
                state.rebuild_snapshots();
            }
            changed
        };
        self.leases.release_remote_epoch(source_id, epoch);
        removed
    }

    /// Releases every resource lease held by a superseded `(source_id, epoch)`.
    pub(crate) fn release_remote_epoch_leases(&self, source_id: &SourceId, epoch: u64) {
        self.leases.release_remote_epoch(source_id, epoch);
    }

    /// Resolves `encoded_name` while strictly enforcing Stage-1 exposure isolation and any
    /// active per-Bot [`BotPolicy`] capability filter layers for `caller`, returning visibility-safe
    /// semantic rejection details on mismatch.
    pub(super) fn resolve_for_caller(
        &self,
        encoded_name: &str,
        caller: &Caller,
        policy: Option<&BotPolicy>,
    ) -> std::result::Result<ResolvedCapability, CapabilityRejection> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((exposure, resolved)) = state.by_encoded_name.get(encoded_name) else {
            let visible_names = collect_visible_names(&state, caller, policy);
            return Err(build_not_found_rejection(encoded_name, &visible_names));
        };

        let (group_name, _) = decode_capability_name(encoded_name);
        match caller {
            Caller::Foreground if !exposure.allows_foreground() => {
                return Err(CapabilityRejection::NotExposedToForeground {
                    name: encoded_name.to_owned(),
                    group: group_name.to_owned(),
                });
            }
            Caller::Bot { .. } if !exposure.allows_bot() => {
                return Err(CapabilityRejection::NotExposedToBot {
                    name: encoded_name.to_owned(),
                });
            }
            _ => {}
        }
        if caller.is_bot()
            && let Some(bot_policy) = policy
            && !bot_policy.allows_capability(encoded_name, group_name, resolved.scope.as_ref())
        {
            return Err(CapabilityRejection::DeniedByBotPolicy {
                name: encoded_name.to_owned(),
            });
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

fn collect_visible_names<'a>(
    state: &'a RegistryState,
    caller: &Caller,
    policy: Option<&BotPolicy>,
) -> Vec<&'a str> {
    match caller {
        Caller::Foreground => state
            .foreground_specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect(),
        Caller::Bot { .. } => {
            if policy.is_none_or(BotPolicy::is_unrestricted_capabilities) {
                return state
                    .bot_specs
                    .iter()
                    .map(|spec| spec.name.as_str())
                    .collect();
            }
            let mut names = Vec::new();
            if let Some(bot_policy) = policy {
                for (group_name, group) in &state.groups {
                    for entry in &group.entries {
                        if entry.exposure.allows_bot()
                            && bot_policy.allows_capability(
                                &entry.encoded_spec.name,
                                group_name,
                                entry.scope.as_ref(),
                            )
                        {
                            names.push(entry.encoded_spec.name.as_str());
                        }
                    }
                }
            }
            names.sort_unstable();
            names
        }
    }
}
