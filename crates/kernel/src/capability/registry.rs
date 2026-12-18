// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`-based copy-on-write `CapabilityRegistry`, `<group>__<tool>` collision-free
//! encoding, Stage-1 exposure gates, unforgeable `Caller` identity, and epoch-safe remote groups.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::capability::{
    AgentExposure, CapabilityGroup, CapabilityGroupSummary, CapabilitySpec, InvocationChannel,
    InvocationSurface, KERNEL_CAPABILITY_TALK, KERNEL_GROUP_NAME, WORKSPACE_EXEC_OPERATION,
    WORKSPACE_INTERFACE_NAME, decode_capability_name, derive_cli_group_aliases,
    encode_capability_name, format_cli_capability_command, is_valid_capability_name,
    is_valid_group_name, is_workspace_shell_capability, link_capability_template,
    link_schema_descriptions, namespace_remote_group, resolve_lock_keys,
    validate_capability_group_contracts,
};
use proto::control::BotCapabilityEntry;
use proto::policy::BotPolicy;
use proto::{Actor, BotId, CapabilityOutput, SourceId, Value};
use tracing::warn;

use crate::cancel::CancelToken;
use crate::capability::guard::Heartbeat;
use crate::capability::lease::{LeaseManager, ResourceLease};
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
    /// Cooperative detach token fired for `InterruptPolicy::Detach` capabilities on `Priority::High`
    /// or `Priority::Urgent` inbox arrivals so backgroundable work hands off and returns its handle.
    pub detach: CancelToken,
    /// Liveness handle resetting the sliding `capability_idle_timeout` watchdog via [`Heartbeat::touch`].
    pub heartbeat: Heartbeat,
    /// Optional active [`BotPolicy`] when invoked by a specialist `Bot` (`None` for Foreground).
    pub bot_policy: Option<Arc<BotPolicy>>,
    /// Authoritative read-only `Bot.labels` snapshot when invoked by a specialist `Bot`
    /// (empty map for Foreground).
    pub bot_labels: Arc<BTreeMap<String, String>>,
    /// Channel through which this capability invocation arrived (`DirectTool` or `CliBridge`).
    pub invocation_channel: InvocationChannel,
}

impl InvokeContext {
    /// Creates an [`InvokeContext`] with a fresh [`Heartbeat`] handle.
    #[must_use]
    pub fn new(caller: Caller, blobs: Arc<dyn BlobStore>, cancel: CancelToken) -> Self {
        Self {
            caller,
            blobs,
            cancel,
            detach: CancelToken::new(),
            heartbeat: Heartbeat::new(),
            bot_policy: None,
            bot_labels: Arc::clone(crate::hook::empty_bot_labels()),
            invocation_channel: InvocationChannel::DirectTool,
        }
    }

    /// Attaches a cooperative detach [`CancelToken`] for `InterruptPolicy::Detach` handlers.
    #[must_use]
    pub fn with_detach(mut self, detach: CancelToken) -> Self {
        self.detach = detach;
        self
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

    /// Sets the [`InvocationChannel`] for this invocation (`DirectTool` or `CliBridge`).
    #[must_use]
    pub const fn with_invocation_channel(mut self, channel: InvocationChannel) -> Self {
        self.invocation_channel = channel;
        self
    }
}

impl std::fmt::Debug for InvokeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvokeContext")
            .field("caller", &self.caller)
            .field("cancelled", &self.cancel.is_cancelled())
            .field("detached", &self.detach.is_cancelled())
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
        resolve_lock_keys(&self.spec().locks, args)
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
    /// Optional portable [`proto::InterfaceContract`] advertised by this group.
    pub interface: Option<proto::InterfaceContract>,
    /// Optional portable interface prerequisites required on the same actor for this group to be active.
    pub requires: Vec<proto::InterfaceRequirement>,
    /// Concise capability claim surfaced in Foreground's delegatable-groups section when
    /// `exposure.allows_bot()`.
    pub claim: Option<String>,
    /// Operational instructions injected into actors mounting this group (Foreground, Bot, or Both
    /// according to `exposure`).
    pub instructions: Option<String>,
}

pub use proto::capability::{GroupClaim, GroupInstructions};

/// Unsatisfied companion prerequisite for an explicitly requested Bot capability group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MissingGroupPrerequisite {
    /// At least one online Bot group in `alternatives` satisfies the required interface.
    OnlineAlternatives(Vec<String>),
    /// No currently online Bot group provides this required interface and operations.
    NoOnlineProvider(proto::InterfaceRequirement),
}

fn find_mounted_workspace_exec_tool(
    groups: &BTreeMap<String, RegisteredGroupRecord>,
    active: &BTreeMap<&str, Vec<&RegisteredCapability>>,
) -> Option<String> {
    for (group_name, entries) in active {
        let is_ws = groups
            .get(*group_name)
            .and_then(|g| g.interface.as_ref())
            .is_some_and(|iface| {
                iface.name() == WORKSPACE_INTERFACE_NAME && iface.version().major == 1
            });
        if !is_ws {
            continue;
        }
        for entry in entries {
            let (_, raw_tool) = decode_capability_name(&entry.encoded_spec.name);
            if raw_tool == WORKSPACE_EXEC_OPERATION && entry.encoded_spec.surface.is_direct() {
                return Some(entry.encoded_spec.name.clone());
            }
        }
    }
    None
}

fn is_cli_bridge_disallowed_entry(
    group_name: &str,
    group_iface: Option<&proto::InterfaceContract>,
    group_owner: Option<&SourceId>,
    raw_tool: &str,
    caller_source: Option<&SourceId>,
) -> bool {
    if group_name == KERNEL_GROUP_NAME && raw_tool == KERNEL_CAPABILITY_TALK {
        return true;
    }
    if is_workspace_shell_capability(group_iface, raw_tool) {
        return true;
    }
    if let (Some(owner), Some(caller)) = (group_owner, caller_source)
        && owner == caller
    {
        return true;
    }
    false
}

/// Computes canonical short CLI aliases over the exact active group set that exposes at least one
/// non-shell callable tool, guaranteeing 1:1 agreement between kernel prompts and `om-call`.
fn derive_active_bot_cli_aliases(
    groups: &BTreeMap<String, RegisteredGroupRecord>,
    active: &BTreeMap<&str, Vec<&RegisteredCapability>>,
) -> BTreeMap<String, String> {
    derive_cli_group_aliases(active.iter().filter_map(|(&group_name, entries)| {
        let rec = groups.get(group_name)?;
        let iface = rec.interface.as_ref();
        let has_non_shell = entries.iter().any(|entry| {
            let (_, raw_tool) = decode_capability_name(&entry.encoded_spec.name);
            !is_workspace_shell_capability(iface, raw_tool)
        });
        has_non_shell.then_some((group_name, iface))
    }))
}

fn default_cli_only_instructions(exec_tool: Option<&str>) -> String {
    match exec_tool {
        Some(tool) => format!(
            "Run `om-call <command> --help` inside `{tool}` to inspect arguments and invoke these commands."
        ),
        None => "Run `om-call <command> --help` inside your mounted workspace shell tool to inspect arguments and invoke these commands.".to_owned(),
    }
}

/// Single-lock capability surface resolved once at the start of an actor turn.
#[derive(Debug, Clone)]
pub(crate) struct CapabilitySurface {
    interfaces: Arc<BTreeMap<String, proto::InterfaceContract>>,
    /// Exact encoded `Direct` specs passed to `Oracle::infer` (`TurnDeps.capability_specs`).
    pub(crate) capabilities: Arc<[CapabilitySpec]>,
    /// Sorted encoded `CliOnly` specs mounted on this actor (empty for Foreground).
    pub(crate) cli_capabilities: Arc<[CapabilitySpec]>,
    /// All mounted capabilities (`Direct` + `CliOnly`, sorted by encoded name) used for
    /// `Skill.requires` matching.
    all_capabilities: Arc<[CapabilitySpec]>,
    /// Foreground-only: unrestricted online Bot capability pool (`Direct` + `CliOnly`, post-pruning)
    /// for atomic skill and group prerequisite resolution.
    bot_capabilities: Arc<[CapabilitySpec]>,
    /// Sorted instructions for every group with >= 1 mounted capability (direct or `CliOnly`).
    pub(crate) group_instructions: Arc<[GroupInstructions]>,
    /// Foreground-only: Bot-delegatable capability group claims (empty for Bots).
    pub(crate) bot_claims: Arc<[GroupClaim]>,
    /// Foreground-only: minimal CNF requirement clauses for each Bot-delegatable group whose
    /// `requires` is non-empty.
    pub(crate) group_required_groups: Arc<BTreeMap<String, Vec<Vec<String>>>>,
}

impl CapabilitySurface {
    pub(crate) fn supports(&self, requirements: &[proto::InterfaceRequirement]) -> bool {
        surface_supports_requirements(&self.interfaces, &self.all_capabilities, requirements)
    }

    pub(crate) fn supports_bot_requirements(
        &self,
        requirements: &[proto::InterfaceRequirement],
    ) -> bool {
        surface_supports_requirements(&self.interfaces, &self.bot_capabilities, requirements)
    }

    /// Returns the sorted CNF requirement clauses from the online Bot capability pool that satisfy
    /// `requirements` (empty when `requirements` is empty).
    ///
    /// Each inner `Vec<String>` is the sorted set of online groups that can satisfy one
    /// [`proto::InterfaceRequirement`] (meaning a Bot needs **at least one** group from each
    /// clause, not every matching provider of the same interface simultaneously).
    #[must_use]
    pub(crate) fn bot_groups_for_requirements(
        &self,
        requirements: &[proto::InterfaceRequirement],
    ) -> Vec<Vec<String>> {
        groups_for_requirements_in_pool(&self.interfaces, &self.bot_capabilities, requirements)
    }
}

fn groups_for_requirements_in_pool(
    interfaces: &BTreeMap<String, proto::InterfaceContract>,
    sorted_capabilities: &[CapabilitySpec],
    requirements: &[proto::InterfaceRequirement],
) -> Vec<Vec<String>> {
    let mut raw_clauses: Vec<Vec<String>> = Vec::with_capacity(requirements.len());
    for required in requirements {
        let mut matching = std::collections::BTreeSet::new();
        for (group, provider) in interfaces {
            if provider.satisfies(&required.interface)
                && required.operations.iter().all(|op| {
                    let name = encode_capability_name(group, op);
                    sorted_capabilities
                        .binary_search_by(|spec| spec.name.cmp(&name))
                        .is_ok()
                })
            {
                matching.insert(group.clone());
            }
        }
        if !matching.is_empty() {
            raw_clauses.push(matching.into_iter().collect());
        }
    }
    // Sort deterministically, deduplicate identical clauses, and apply CNF absorption
    // (`(A) AND (A OR B)` simplifies to `(A)`).
    raw_clauses.sort();
    raw_clauses.dedup();
    let mut minimal: Vec<Vec<String>> = Vec::with_capacity(raw_clauses.len());
    for clause in &raw_clauses {
        let subsumed = raw_clauses
            .iter()
            .any(|other| other.len() < clause.len() && other.iter().all(|g| clause.contains(g)));
        if !subsumed {
            minimal.push(clause.clone());
        }
    }
    minimal
}

fn describe_missing_prerequisites(
    state: &RegistryState,
    missing_reqs: &[&proto::InterfaceRequirement],
) -> Vec<MissingGroupPrerequisite> {
    let mut online_reqs = Vec::new();
    let mut missing_items = Vec::new();
    for &req in missing_reqs {
        let candidates = groups_for_requirements_in_pool(
            &state.group_interfaces,
            &state.bot_all_specs,
            std::slice::from_ref(req),
        );
        if candidates.is_empty() {
            missing_items.push(MissingGroupPrerequisite::NoOnlineProvider(req.clone()));
        } else {
            online_reqs.push(req.clone());
        }
    }
    for clause in
        groups_for_requirements_in_pool(&state.group_interfaces, &state.bot_all_specs, &online_reqs)
    {
        missing_items.push(MissingGroupPrerequisite::OnlineAlternatives(clause));
    }
    missing_items
}

fn surface_supports_requirements(
    interfaces: &BTreeMap<String, proto::InterfaceContract>,
    sorted_capabilities: &[CapabilitySpec],
    requirements: &[proto::InterfaceRequirement],
) -> bool {
    requirements.iter().all(|required| {
        !required.operations.is_empty()
            && interfaces.iter().any(|(group, provider)| {
                provider.satisfies(&required.interface)
                    && required.operations.iter().all(|op| {
                        let name = encode_capability_name(group, op);
                        sorted_capabilities
                            .binary_search_by(|spec| spec.name.cmp(&name))
                            .is_ok()
                    })
            })
    })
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
    interface: Option<proto::InterfaceContract>,
    requires: Vec<proto::InterfaceRequirement>,
    exposure: AgentExposure,
    claim: Option<String>,
    instructions: Option<String>,
    owner_node: Option<(SourceId, u64)>,
    entries: Vec<RegisteredCapability>,
}

struct RegistryState {
    groups: BTreeMap<String, RegisteredGroupRecord>,
    by_encoded_name: HashMap<String, (AgentExposure, ResolvedCapability)>,
    group_interfaces: Arc<BTreeMap<String, proto::InterfaceContract>>,
    foreground_active_groups: HashSet<String>,
    foreground_specs: Arc<[CapabilitySpec]>,
    foreground_instructions: Arc<[GroupInstructions]>,
    bot_direct_specs: Arc<[CapabilitySpec]>,
    bot_cli_specs: Arc<[CapabilitySpec]>,
    bot_all_specs: Arc<[CapabilitySpec]>,
    all_specs: Arc<[CapabilitySpec]>,
    group_summaries: Arc<[CapabilityGroupSummary]>,
    bot_claims: Arc<[GroupClaim]>,
    bot_instructions: Arc<[GroupInstructions]>,
    bot_group_required_groups: Arc<BTreeMap<String, Vec<Vec<String>>>>,
}

impl Default for RegistryState {
    fn default() -> Self {
        Self {
            groups: BTreeMap::new(),
            by_encoded_name: HashMap::new(),
            group_interfaces: Arc::new(BTreeMap::new()),
            foreground_active_groups: HashSet::new(),
            foreground_specs: Arc::from([]),
            foreground_instructions: Arc::from([]),
            bot_direct_specs: Arc::from([]),
            bot_cli_specs: Arc::from([]),
            bot_all_specs: Arc::from([]),
            all_specs: Arc::from([]),
            group_summaries: Arc::from([]),
            bot_claims: Arc::from([]),
            bot_instructions: Arc::from([]),
            bot_group_required_groups: Arc::new(BTreeMap::new()),
        }
    }
}

struct ProjectedBotSurface {
    direct_specs: Vec<CapabilitySpec>,
    cli_specs: Vec<CapabilitySpec>,
    all_specs: Vec<CapabilitySpec>,
    group_instructions: Vec<GroupInstructions>,
    claims: Vec<GroupClaim>,
}

fn clean_optional_text(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn active_entries_satisfy_requirement(
    groups: &BTreeMap<String, RegisteredGroupRecord>,
    active: &BTreeMap<&str, Vec<&RegisteredCapability>>,
    excluding_group: Option<&str>,
    req: &proto::InterfaceRequirement,
) -> bool {
    !req.operations.is_empty()
        && active.iter().any(|(cand_name, cand_entries)| {
            if excluding_group == Some(*cand_name) {
                return false;
            }
            groups
                .get(*cand_name)
                .and_then(|g| g.interface.as_ref())
                .is_some_and(|iface| iface.satisfies(&req.interface))
                && req.operations.iter().all(|op| {
                    let encoded = encode_capability_name(cand_name, op);
                    cand_entries
                        .iter()
                        .any(|entry| entry.encoded_spec.name == encoded)
                })
        })
}

fn prune_groups_fixed_point(
    groups: &BTreeMap<String, RegisteredGroupRecord>,
    active: &mut BTreeMap<&str, Vec<&RegisteredCapability>>,
) {
    loop {
        let to_remove: Vec<&str> = active
            .keys()
            .copied()
            .filter(|group_name| {
                groups.get(*group_name).is_some_and(|group| {
                    !group.requires.is_empty()
                        && !group.requires.iter().all(|req| {
                            active_entries_satisfy_requirement(
                                groups,
                                active,
                                Some(group_name),
                                req,
                            )
                        })
                })
            })
            .collect();
        if to_remove.is_empty() {
            break;
        }
        for name in to_remove {
            active.remove(name);
        }
    }
}

fn collect_permitted_bot_groups<'a>(
    groups: &'a BTreeMap<String, RegisteredGroupRecord>,
    policy: Option<&BotPolicy>,
) -> BTreeMap<&'a str, Vec<&'a RegisteredCapability>> {
    let unrestricted = policy.is_none_or(BotPolicy::is_unrestricted_capabilities);
    let mut active: BTreeMap<&'a str, Vec<&'a RegisteredCapability>> = BTreeMap::new();
    for (group_name, group) in groups {
        let mut allowed = Vec::new();
        for entry in &group.entries {
            if entry.exposure.allows_bot()
                && (unrestricted
                    || policy.is_some_and(|p| {
                        p.allows_capability(
                            &entry.encoded_spec.name,
                            group_name,
                            entry.scope.as_ref(),
                        )
                    }))
            {
                allowed.push(entry);
            }
        }
        if !allowed.is_empty() {
            active.insert(group_name.as_str(), allowed);
        }
    }
    active
}

fn resolve_active_bot_groups<'a>(
    groups: &'a BTreeMap<String, RegisteredGroupRecord>,
    policy: Option<&BotPolicy>,
) -> BTreeMap<&'a str, Vec<&'a RegisteredCapability>> {
    let mut active = collect_permitted_bot_groups(groups, policy);
    prune_groups_fixed_point(groups, &mut active);
    active
}

fn project_bot_surface(
    groups: &BTreeMap<String, RegisteredGroupRecord>,
    active: &BTreeMap<&str, Vec<&RegisteredCapability>>,
) -> ProjectedBotSurface {
    let aliases = derive_active_bot_cli_aliases(groups, active);
    let exec_tool = find_mounted_workspace_exec_tool(groups, active);

    let mut direct_specs = Vec::new();
    let mut cli_specs = Vec::new();
    let mut all_specs = Vec::new();
    let mut group_instructions = Vec::new();
    let mut claims = Vec::new();

    for (group_name, entries) in active {
        let Some(group) = groups.get(*group_name) else {
            continue;
        };
        let group_alias = aliases.get(*group_name).map(String::as_str);
        let mut direct_names = Vec::new();
        let mut cli_commands = Vec::new();
        for entry in entries {
            all_specs.push(entry.encoded_spec.clone());
            if entry.encoded_spec.surface.is_cli_only() {
                cli_specs.push(entry.encoded_spec.clone());
                let (_, raw_tool) = decode_capability_name(&entry.encoded_spec.name);
                cli_commands.push(format_cli_capability_command(group_alias, raw_tool));
            } else {
                direct_specs.push(entry.encoded_spec.clone());
                direct_names.push(entry.encoded_spec.name.clone());
            }
        }
        direct_names.sort();
        cli_commands.sort();

        if let Some(claim) = clean_optional_text(group.claim.as_deref()) {
            claims.push(GroupClaim {
                group: (*group_name).to_owned(),
                claim,
            });
        }
        let clean_inst = clean_optional_text(group.instructions.as_deref());
        if clean_inst.is_some() || !cli_commands.is_empty() {
            group_instructions.push(GroupInstructions {
                group: (*group_name).to_owned(),
                capabilities: direct_names,
                cli_capabilities: cli_commands,
                instructions: clean_inst
                    .unwrap_or_else(|| default_cli_only_instructions(exec_tool.as_deref())),
            });
        }
    }

    direct_specs.sort_by(|a, b| a.name.cmp(&b.name));
    cli_specs.sort_by(|a, b| a.name.cmp(&b.name));
    all_specs.sort_by(|a, b| a.name.cmp(&b.name));

    ProjectedBotSurface {
        direct_specs,
        cli_specs,
        all_specs,
        group_instructions,
        claims,
    }
}

impl RegistryState {
    fn rebuild_snapshots(&mut self) {
        self.by_encoded_name.clear();
        let mut group_interfaces = BTreeMap::new();
        let mut all_specs = Vec::new();
        let mut group_summaries = Vec::with_capacity(self.groups.len());

        for (group_name, group) in &self.groups {
            if let Some(iface) = &group.interface {
                group_interfaces.insert(group_name.clone(), iface.clone());
            }
            let clean_claim = clean_optional_text(group.claim.as_deref());
            let clean_instructions = clean_optional_text(group.instructions.as_deref());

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
            }
            group_entries.sort_by(|a, b| a.name.cmp(&b.name));

            group_summaries.push(CapabilityGroupSummary {
                name: group_name.clone(),
                owner: group.owner_node.as_ref().map(|(src, _)| src.clone()),
                exposure: group.exposure,
                interface: group.interface.clone(),
                requires: group.requires.clone(),
                claim: clean_claim,
                instructions: clean_instructions,
                entries: group_entries,
            });
        }

        // Resolve Foreground active groups via fixed-point prerequisite pruning.
        let (foreground_active_groups, foreground_specs, foreground_instructions) =
            project_foreground_surface(&self.groups);

        // Resolve unrestricted online Bot pool via fixed-point prerequisite pruning.
        let bot_active = resolve_active_bot_groups(&self.groups, None);
        let projected_bot = project_bot_surface(&self.groups, &bot_active);
        let bot_group_required_groups = collect_bot_group_required_groups(
            &self.groups,
            &bot_active,
            &group_interfaces,
            &projected_bot.all_specs,
        );

        all_specs.sort_by(|a, b| a.name.cmp(&b.name));

        self.group_interfaces = Arc::new(group_interfaces);
        self.foreground_active_groups = foreground_active_groups;
        self.foreground_specs = Arc::from(foreground_specs);
        self.foreground_instructions = Arc::from(foreground_instructions);
        self.bot_direct_specs = Arc::from(projected_bot.direct_specs);
        self.bot_cli_specs = Arc::from(projected_bot.cli_specs);
        self.bot_all_specs = Arc::from(projected_bot.all_specs);
        self.all_specs = Arc::from(all_specs);
        self.group_summaries = Arc::from(group_summaries);
        self.bot_claims = Arc::from(projected_bot.claims);
        self.bot_instructions = Arc::from(projected_bot.group_instructions);
        self.bot_group_required_groups = Arc::new(bot_group_required_groups);
    }
}

fn project_foreground_surface(
    groups: &BTreeMap<String, RegisteredGroupRecord>,
) -> (HashSet<String>, Vec<CapabilitySpec>, Vec<GroupInstructions>) {
    let mut fg_active: BTreeMap<&str, Vec<&RegisteredCapability>> = BTreeMap::new();
    for (group_name, group) in groups {
        let allowed: Vec<&RegisteredCapability> = group
            .entries
            .iter()
            .filter(|entry| entry.exposure.allows_foreground())
            .collect();
        if !allowed.is_empty() {
            fg_active.insert(group_name.as_str(), allowed);
        }
    }
    prune_groups_fixed_point(groups, &mut fg_active);

    let mut active_groups = HashSet::with_capacity(fg_active.len());
    let mut specs = Vec::new();
    let mut instructions = Vec::new();
    for (group_name, entries) in &fg_active {
        active_groups.insert((*group_name).to_owned());
        let mut fg_cap_names = Vec::with_capacity(entries.len());
        for entry in entries {
            fg_cap_names.push(entry.encoded_spec.name.clone());
            specs.push(entry.encoded_spec.clone());
        }
        fg_cap_names.sort();
        if let Some(group) = groups.get(*group_name)
            && let Some(inst) = clean_optional_text(group.instructions.as_deref())
        {
            instructions.push(GroupInstructions {
                group: (*group_name).to_owned(),
                capabilities: fg_cap_names,
                cli_capabilities: Vec::new(),
                instructions: inst,
            });
        }
    }
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    (active_groups, specs, instructions)
}

fn collect_bot_group_required_groups(
    groups: &BTreeMap<String, RegisteredGroupRecord>,
    bot_active: &BTreeMap<&str, Vec<&RegisteredCapability>>,
    group_interfaces: &BTreeMap<String, proto::InterfaceContract>,
    bot_all_specs: &[CapabilitySpec],
) -> BTreeMap<String, Vec<Vec<String>>> {
    let mut out = BTreeMap::new();
    for group_name in bot_active.keys() {
        if let Some(group) = groups.get(*group_name)
            && !group.requires.is_empty()
        {
            let clauses =
                groups_for_requirements_in_pool(group_interfaces, bot_all_specs, &group.requires);
            if !clauses.is_empty() {
                out.insert((*group_name).to_owned(), clauses);
            }
        }
    }
    out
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

    /// Returns sorted `(group, capabilities, instructions)` manuals of online `Foreground | Both`
    /// groups that have at least one mounted Foreground capability.
    pub fn foreground_group_instructions(&self) -> Arc<[GroupInstructions]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .foreground_instructions,
        )
    }

    /// Returns the Stage-1 filtered `Bot | Both` direct [`CapabilitySpec`] set sorted by name.
    pub fn bot_capabilities(&self) -> Arc<[CapabilitySpec]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bot_direct_specs,
        )
    }

    /// Returns the sorted `Bot | Both` direct [`CapabilitySpec`] set permitted by `policy`
    /// (`AgentExposure::allows_bot()` intersected with every layer in `policy.layers`, post-pruning).
    pub fn bot_capabilities_for(&self, policy: &BotPolicy) -> Arc<[CapabilitySpec]> {
        self.bot_surface_for(policy).capabilities
    }

    /// Returns sorted `(group, claim)` declarations of online `Bot | Both` groups for Foreground.
    pub fn bot_group_claims(&self) -> Arc<[GroupClaim]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bot_claims,
        )
    }

    /// Returns sorted `(group, capabilities, cli_capabilities, instructions)` manuals of online
    /// `Bot | Both` groups.
    pub fn bot_group_instructions(&self) -> Arc<[GroupInstructions]> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bot_instructions,
        )
    }

    /// Atomically snapshots Foreground's mounted capabilities, mounted group instructions, and
    /// Bot-delegatable group claims under a single read lock.
    pub(crate) fn foreground_surface(&self) -> CapabilitySurface {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        CapabilitySurface {
            interfaces: Arc::clone(&state.group_interfaces),
            capabilities: Arc::clone(&state.foreground_specs),
            cli_capabilities: Arc::from([]),
            all_capabilities: Arc::clone(&state.foreground_specs),
            bot_capabilities: Arc::clone(&state.bot_all_specs),
            group_instructions: Arc::clone(&state.foreground_instructions),
            bot_claims: Arc::clone(&state.bot_claims),
            group_required_groups: Arc::clone(&state.bot_group_required_groups),
        }
    }

    /// Returns the subset of `requirements` not satisfied by `policy`'s active (post-pruning)
    /// `Bot | Both` capabilities (`Direct` + `CliOnly`).
    pub(crate) fn missing_requirements_for_bot(
        &self,
        policy: &BotPolicy,
        requirements: &[proto::InterfaceRequirement],
    ) -> Vec<proto::InterfaceRequirement> {
        if requirements.is_empty() {
            return Vec::new();
        }
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = resolve_active_bot_groups(&state.groups, Some(policy));
        requirements
            .iter()
            .filter(|req| !active_entries_satisfy_requirement(&state.groups, &active, None, req))
            .cloned()
            .collect()
    }

    /// Returns `true` when `policy` actively mounts at least one Bot capability owned by
    /// `ext_source` (evaluated post-pruning under a single read lock).
    pub(crate) fn bot_mounts_extension(&self, policy: &BotPolicy, ext_source: &SourceId) -> bool {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = resolve_active_bot_groups(&state.groups, Some(policy));
        active
            .values()
            .flatten()
            .any(|entry| entry.scope.as_ref() == Some(ext_source))
    }

    /// Lists every active (`Direct` + `CliOnly`) capability callable by a Bot through the
    /// workspace `om-call` bridge (`capability.bot_list`), excluding `workspace@1.x` `exec`/`proc`,
    /// `kernel.talk` (scripts use `om-call notify`), and self-reentrant tools owned by `caller_source`.
    pub(crate) fn bot_callable_capabilities_for(
        &self,
        policy: &BotPolicy,
        caller_source: Option<&SourceId>,
    ) -> Vec<BotCapabilityEntry> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = resolve_active_bot_groups(&state.groups, Some(policy));
        let aliases = derive_active_bot_cli_aliases(&state.groups, &active);
        let mut out = Vec::new();
        for (group_name, entries) in active {
            let group_rec = state.groups.get(group_name);
            let iface = group_rec.and_then(|group| group.interface.clone());
            let owner = group_rec.and_then(|group| group.owner_node.as_ref().map(|(src, _)| src));
            let alias = aliases.get(group_name).cloned();
            for entry in entries {
                let (_, raw_tool) = decode_capability_name(&entry.encoded_spec.name);
                if is_cli_bridge_disallowed_entry(
                    group_name,
                    iface.as_ref(),
                    owner,
                    raw_tool,
                    caller_source,
                ) {
                    continue;
                }
                out.push(BotCapabilityEntry {
                    name: entry.encoded_spec.name.clone(),
                    group: group_name.to_owned(),
                    alias: alias.clone(),
                    interface: iface.clone(),
                    description: entry.encoded_spec.description.clone(),
                    params_schema: entry.encoded_spec.params_schema.clone(),
                    surface: entry.encoded_spec.surface,
                });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Identifies explicitly permitted Bot groups dropped during fixed-point prerequisite pruning
    /// along with exact online alternative groups (or missing interface providers) needed to mount
    /// them.
    /// Returns sorted names of all currently registered Bot-delegatable capability groups
    /// (excluding the reserved `"kernel"` group).
    pub(crate) fn online_bot_group_names(&self) -> Vec<String> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .groups
            .iter()
            .filter(|(name, rec)| name.as_str() != KERNEL_GROUP_NAME && rec.exposure.allows_bot())
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Returns `true` when `name` is registered strictly as a `Foreground`-only capability group.
    pub(crate) fn is_foreground_only_group(&self, name: &str) -> bool {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .groups
            .get(name)
            .is_some_and(|rec| rec.exposure == AgentExposure::Foreground)
    }

    /// Computes unmet interface prerequisites for explicitly requested skills against `policy`'s
    /// active (post-pruning) Bot capability groups.
    pub(crate) fn missing_skill_prerequisites_for_bot(
        &self,
        policy: &BotPolicy,
        explicit_skills: &[(&str, &[proto::InterfaceRequirement])],
    ) -> Vec<(String, Vec<MissingGroupPrerequisite>)> {
        if explicit_skills.is_empty() {
            return Vec::new();
        }
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = resolve_active_bot_groups(&state.groups, Some(policy));
        let mut report = Vec::new();
        for &(skill_name, reqs) in explicit_skills {
            if reqs.is_empty() {
                continue;
            }
            let missing: Vec<&proto::InterfaceRequirement> = reqs
                .iter()
                .filter(|req| {
                    !active_entries_satisfy_requirement(&state.groups, &active, None, req)
                })
                .collect();
            if missing.is_empty() {
                continue;
            }
            let items = describe_missing_prerequisites(&state, &missing);
            if !items.is_empty() {
                report.push((skill_name.to_owned(), items));
            }
        }
        report
    }

    /// Computes unmet interface prerequisites for capability groups permitted by `policy` that
    /// would be pruned out during fixed-point resolution.
    ///
    /// When `only_groups` is `Some(targets)`, only pruned groups named in `targets` are reported
    /// (preventing unrestricted Bot policies from failing on unrelated online groups whose
    /// companion extensions happen to be offline).
    pub(crate) fn missing_group_prerequisites_for_bot(
        &self,
        policy: &BotPolicy,
        only_groups: Option<&[String]>,
    ) -> Vec<(String, Vec<MissingGroupPrerequisite>)> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let initial = collect_permitted_bot_groups(&state.groups, Some(policy));
        let mut surviving = initial.clone();
        prune_groups_fixed_point(&state.groups, &mut surviving);

        let mut report = Vec::new();
        for group_name in initial.keys() {
            if surviving.contains_key(*group_name) {
                continue;
            }
            if let Some(targets) = only_groups
                && !targets.iter().any(|target| target == group_name)
            {
                continue;
            }
            let Some(group) = state.groups.get(*group_name) else {
                continue;
            };
            // Prefer reporting direct prerequisites absent from `initial` (root causes); fall back
            // to `surviving` only if all direct deps were present in `initial` (e.g. a dependency
            // cycle).
            let direct_missing: Vec<&proto::InterfaceRequirement> = group
                .requires
                .iter()
                .filter(|req| {
                    !active_entries_satisfy_requirement(
                        &state.groups,
                        &initial,
                        Some(group_name),
                        req,
                    )
                })
                .collect();
            let effective_missing = if direct_missing.is_empty() {
                group
                    .requires
                    .iter()
                    .filter(|req| {
                        !active_entries_satisfy_requirement(
                            &state.groups,
                            &surviving,
                            Some(group_name),
                            req,
                        )
                    })
                    .collect()
            } else {
                direct_missing
            };
            if effective_missing.is_empty() {
                continue;
            }
            let missing_items = describe_missing_prerequisites(&state, &effective_missing);
            if !missing_items.is_empty() {
                report.push(((*group_name).to_owned(), missing_items));
            }
        }
        report
    }

    /// Atomically snapshots a `Bot`'s policy-filtered capabilities and group instructions under a
    /// single read lock so both views are derived from the exact same point-in-time registry state.
    pub(crate) fn bot_surface_for(&self, policy: &BotPolicy) -> CapabilitySurface {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if policy.is_unrestricted_capabilities() {
            return CapabilitySurface {
                interfaces: Arc::clone(&state.group_interfaces),
                capabilities: Arc::clone(&state.bot_direct_specs),
                cli_capabilities: Arc::clone(&state.bot_cli_specs),
                all_capabilities: Arc::clone(&state.bot_all_specs),
                bot_capabilities: Arc::from([]),
                group_instructions: Arc::clone(&state.bot_instructions),
                bot_claims: Arc::from([]),
                group_required_groups: Arc::new(BTreeMap::new()),
            };
        }

        let active = resolve_active_bot_groups(&state.groups, Some(policy));
        let projected = project_bot_surface(&state.groups, &active);
        CapabilitySurface {
            interfaces: Arc::clone(&state.group_interfaces),
            capabilities: Arc::from(projected.direct_specs),
            cli_capabilities: Arc::from(projected.cli_specs),
            all_capabilities: Arc::from(projected.all_specs),
            bot_capabilities: Arc::from([]),
            group_instructions: Arc::from(projected.group_instructions),
            bot_claims: Arc::from([]),
            group_required_groups: Arc::new(BTreeMap::new()),
        }
    }

    /// Registers the reserved `"kernel"` built-in capabilities (`(exposure, capability)` pairs).
    pub(crate) fn register_kernel_builtins(
        &self,
        builtins: Vec<(AgentExposure, Arc<dyn Capability>)>,
    ) {
        let linked = compile_linked_entries(
            KERNEL_GROUP_NAME,
            AgentExposure::Both,
            None,
            None,
            None,
            None,
            None,
            builtins,
        );

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.groups.insert(
            KERNEL_GROUP_NAME.to_owned(),
            RegisteredGroupRecord {
                interface: None,
                requires: Vec::new(),
                exposure: AgentExposure::Both,
                claim: None,
                instructions: None,
                owner_node: None,
                entries: linked.entries,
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
        let mut raw_specs = Vec::with_capacity(entries.len());
        let mut resolved_entries = Vec::with_capacity(entries.len());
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
            let effective_exposure = resolve_entry_exposure(&meta.name, meta.exposure, raw_spec)?;
            validate_capability_effect(&meta.name, raw_spec)?;
            raw_specs.push(raw_spec.clone());
            resolved_entries.push((effective_exposure, capability));
        }
        validate_capability_group_contracts(
            &meta.name,
            meta.interface.as_ref(),
            &meta.requires,
            &raw_specs,
            meta.exposure,
        )
        .map_err(KernelError::InvalidArgument)?;

        let linked = compile_linked_entries(
            &meta.name,
            meta.exposure,
            meta.claim,
            meta.instructions,
            None,
            None,
            None,
            resolved_entries,
        );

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
                interface: meta.interface,
                requires: meta.requires,
                exposure: meta.exposure,
                claim: linked.claim,
                instructions: linked.instructions,
                owner_node: None,
                entries: linked.entries,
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
        // Link templates and precompile JSON Schemas strictly outside the global write lock so
        // concurrent Foreground/Bot read locks never block on CPU-bound compilation.
        let mut compiled_groups = Vec::with_capacity(groups.len());
        for RemoteCapabilityGroup {
            namespaced_name,
            group: raw_group,
            handlers,
        } in groups
        {
            let exposure = raw_group.exposure;
            let mut resolved_handlers = Vec::with_capacity(handlers.len());
            for cap in handlers {
                let effective_exposure =
                    resolve_entry_exposure(&namespaced_name, exposure, cap.spec())?;
                resolved_handlers.push((effective_exposure, cap));
            }
            let linked = compile_linked_entries(
                &namespaced_name,
                exposure,
                raw_group.claim,
                raw_group.instructions,
                Some(source_id),
                Some(source_id),
                Some(epoch),
                resolved_handlers,
            );
            compiled_groups.push((
                namespaced_name,
                RegisteredGroupRecord {
                    interface: raw_group.interface,
                    requires: raw_group.requires,
                    exposure,
                    claim: linked.claim,
                    instructions: linked.instructions,
                    owner_node: Some((source_id.clone(), epoch)),
                    entries: linked.entries,
                },
            ));
        }

        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .groups
            .values()
            .any(|g| matches!(&g.owner_node, Some((owner, existing_epoch)) if owner == source_id && *existing_epoch > epoch))
        {
            return Ok(false);
        }
        for (namespaced_name, _) in &compiled_groups {
            if let Some(existing) = state.groups.get(namespaced_name) {
                let owned_by_same =
                    matches!(&existing.owner_node, Some((owner, _)) if owner == source_id);
                if !owned_by_same {
                    return Err(KernelError::InvalidArgument(format!(
                        "remote capability group '{namespaced_name}' conflicts with an existing group owned by another provider"
                    )));
                }
            }
        }

        let had_existing = state
            .groups
            .values()
            .any(|g| matches!(&g.owner_node, Some((owner, _)) if owner == source_id));
        let has_new = !compiled_groups.is_empty();
        state
            .groups
            .retain(|_, g| !matches!(&g.owner_node, Some((owner, _)) if owner == source_id));
        for (namespaced_name, record) in compiled_groups {
            state.groups.insert(namespaced_name, record);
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

    /// Resolves `encoded_name` while strictly enforcing Stage-1 exposure isolation, any active
    /// per-Bot [`BotPolicy`] capability filter layers, group `requires` prerequisites, and
    /// `DirectTool` vs `CliBridge` surface rules.
    pub(super) fn resolve_for_caller(
        &self,
        encoded_name: &str,
        caller: &Caller,
        policy: Option<&BotPolicy>,
        channel: InvocationChannel,
        caller_source: Option<&SourceId>,
    ) -> std::result::Result<ResolvedCapability, CapabilityRejection> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((exposure, resolved)) = state.by_encoded_name.get(encoded_name) else {
            let visible_names =
                collect_visible_names(&state, caller, policy, channel, caller_source);
            return Err(build_not_found_rejection(encoded_name, &visible_names));
        };

        let (group_name, raw_tool_name) = decode_capability_name(encoded_name);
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

        match caller {
            Caller::Foreground => {
                if !state.foreground_active_groups.contains(group_name) {
                    return Err(CapabilityRejection::MissingPrerequisite {
                        name: encoded_name.to_owned(),
                        group: group_name.to_owned(),
                        is_bot: false,
                    });
                }
            }
            Caller::Bot { .. } => {
                let active = resolve_active_bot_groups(&state.groups, policy);
                if !active.contains_key(group_name) {
                    return Err(CapabilityRejection::MissingPrerequisite {
                        name: encoded_name.to_owned(),
                        group: group_name.to_owned(),
                        is_bot: true,
                    });
                }
                if channel == InvocationChannel::DirectTool
                    && resolved.capability.spec().surface == InvocationSurface::CliOnly
                {
                    let aliases = derive_active_bot_cli_aliases(&state.groups, &active);
                    let cli_command = format_cli_capability_command(
                        aliases.get(group_name).map(String::as_str),
                        raw_tool_name,
                    );
                    let exec_tool = find_mounted_workspace_exec_tool(&state.groups, &active);
                    return Err(CapabilityRejection::CliOnlyTool {
                        name: encoded_name.to_owned(),
                        cli_command,
                        exec_tool,
                    });
                }
                if channel == InvocationChannel::CliBridge {
                    if group_name == KERNEL_GROUP_NAME && raw_tool_name == KERNEL_CAPABILITY_TALK {
                        return Err(CapabilityRejection::CliBridgeTalkDisallowed {
                            name: encoded_name.to_owned(),
                        });
                    }
                    let group_rec = state.groups.get(group_name);
                    let group_iface = group_rec.and_then(|rec| rec.interface.as_ref());
                    if is_workspace_shell_capability(group_iface, raw_tool_name) {
                        return Err(CapabilityRejection::NestedWorkspaceExec {
                            name: encoded_name.to_owned(),
                        });
                    }
                    let group_owner =
                        group_rec.and_then(|rec| rec.owner_node.as_ref().map(|(src, _)| src));
                    if let (Some(owner), Some(caller_src)) = (group_owner, caller_source)
                        && owner == caller_src
                    {
                        return Err(CapabilityRejection::CliBridgeSelfReentrant {
                            name: encoded_name.to_owned(),
                        });
                    }
                }
            }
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

struct LinkedGroupEntries {
    claim: Option<String>,
    instructions: Option<String>,
    entries: Vec<RegisteredCapability>,
}

fn resolve_entry_exposure(
    group_name: &str,
    group_exposure: AgentExposure,
    spec: &CapabilitySpec,
) -> Result<AgentExposure> {
    match spec.exposure {
        Some(override_exp) => group_exposure.intersect(override_exp).ok_or_else(|| {
            KernelError::InvalidArgument(format!(
                "capability '{}' exposure '{}' is disjoint from group '{}' exposure '{}'",
                spec.name, override_exp, group_name, group_exposure
            ))
        }),
        None => Ok(group_exposure),
    }
}

fn validate_capability_effect(group_name: &str, spec: &CapabilitySpec) -> Result<()> {
    if let Err((field, pattern)) = spec.effect.validate_patterns() {
        return Err(KernelError::InvalidArgument(format!(
            "capability '{}' in group '{}' has invalid effect.{field} resource pattern '{pattern}'",
            spec.name, group_name
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn compile_linked_entries(
    namespaced_group: &str,
    group_exposure: AgentExposure,
    raw_claim: Option<String>,
    raw_instructions: Option<String>,
    source_for_log: Option<&SourceId>,
    scope: Option<&SourceId>,
    epoch: Option<u64>,
    capabilities: Vec<(AgentExposure, Arc<dyn Capability>)>,
) -> LinkedGroupEntries {
    let raw_names: Vec<String> = capabilities
        .iter()
        .map(|(_, capability)| capability.spec().name.clone())
        .collect();
    let raw_name_refs: Vec<&str> = raw_names.iter().map(String::as_str).collect();
    let mut unresolved = Vec::new();

    let claim = link_optional_text(raw_claim, namespaced_group, &raw_name_refs, &mut unresolved);
    let instructions = link_optional_text(
        raw_instructions,
        namespaced_group,
        &raw_name_refs,
        &mut unresolved,
    );
    let mut entries = Vec::with_capacity(capabilities.len());
    for (exposure, capability) in capabilities {
        let encoded_spec = link_capability_spec(
            capability.spec(),
            group_exposure,
            exposure,
            namespaced_group,
            &raw_name_refs,
            &mut unresolved,
        );
        let schema =
            CompiledSchema::compile(&encoded_spec.name, &encoded_spec.params_schema).map(Arc::new);
        entries.push(RegisteredCapability {
            encoded_spec,
            exposure,
            scope: scope.cloned(),
            epoch,
            schema,
            capability,
        });
    }
    if !unresolved.is_empty() {
        warn!(
            source_id = source_for_log.map(SourceId::as_str),
            group = namespaced_group,
            unresolved = ?unresolved,
            "unresolved capability template symbols during registration"
        );
    }
    LinkedGroupEntries {
        claim,
        instructions,
        entries,
    }
}

fn link_optional_text(
    raw: Option<String>,
    namespaced_group: &str,
    raw_capability_names: &[&str],
    unresolved: &mut Vec<String>,
) -> Option<String> {
    raw.map(|text| {
        let linked = link_capability_template(&text, namespaced_group, raw_capability_names);
        unresolved.extend(linked.unresolved);
        linked.text
    })
}

fn link_capability_spec(
    raw_spec: &CapabilitySpec,
    group_exposure: AgentExposure,
    effective_exposure: AgentExposure,
    namespaced_group: &str,
    raw_capability_names: &[&str],
    unresolved: &mut Vec<String>,
) -> CapabilitySpec {
    let mut encoded = raw_spec.clone();
    encoded.name = encode_capability_name(namespaced_group, &raw_spec.name);
    encoded.exposure = (effective_exposure != group_exposure).then_some(effective_exposure);
    let desc_link =
        link_capability_template(&encoded.description, namespaced_group, raw_capability_names);
    encoded.description = desc_link.text;
    unresolved.extend(desc_link.unresolved);
    unresolved.extend(link_schema_descriptions(
        &mut encoded.params_schema,
        namespaced_group,
        raw_capability_names,
    ));
    encoded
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
            resolve_entry_exposure(&group.name, group.exposure, entry)?;
            validate_capability_effect(&group.name, entry)?;
        }
        validate_capability_group_contracts(
            &group.name,
            group.interface.as_ref(),
            &group.requires,
            &group.entries,
            group.exposure,
        )
        .map_err(KernelError::InvalidArgument)?;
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
    channel: InvocationChannel,
    caller_source: Option<&SourceId>,
) -> Vec<&'a str> {
    match caller {
        Caller::Foreground => state
            .foreground_specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect(),
        Caller::Bot { .. } => {
            let active = resolve_active_bot_groups(&state.groups, policy);
            let mut names = Vec::new();
            for (group_name, entries) in active {
                let group_rec = state.groups.get(group_name);
                let iface = group_rec.and_then(|rec| rec.interface.as_ref());
                let owner = group_rec.and_then(|rec| rec.owner_node.as_ref().map(|(src, _)| src));
                for entry in entries {
                    let include = match channel {
                        InvocationChannel::DirectTool => entry.encoded_spec.surface.is_direct(),
                        InvocationChannel::CliBridge => {
                            let (_, raw_tool) = decode_capability_name(&entry.encoded_spec.name);
                            !is_cli_bridge_disallowed_entry(
                                group_name,
                                iface,
                                owner,
                                raw_tool,
                                caller_source,
                            )
                        }
                    };
                    if include {
                        names.push(entry.encoded_spec.name.as_str());
                    }
                }
            }
            names.sort_unstable();
            names
        }
    }
}
