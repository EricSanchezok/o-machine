// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 3 (`bot`): live specialist `Bot` roster tracker, active opened Bot thread state,
//! project-bound capability policy resolution, multimodal spawn/talk/patch, and Utility naming.

mod naming;
mod stream;
mod thread;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use proto::capability::{
    AgentExposure, CapabilityGroupSummary, KERNEL_GROUP_NAME, namespace_remote_group,
};
use proto::control::{BotSpawnRequest, BotTalkRequest};
use proto::event::{Part, Priority};
use proto::identity::FieldPatch;
use proto::policy::{
    BotPolicy, BotPolicyLayer, BotPolicyPatch, MOUNT_POLICY_LAYER, MountedScope, PolicyRule,
};
use proto::store::{BotPatch, BotQuery, BotRecord, BotStatus, BotSummary as ProtoBotSummary};
use proto::{BotId, ExtensionId};

use crate::contract::{
    BotCapabilityGroupItem, BotDetail, BotHistoryInput, BotMountedScope, BotPatchInput,
    BotProjectRef, BotQueryInput, BotQueryPage, BotRunState, BotSpawnInput, BotSummary,
    BotTalkInput, BotThreadSnapshot, BotUsageSummary, BotsSnapshot, ChatPart, HomieEvent,
    OracleEffortOverridePatch, OracleModelOverridePatch,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::runtime::chat::{generate_idempotency_key, now_epoch_ms};
use crate::runtime::extension::is_workspace_interface_str;
use crate::runtime::oracle::{from_proto_reasoning_effort, to_proto_reasoning_effort};
use crate::runtime::session::refresh_bots_roster;

pub use naming::parse_profile_json;
pub(crate) use stream::{ActiveBotStream, spawn_bot_stream};
pub use thread::{
    BotThreadState, format_tool_args_json, format_tool_output, merge_orphan_process_into_live,
    project_bot_timeline, strip_bot_attribution, summarize_tool_args,
};

use naming::{
    AutoTitleRequest, build_placeholder_profile, build_recent_transcript_excerpt,
    generate_bot_profile, spawn_auto_title_task,
};
use stream::spawn_bot_blob_hydration;

/// Canonical `om-ext-workspace` Bot label key identifying the owning workspace node namespace.
pub const LABEL_WORKSPACE_NODE: &str = "workspace.node";
/// Canonical `om-ext-workspace` Bot label key identifying the logical workspace ID on that node.
pub const LABEL_WORKSPACE_ID: &str = "workspace.id";

const DEFAULT_BOT_HISTORY_LIMIT: usize = 60;
const DEFAULT_BOT_QUERY_LIMIT: usize = 50;
const WORKSPACE_INTERFACE_NAME: &str = "workspace";

/// In-memory projection of specialist Bots mirrored from `oms`, plus the single currently opened
/// Bot thread (if any).
#[derive(Debug, Default)]
pub struct BotState {
    bots: BTreeMap<String, BotSummary>,
    open_thread: Option<BotThreadState>,
}

impl BotState {
    /// Clears all tracked Bots and any open thread state (e.g. when switching paired machines).
    pub fn reset(&mut self) {
        self.bots.clear();
        self.open_thread = None;
    }

    /// Replaces the entire roster from a fresh `bots().roster()` snapshot.
    pub fn replace_roster(&mut self, summaries: &[ProtoBotSummary]) {
        self.bots.clear();
        for summary in summaries {
            let mapped = map_proto_summary(summary);
            self.bots.insert(mapped.id.clone(), mapped);
        }
    }

    /// Applies an incremental `Signal::BotUpdated` delta (removing permanently `Closed` Bots from
    /// the active roster while keeping an open thread updated). Returns updated open thread
    /// snapshot if the currently opened Bot changed.
    pub fn apply_updated(&mut self, summary: &ProtoBotSummary) -> Option<BotThreadSnapshot> {
        let mapped = map_proto_summary(summary);
        if summary.status == BotStatus::Closed {
            self.bots.remove(summary.id.as_str());
        } else {
            self.bots.insert(mapped.id.clone(), mapped.clone());
        }
        if let Some(ref mut thread) = self.open_thread
            && thread.bot_id() == mapped.id
        {
            thread.apply_bot_summary(&mapped);
            return Some(thread.snapshot());
        }
        None
    }

    /// Applies an incremental `Signal::BotStatusChanged` transition, returning
    /// `(previous_state, optional_updated_open_thread)`.
    pub fn apply_status_changed(
        &mut self,
        bot_id: &str,
        name: &str,
        status: BotStatus,
        status_note: Option<&str>,
    ) -> (Option<BotRunState>, Option<BotThreadSnapshot>) {
        let prev = self.bots.get(bot_id).map(|b| b.status);
        let run_state = map_bot_status(status);
        let now_ms = now_epoch_ms();
        if status == BotStatus::Closed {
            self.bots.remove(bot_id);
        } else {
            let entry = self
                .bots
                .entry(bot_id.to_owned())
                .or_insert_with(|| BotSummary {
                    id: bot_id.to_owned(),
                    owner: None,
                    name: name.to_owned(),
                    role: None,
                    model: None,
                    reasoning_effort: None,
                    project: None,
                    status: run_state,
                    status_note: None,
                    updated_at_ms: now_ms,
                });
            name.clone_into(&mut entry.name);
            entry.status = run_state;
            if let Some(note) = status_note {
                entry.status_note = Some(note.to_owned());
            }
            entry.updated_at_ms = now_ms;
        }
        let open_snap = if let Some(ref mut thread) = self.open_thread
            && thread.bot_id() == bot_id
        {
            thread.update_live_summary(Some(name), None, run_state, status_note, now_ms);
            Some(thread.snapshot())
        } else {
            None
        };
        (prev, open_snap)
    }

    pub(crate) fn set_open_thread(&mut self, thread: Option<BotThreadState>) {
        self.open_thread = thread;
    }

    pub(crate) fn open_thread(&self, bot_id: &str) -> Option<&BotThreadState> {
        self.open_thread.as_ref().filter(|t| t.bot_id() == bot_id)
    }

    pub(crate) fn open_thread_mut(&mut self, bot_id: &str) -> Option<&mut BotThreadState> {
        self.open_thread.as_mut().filter(|t| t.bot_id() == bot_id)
    }

    pub(crate) fn active_open_thread(&self) -> Option<&BotThreadState> {
        self.open_thread.as_ref()
    }

    pub(crate) fn active_open_thread_mut(&mut self) -> Option<&mut BotThreadState> {
        self.open_thread.as_mut()
    }

    pub(crate) fn active_open_thread_snapshot(&self) -> Option<BotThreadSnapshot> {
        self.open_thread.as_ref().map(BotThreadState::snapshot)
    }

    /// Builds an ordered [`BotsSnapshot`] (running Bots first, then most recently updated).
    pub fn snapshot(&self) -> BotsSnapshot {
        let mut bots: Vec<BotSummary> = self.bots.values().cloned().collect();
        bots.sort_by(|a, b| {
            let a_rank = status_sort_rank(a.status);
            let b_rank = status_sort_rank(b.status);
            a_rank
                .cmp(&b_rank)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.name.cmp(&b.name))
        });
        let running_count = u32::try_from(
            bots.iter()
                .filter(|b| b.status == BotRunState::Running)
                .count(),
        )
        .unwrap_or(u32::MAX);
        BotsSnapshot {
            bots,
            running_count,
        }
    }
}

const fn status_sort_rank(status: BotRunState) -> u8 {
    match status {
        BotRunState::Running => 0,
        BotRunState::Failed => 1,
        BotRunState::Idle => 2,
        BotRunState::Cancelled => 3,
        BotRunState::Closed => 4,
    }
}

/// Extracts the canonical `workspace@1.0` project coordinate from Bot labels, defaulting an
/// omitted or blank `workspace.id` to `"default"` whenever `workspace.node` is present (matching
/// `extensions/workspace`'s runtime resolution).
pub fn extract_project_ref(labels: &BTreeMap<String, String>) -> Option<BotProjectRef> {
    let node = labels.get(LABEL_WORKSPACE_NODE)?.trim();
    if node.is_empty() {
        return None;
    }
    let workspace_id = labels
        .get(LABEL_WORKSPACE_ID)
        .map(|raw| raw.trim())
        .filter(|raw| !raw.is_empty())
        .unwrap_or("default");
    Some(BotProjectRef {
        node: node.to_owned(),
        workspace_id: workspace_id.to_owned(),
    })
}

fn map_mounted_scope(policy: &BotPolicy) -> BotMountedScope {
    match policy.mounted_groups_summary() {
        MountedScope::All => BotMountedScope::All,
        MountedScope::AllowList(groups) => BotMountedScope::AllowList { groups },
        MountedScope::AllExcept(denied_groups) => BotMountedScope::AllExcept { denied_groups },
        MountedScope::CustomPolicy => BotMountedScope::CustomPolicy,
    }
}

fn mounted_allowlist_groups(policy: &BotPolicy) -> Option<Vec<String>> {
    match policy.mounted_groups_summary() {
        MountedScope::AllowList(groups) => Some(groups),
        MountedScope::All | MountedScope::AllExcept(_) | MountedScope::CustomPolicy => None,
    }
}

fn deterministic_workspace_group_name(node: &str) -> Option<String> {
    let ext_id = ExtensionId::new(node).ok()?;
    Some(namespace_remote_group(&ext_id.source_id(), "ws"))
}

fn map_proto_summary(summary: &ProtoBotSummary) -> BotSummary {
    let role = summary.role.trim();
    BotSummary {
        id: summary.id.as_str().to_owned(),
        owner: summary.owner.as_ref().map(|s| s.as_str().to_owned()),
        name: summary.name.clone(),
        role: (!role.is_empty()).then(|| role.to_owned()),
        model: summary.model.clone(),
        reasoning_effort: summary.reasoning_effort.map(from_proto_reasoning_effort),
        project: extract_project_ref(&summary.labels),
        status: map_bot_status(summary.status),
        status_note: summary.status_note.clone(),
        updated_at_ms: summary.updated_at,
    }
}

pub(super) fn map_proto_detail(record: &BotRecord) -> BotDetail {
    BotDetail {
        id: record.id.as_str().to_owned(),
        owner: record.owner.as_ref().map(|s| s.as_str().to_owned()),
        name: record.name.clone(),
        role: record.role.clone(),
        instructions: record.instructions.clone(),
        model: record.model.clone(),
        reasoning_effort: record.reasoning_effort.map(from_proto_reasoning_effort),
        project: extract_project_ref(&record.labels),
        mounted_scope: map_mounted_scope(&record.policy),
        status: map_bot_status(record.status),
        status_note: record.status_note.clone(),
        total_usage: BotUsageSummary {
            calls: record.total_usage.calls,
            input_tokens: record.total_usage.input_tokens,
            cached_read_tokens: record.total_usage.cached_read_tokens,
            output_tokens: record.total_usage.output_tokens,
            reasoning_tokens: record.total_usage.reasoning_tokens,
            cost_usd: record.total_usage.cost_usd,
        },
        created_at_ms: record.created_at,
        updated_at_ms: record.updated_at,
    }
}

const fn map_bot_status(status: BotStatus) -> BotRunState {
    match status {
        BotStatus::Idle => BotRunState::Idle,
        BotStatus::Running => BotRunState::Running,
        BotStatus::Failed => BotRunState::Failed,
        BotStatus::Cancelled => BotRunState::Cancelled,
        BotStatus::Closed => BotRunState::Closed,
    }
}

fn is_workspace_group(group: &CapabilityGroupSummary, workspace_owners: &HashSet<String>) -> bool {
    group
        .interface
        .as_ref()
        .is_some_and(|iface| iface.name() == WORKSPACE_INTERFACE_NAME)
        || group
            .owner
            .as_ref()
            .is_some_and(|owner| workspace_owners.contains(owner.as_str()))
}

fn map_capability_groups(
    groups: &[CapabilityGroupSummary],
    workspace_owners: &HashSet<String>,
) -> Vec<BotCapabilityGroupItem> {
    let mut items: Vec<BotCapabilityGroupItem> = groups
        .iter()
        .filter(|g| {
            g.name != KERNEL_GROUP_NAME
                && matches!(g.exposure, AgentExposure::Bot | AgentExposure::Both)
        })
        .map(|g| BotCapabilityGroupItem {
            name: g.name.clone(),
            owner: g.owner.as_ref().map(|s| s.as_str().to_owned()),
            interface: g.interface.as_ref().map(ToString::to_string),
            claim: g.claim.clone(),
            tool_count: u32::try_from(g.entries.len()).unwrap_or(u32::MAX),
            is_workspace: is_workspace_group(g, workspace_owners),
        })
        .collect();
    items.sort_by(|a, b| {
        a.is_workspace
            .cmp(&b.is_workspace)
            .reverse()
            .then_with(|| a.name.cmp(&b.name))
    });
    items
}

/// Resolves the canonical `workspace@1.0` capability group name owned by `node` (e.g.
/// `owner == "ext:<node>"`), returning `None` if that workspace node is currently offline.
fn resolve_workspace_group_name(node: &str, groups: &[BotCapabilityGroupItem]) -> Option<String> {
    let expected_owner = format!("ext:{node}");
    groups
        .iter()
        .find(|g| g.is_workspace && g.owner.as_deref() == Some(expected_owner.as_str()))
        .map(|g| g.name.clone())
}

/// Computes the canonical `"mount"` capability group list for a project-bound Bot:
/// - Always includes the bound project node's exact workspace capability group (when online).
/// - Excludes every OTHER workspace node's capability group so commands never misroute across nodes.
/// - Includes either caller-selected non-workspace groups OR all online non-workspace delegatable
///   groups when `explicit_groups` is `None` (instant-chat default).
fn compute_project_mount_groups(
    project: &BotProjectRef,
    explicit_groups: Option<&[String]>,
    catalog: &[BotCapabilityGroupItem],
    extra_excluded_ws: Option<&str>,
) -> Vec<String> {
    let mut all_ws_names: HashSet<&str> = catalog
        .iter()
        .filter(|g| g.is_workspace)
        .map(|g| g.name.as_str())
        .collect();
    if let Some(extra) = extra_excluded_ws {
        all_ws_names.insert(extra);
    }

    let mut out = Vec::new();
    if let Some(target_ws) = resolve_workspace_group_name(&project.node, catalog) {
        out.push(target_ws);
    }

    match explicit_groups {
        Some(selected) => {
            for name in selected {
                let trimmed = name.trim();
                if !trimmed.is_empty()
                    && !all_ws_names.contains(trimmed)
                    && !out.iter().any(|existing| existing == trimmed)
                {
                    out.push(trimmed.to_owned());
                }
            }
        }
        None => {
            for item in catalog {
                if !item.is_workspace && !out.iter().any(|existing| existing == &item.name) {
                    out.push(item.name.clone());
                }
            }
        }
    }
    out
}

impl HomieRuntime {
    /// Returns the current [`BotsSnapshot`].
    pub fn bot_snapshot(&self) -> BotsSnapshot {
        self.shared.read_state().bots.snapshot()
    }

    /// Returns the currently opened [`BotThreadSnapshot`], if any.
    pub fn bot_thread_snapshot(&self) -> Option<BotThreadSnapshot> {
        self.shared.read_state().bots.active_open_thread_snapshot()
    }

    /// Lists online Bot-delegatable capability groups from `capability.list`.
    pub async fn list_bot_capability_groups(&self) -> Result<Vec<BotCapabilityGroupItem>> {
        let session = self.active_session()?;
        let (has_catalog, mut workspace_owners) = {
            let guard = self.shared.read_state();
            (
                guard.extensions.has_catalog(),
                guard.extensions.workspace_owner_ids(),
            )
        };
        if !has_catalog && let Ok(exts) = session.client.extensions().list().await {
            for ext in exts {
                let provides_ws = ext
                    .interfaces
                    .iter()
                    .any(|iface| iface.name() == WORKSPACE_INTERFACE_NAME)
                    || ext
                        .provides
                        .iter()
                        .any(|contract| is_workspace_interface_str(&contract.to_string()));
                if provides_ws {
                    workspace_owners.insert(format!("ext:{}", ext.id));
                }
            }
        }
        let snap = session.client.runtime().capabilities().await?;
        Ok(map_capability_groups(&snap.groups, &workspace_owners))
    }

    /// Queries active or archived specialist Bots via `bot.query`.
    pub async fn query_bots(&self, input: &BotQueryInput) -> Result<BotQueryPage> {
        let session = self.active_session()?;
        let keyword = input
            .keyword
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let limit = input
            .limit
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_BOT_QUERY_LIMIT);

        let query = BotQuery {
            status: input.archived.then_some(BotStatus::Closed),
            keyword,
            limit,
            ..BotQuery::default()
        };
        let page = session.client.bots().query(&query).await?;
        let items: Vec<BotSummary> = page
            .items
            .iter()
            .filter(|item| input.archived || item.status != BotStatus::Closed)
            .map(map_proto_summary)
            .collect();
        Ok(BotQueryPage {
            items,
            has_more: page.next_cursor.is_some(),
        })
    }

    /// Opens a specialist Bot thread (`Some(bot_id)`), hydrating `bot.get` + `Timeline::Bot` and
    /// attaching (or hot-swapping) the reusable session-scoped Bot `WS /v1/signal` stream; or
    /// detaches (`None`) at zero cost.
    pub async fn open_bot(&self, bot_id: Option<&str>) -> Result<Option<BotThreadSnapshot>> {
        let Some(raw_id) = bot_id.map(str::trim).filter(|s| !s.is_empty()) else {
            let _ = self.shared.next_bot_open_gen();
            self.shared.stop_active_bot_stream();
            self.shared.write_state().bots.set_open_thread(None);
            self.shared.emit(HomieEvent::BotThreadChanged(None));
            return Ok(None);
        };

        let session = self.active_session()?;
        let parsed = parse_bot_id(raw_id)?;

        // Short-circuit redundant `open_bot(same_id)` calls (e.g. `BotsView` selecting the Bot
        // right after `spawn_bot` already attached its thread and live stream).
        let already_open = {
            let guard = self.shared.read_state();
            guard.bots.open_thread(parsed.as_str()).and_then(|thread| {
                let live_ok = thread.status() == BotRunState::Closed
                    || self
                        .shared
                        .has_active_bot_stream_for(session.generation, &parsed);
                live_ok.then(|| thread.snapshot())
            })
        };
        if let Some(existing_snap) = already_open {
            return Ok(Some(existing_snap));
        }

        let open_gen = self.shared.next_bot_open_gen();
        let record = session
            .client
            .bots()
            .get(&parsed)
            .await?
            .ok_or_else(|| HomieError::InvalidArgument(format!("bot '{raw_id}' not found")))?;

        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        if !self.shared.is_current_bot_open(open_gen) {
            return Ok(None);
        }

        let detail = map_proto_detail(&record);
        let timeline = format!("bot:{parsed}");

        // Keep already loaded pages on a same-Bot reconnect. Install the target
        // before starting the signal stream so it can receive live frames.
        let retained = {
            let mut guard = self.shared.write_state();
            if let Some(thread) = guard.bots.open_thread_mut(parsed.as_str()) {
                thread.replace_detail(detail);
                true
            } else {
                guard
                    .bots
                    .set_open_thread(Some(BotThreadState::new(detail, session.source_id.clone())));
                false
            }
        };

        let stream_cancel = if record.status == BotStatus::Closed {
            self.shared.stop_active_bot_stream();
            None
        } else {
            Some(self.shared.attach_bot_stream(&session, parsed.clone()))
        };

        let page = match session
            .client
            .timeline()
            .events_before(&timeline, None, Some(DEFAULT_BOT_HISTORY_LIMIT))
            .await
        {
            Ok(page) => page,
            Err(err) => {
                if self.shared.is_current_bot_open(open_gen) {
                    self.shared.stop_active_bot_stream();
                    if !retained {
                        self.shared.write_state().bots.set_open_thread(None);
                        self.shared.emit(HomieEvent::BotThreadChanged(None));
                    }
                }
                return Err(err.into());
            }
        };

        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        if !self.shared.is_current_bot_open(open_gen) {
            return Ok(None);
        }

        let (snap, uncached) = {
            let mut guard = self.shared.write_state();
            let Some(thread) = guard.bots.open_thread_mut(parsed.as_str()) else {
                return Ok(None);
            };
            let uncached = thread.refresh_recent_events(&page.events, page.has_more);
            (thread.snapshot(), uncached)
        };
        self.shared
            .emit(HomieEvent::BotThreadChanged(Some(Box::new(snap.clone()))));
        spawn_bot_blob_hydration(
            Arc::clone(&self.shared),
            session.client,
            session.generation,
            parsed.as_str().to_owned(),
            uncached,
            stream_cancel.unwrap_or(session.cancel),
        );
        Ok(Some(snap))
    }

    /// Paginates older persisted `Timeline::Bot(id)` history strictly before `input.before_id`.
    pub async fn load_bot_history(&self, input: &BotHistoryInput) -> Result<BotThreadSnapshot> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(&input.bot_id)?;
        let limit = input
            .limit
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_BOT_HISTORY_LIMIT);
        let before = input.before_id.or_else(|| {
            self.shared
                .read_state()
                .bots
                .open_thread(parsed.as_str())
                .and_then(|t| t.snapshot().oldest_event_id)
        });
        let timeline = format!("bot:{parsed}");
        let page = session
            .client
            .timeline()
            .events_before(&timeline, before, Some(limit))
            .await?;

        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        let (snap, uncached) = {
            let mut guard = self.shared.write_state();
            let thread = guard.bots.open_thread_mut(parsed.as_str()).ok_or_else(|| {
                HomieError::InvalidArgument(format!("bot '{}' is not open", input.bot_id))
            })?;
            let uncached = thread.ingest_events(&page.events, Some(page.has_more));
            (thread.snapshot(), uncached)
        };
        self.shared
            .emit(HomieEvent::BotThreadChanged(Some(Box::new(snap.clone()))));
        spawn_bot_blob_hydration(
            Arc::clone(&self.shared),
            session.client,
            session.generation,
            parsed.as_str().to_owned(),
            uncached,
            session.cancel,
        );
        Ok(snap)
    }

    /// Spawns a specialist Bot with optional project binding, mounted capability groups, model
    /// overrides, and atomic multimodal initial message, opens its thread, and (when `auto_title`
    /// is enabled with no explicit `name`) kicks off one-shot `ModelSlot::Utility` naming.
    pub async fn spawn_bot(&self, input: &BotSpawnInput) -> Result<BotThreadSnapshot> {
        let session = self.active_session()?;
        let trimmed_text = input.text.trim();
        if trimmed_text.is_empty() && input.upload_ids.is_empty() {
            return Err(HomieError::InvalidArgument(
                "bot initial message must contain text or at least one attachment".to_owned(),
            ));
        }
        let uploaded = self.resolve_ready_uploads(session.generation, &input.upload_ids)?;

        let explicit_name = trim_non_empty(input.name.as_deref());
        let (placeholder_name, placeholder_role) =
            build_placeholder_profile(trimmed_text, input.project.is_some());
        let final_name = explicit_name
            .clone()
            .unwrap_or_else(|| placeholder_name.clone());
        let final_role = trim_non_empty(input.role.as_deref()).unwrap_or(placeholder_role);
        let should_auto_title =
            input.auto_title && explicit_name.is_none() && !trimmed_text.is_empty();

        let (labels, policy) = self
            .build_spawn_labels_and_policy(
                input.project.as_ref(),
                input.capability_groups.as_deref(),
            )
            .await?;

        let mut proto_parts = Vec::new();
        let mut ui_parts = Vec::new();
        if !trimmed_text.is_empty() {
            proto_parts.push(Part::text(input.text.clone()));
            ui_parts.push(ChatPart::Text {
                text: input.text.clone(),
            });
        }
        proto_parts.extend(uploaded.proto_parts);
        ui_parts.extend(uploaded.ui_parts);

        let mut req = BotSpawnRequest::new(final_name, final_role);
        req.instructions = trim_non_empty(input.instructions.as_deref());
        req.policy = policy;
        req.model = trim_non_empty(input.model.as_deref());
        req.reasoning_effort = input.reasoning_effort.map(to_proto_reasoning_effort);
        req.labels = labels;
        req.parts = Some(proto_parts);

        let created = session.client.bots().spawn(&req).await?;
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        self.consume_ready_uploads(&input.upload_ids);

        let snap = self
            .attach_spawned_bot_thread(&session, &created, ui_parts, &uploaded.presigned)
            .await;

        if should_auto_title {
            let project_hint = input
                .project
                .as_ref()
                .map(|p| format!("{} ({})", p.workspace_id, p.node));
            spawn_auto_title_task(AutoTitleRequest {
                shared: Arc::clone(&self.shared),
                client: session.client.clone(),
                session_gen: session.generation,
                bot_id: created.id.clone(),
                placeholder_name,
                project_hint,
                initial_text: trimmed_text.to_owned(),
                cancel: session.cancel.clone(),
            });
        }

        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(snap)
    }

    async fn build_spawn_labels_and_policy(
        &self,
        project: Option<&BotProjectRef>,
        capability_groups: Option<&[String]>,
    ) -> Result<(BTreeMap<String, String>, Option<BotPolicy>)> {
        let mut labels = BTreeMap::new();
        if let Some(proj) = project {
            labels.insert(LABEL_WORKSPACE_NODE.to_owned(), proj.node.clone());
            labels.insert(LABEL_WORKSPACE_ID.to_owned(), proj.workspace_id.clone());
            let catalog = self.list_bot_capability_groups().await?;
            let mount_groups =
                compute_project_mount_groups(proj, capability_groups, &catalog, None);
            let mut layers = BTreeMap::new();
            layers.insert(
                MOUNT_POLICY_LAYER.to_owned(),
                BotPolicyLayer::mount_groups(mount_groups),
            );
            return Ok((
                labels,
                Some(BotPolicy {
                    layers,
                    in_roster: true,
                }),
            ));
        }
        let policy = capability_groups.map(|groups| {
            let mut layers = BTreeMap::new();
            layers.insert(
                MOUNT_POLICY_LAYER.to_owned(),
                BotPolicyLayer::mount_groups(groups.iter().cloned()),
            );
            BotPolicy {
                layers,
                in_roster: true,
            }
        });
        Ok((labels, policy))
    }

    async fn attach_spawned_bot_thread(
        &self,
        session: &crate::runtime::session::ActiveSession,
        created: &BotRecord,
        ui_parts: Vec<ChatPart>,
        presigned: &[(String, String, i64)],
    ) -> BotThreadSnapshot {
        let open_gen = self.shared.next_bot_open_gen();
        let detail = map_proto_detail(created);
        let optimistic_id = format!("pending-{}", generate_idempotency_key());
        let initial_snap = {
            let mut guard = self.shared.write_state();
            let mut thread = BotThreadState::new(detail, session.source_id.clone());
            for (blob_id, url, expires_at_ms) in presigned {
                thread.record_presigned_url(blob_id, url, *expires_at_ms);
            }
            thread.record_optimistic_user(optimistic_id, ui_parts);
            let snap = thread.snapshot();
            guard.bots.set_open_thread(Some(thread));
            snap
        };

        let stream_cancel = self.shared.attach_bot_stream(session, created.id.clone());

        self.shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(
            initial_snap.clone(),
        ))));

        let timeline = format!("bot:{}", created.id);
        match session
            .client
            .timeline()
            .events_before(&timeline, None, Some(DEFAULT_BOT_HISTORY_LIMIT))
            .await
        {
            Ok(page)
                if self.shared.is_current_session(session.generation)
                    && self.shared.is_current_bot_open(open_gen) =>
            {
                let (next_snap, uncached) = {
                    let mut guard = self.shared.write_state();
                    if let Some(thread) = guard.bots.open_thread_mut(created.id.as_str()) {
                        let uncached = thread.ingest_events(&page.events, Some(page.has_more));
                        (Some(thread.snapshot()), uncached)
                    } else {
                        (None, Vec::new())
                    }
                };
                if let Some(ref s) = next_snap {
                    self.shared
                        .emit(HomieEvent::BotThreadChanged(Some(Box::new(s.clone()))));
                }
                spawn_bot_blob_hydration(
                    Arc::clone(&self.shared),
                    session.client.clone(),
                    session.generation,
                    created.id.as_str().to_owned(),
                    uncached,
                    stream_cancel,
                );
                next_snap.unwrap_or(initial_snap)
            }
            _ => initial_snap,
        }
    }

    /// Delivers a multimodal asynchronous message directly to a specialist Bot via `bot.talk`.
    pub async fn talk_bot(&self, input: &BotTalkInput) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let bot_id = parse_bot_id(&input.bot_id)?;
        let text = input.text.trim();
        if text.is_empty() && input.upload_ids.is_empty() {
            return Err(HomieError::InvalidArgument(
                "bot message must contain text or at least one attachment".to_owned(),
            ));
        }

        let mut proto_parts = Vec::new();
        let mut ui_parts = Vec::new();
        if !text.is_empty() {
            proto_parts.push(Part::text(input.text.clone()));
            ui_parts.push(ChatPart::Text {
                text: input.text.clone(),
            });
        }
        let uploaded = self.resolve_ready_uploads(session.generation, &input.upload_ids)?;
        proto_parts.extend(uploaded.proto_parts);
        ui_parts.extend(uploaded.ui_parts);

        let optimistic_id = format!("pending-{}", generate_idempotency_key());
        let maybe_open_snap = {
            let mut guard = self.shared.write_state();
            if let Some(thread) = guard.bots.open_thread_mut(bot_id.as_str()) {
                for (blob_id, url, expires_at_ms) in &uploaded.presigned {
                    thread.record_presigned_url(blob_id, url, *expires_at_ms);
                }
                thread.record_optimistic_user(optimistic_id, ui_parts);
                Some(thread.snapshot())
            } else {
                None
            }
        };
        if let Some(snap) = maybe_open_snap {
            self.shared
                .emit(HomieEvent::BotThreadChanged(Some(Box::new(snap))));
        }

        let req = BotTalkRequest {
            bot_id: bot_id.clone(),
            parts: proto_parts,
            priority: if input.urgent {
                Priority::Urgent
            } else {
                Priority::Normal
            },
            idempotency_key: Some(generate_idempotency_key()),
        };
        if let Err(err) = session.client.bots().talk(&req).await {
            let rolled_back = {
                let mut guard = self.shared.write_state();
                if let Some(thread) = guard.bots.open_thread_mut(bot_id.as_str()) {
                    thread.clear_optimistic_user();
                    Some(thread.snapshot())
                } else {
                    None
                }
            };
            if let Some(snap) = rolled_back {
                self.shared
                    .emit(HomieEvent::BotThreadChanged(Some(Box::new(snap))));
            }
            return Err(err.into());
        }

        self.consume_ready_uploads(&input.upload_ids);
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }

    /// Hot-patches a specialist Bot's profile, project binding, capability mounts, or model/effort
    /// override via `bot.patch` and refreshes the active thread & roster.
    pub async fn patch_bot(&self, input: &BotPatchInput) -> Result<BotThreadSnapshot> {
        let session = self.active_session()?;
        let bot_id = parse_bot_id(&input.bot_id)?;
        let current = session.client.bots().get(&bot_id).await?.ok_or_else(|| {
            HomieError::InvalidArgument(format!("bot '{}' not found", input.bot_id))
        })?;

        let mut patch = build_bot_profile_patch(input)?;
        let next_project = if input.clear_project {
            None
        } else if input.project.is_some() {
            input.project.clone()
        } else {
            extract_project_ref(&current.labels)
        };
        patch.policy = self
            .build_bot_policy_patch(input, &current, next_project.as_ref())
            .await?;

        let updated = if patch.is_empty() {
            current
        } else {
            session.client.bots().patch(&bot_id, &patch).await?
        };
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        let detail = map_proto_detail(&updated);

        let (snap, is_currently_open) = {
            let mut guard = self.shared.write_state();
            if let Some(thread) = guard.bots.open_thread_mut(bot_id.as_str()) {
                thread.replace_detail(detail.clone());
                (thread.snapshot(), true)
            } else {
                (
                    BotThreadState::new(detail, session.source_id.clone()).snapshot(),
                    false,
                )
            }
        };
        if is_currently_open {
            self.shared
                .emit(HomieEvent::BotThreadChanged(Some(Box::new(snap.clone()))));
        }
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(snap)
    }

    async fn build_bot_policy_patch(
        &self,
        input: &BotPatchInput,
        current: &BotRecord,
        next_project: Option<&BotProjectRef>,
    ) -> Result<Option<BotPolicyPatch>> {
        let project_changed = input.clear_project || input.project.is_some();
        let caps_changed = input.clear_capability_restriction
            || input.capability_groups.is_some()
            || project_changed;
        if !caps_changed {
            return Ok(None);
        }
        let catalog =
            if next_project.is_some() || input.clear_project || input.capability_groups.is_some() {
                Some(self.list_bot_capability_groups().await?)
            } else {
                None
            };
        Ok(compute_bot_policy_patch(
            input,
            current,
            next_project,
            catalog.as_deref().unwrap_or(&[]),
        ))
    }

    /// Explicitly re-summarizes a Bot's `name` and `role` from its recent `Timeline::Bot` messages
    /// using `inference.generate(ModelSlot::Utility)` and applies `bot.patch`.
    pub async fn summarize_bot_profile(&self, bot_id: &str) -> Result<BotThreadSnapshot> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(bot_id)?;
        let record = session
            .client
            .bots()
            .get(&parsed)
            .await?
            .ok_or_else(|| HomieError::InvalidArgument(format!("bot '{bot_id}' not found")))?;
        if record.status == BotStatus::Closed {
            return Err(HomieError::InvalidArgument(
                "cannot summarize an archived bot".to_owned(),
            ));
        }

        let events = {
            let guard = self.shared.read_state();
            guard
                .bots
                .open_thread(parsed.as_str())
                .map(BotThreadState::committed_events)
        };
        let recent_events = match events {
            Some(list) if !list.is_empty() => list,
            _ => {
                let timeline = format!("bot:{parsed}");
                session
                    .client
                    .timeline()
                    .events_before(&timeline, None, Some(30))
                    .await?
                    .events
            }
        };
        let excerpt = build_recent_transcript_excerpt(&recent_events);
        if excerpt.is_empty() {
            return Err(HomieError::InvalidArgument(
                "no conversation history available to summarize".to_owned(),
            ));
        }

        let project_hint =
            extract_project_ref(&record.labels).map(|p| format!("{} ({})", p.workspace_id, p.node));
        let (next_name, next_role) =
            generate_bot_profile(&session.client, project_hint.as_deref(), &excerpt).await?;

        let patch = BotPatch {
            name: Some(next_name),
            role: Some(next_role),
            ..BotPatch::default()
        };
        let updated = session.client.bots().patch(&parsed, &patch).await?;
        if !self.shared.is_current_session(session.generation) {
            return Err(HomieError::NotConnected);
        }
        let detail = map_proto_detail(&updated);

        let (snap, is_currently_open) = {
            let mut guard = self.shared.write_state();
            if let Some(thread) = guard.bots.open_thread_mut(parsed.as_str()) {
                thread.replace_detail(detail.clone());
                (thread.snapshot(), true)
            } else {
                (
                    BotThreadState::new(detail, session.source_id.clone()).snapshot(),
                    false,
                )
            }
        };
        if is_currently_open {
            self.shared
                .emit(HomieEvent::BotThreadChanged(Some(Box::new(snap.clone()))));
        }
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(snap)
    }

    /// Stops an actively running specialist Bot via `bot.stop` and returns the refreshed roster.
    pub async fn stop_bot(&self, bot_id: &str) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(bot_id)?;
        let _ = session.client.bots().stop(&parsed).await?;
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }

    /// Permanently closes/archives a specialist Bot via `bot.close`.
    pub async fn close_bot(&self, bot_id: &str) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(bot_id)?;
        let closed = session.client.bots().close(&parsed).await?;
        let detail = map_proto_detail(&closed);
        if self
            .shared
            .read_state()
            .bots
            .open_thread(parsed.as_str())
            .is_some()
        {
            self.shared.stop_active_bot_stream();
            let snap = {
                let mut guard = self.shared.write_state();
                if let Some(thread) = guard.bots.open_thread_mut(parsed.as_str()) {
                    thread.replace_detail(detail);
                    Some(thread.snapshot())
                } else {
                    None
                }
            };
            if let Some(s) = snap {
                self.shared
                    .emit(HomieEvent::BotThreadChanged(Some(Box::new(s))));
            }
        }
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }
}

/// Pure, deterministic builder for [`BotPolicyPatch`] that mutates ONLY `layer.capabilities`
/// inside the canonical `"mount"` layer (preserving `skills`, `before_infer_hooks`,
/// `static_slots`, and untouched workspace groups on unbound Bots) and strips deterministic
/// `ext_<prev_node>_ws` groups even when the previous project node is offline.
pub fn compute_bot_policy_patch(
    input: &BotPatchInput,
    current: &BotRecord,
    next_project: Option<&BotProjectRef>,
    catalog: &[BotCapabilityGroupItem],
) -> Option<BotPolicyPatch> {
    let prev_project = extract_project_ref(&current.labels);
    let project_changed = input.clear_project || input.project.is_some();
    let caps_changed =
        input.clear_capability_restriction || input.capability_groups.is_some() || project_changed;
    if !caps_changed {
        return None;
    }

    let mut layer = current
        .policy
        .layers
        .get(MOUNT_POLICY_LAYER)
        .cloned()
        .unwrap_or_default();
    let mut mutated = false;

    let mut all_ws_names: HashSet<String> = catalog
        .iter()
        .filter(|g| g.is_workspace)
        .map(|g| g.name.clone())
        .collect();
    if let Some(prev) = prev_project.as_ref()
        && let Some(prev_ws) = deterministic_workspace_group_name(&prev.node)
    {
        all_ws_names.insert(prev_ws);
    }

    if let Some(proj) = next_project {
        let prev_ws_to_strip = prev_project
            .as_ref()
            .filter(|prev| prev.node != proj.node)
            .and_then(|prev| deterministic_workspace_group_name(&prev.node));
        let current_non_ws = mounted_allowlist_groups(&current.policy);
        let explicit = input
            .capability_groups
            .as_deref()
            .or(current_non_ws.as_deref());
        let mount_groups =
            compute_project_mount_groups(proj, explicit, catalog, prev_ws_to_strip.as_deref());
        layer.capabilities = Some(PolicyRule::allow_groups_with_kernel(mount_groups));
        mutated = true;
    } else if input.clear_capability_restriction {
        layer.capabilities = None;
        mutated = true;
    } else if let Some(ref groups) = input.capability_groups {
        let mut merged = Vec::new();
        // When editing non-workspace capabilities on an unbound Bot without clearing a project,
        // preserve any existing workspace groups from its allowlist (e.g. a CLI-tool Bot that
        // mounted `ext_workspace_ws` without a `workspace.node` label).
        if !input.clear_project
            && let Some(prev_groups) = mounted_allowlist_groups(&current.policy)
        {
            for prev in prev_groups {
                if all_ws_names.contains(&prev) && !merged.contains(&prev) {
                    merged.push(prev);
                }
            }
        }
        for group in groups {
            let trimmed = group.trim();
            if !trimmed.is_empty() && !merged.iter().any(|existing| existing == trimmed) {
                merged.push(trimmed.to_owned());
            }
        }
        layer.capabilities = Some(PolicyRule::allow_groups_with_kernel(merged));
        mutated = true;
    } else if input.clear_project
        && let Some(prev_groups) = mounted_allowlist_groups(&current.policy)
    {
        let remaining: Vec<String> = prev_groups
            .into_iter()
            .filter(|g| !all_ws_names.contains(g))
            .collect();
        layer.capabilities = Some(PolicyRule::allow_groups_with_kernel(remaining));
        mutated = true;
    }

    if !mutated {
        return None;
    }
    let mut layers = BTreeMap::new();
    layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        (!layer.is_empty()).then_some(layer),
    );
    Some(BotPolicyPatch {
        layers,
        in_roster: None,
    })
}

fn trim_non_empty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn build_bot_profile_patch(input: &BotPatchInput) -> Result<BotPatch> {
    let mut patch = BotPatch::default();
    if let Some(ref name) = input.name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(HomieError::InvalidArgument(
                "bot name must not be empty".to_owned(),
            ));
        }
        patch.name = Some(trimmed.to_owned());
    }
    if let Some(ref role) = input.role {
        let trimmed = role.trim();
        if trimmed.is_empty() {
            return Err(HomieError::InvalidArgument(
                "bot role must not be empty".to_owned(),
            ));
        }
        patch.role = Some(trimmed.to_owned());
    }
    if input.clear_instructions {
        patch.instructions = FieldPatch::Clear;
    } else if let Some(ref inst) = input.instructions {
        let trimmed = inst.trim();
        patch.instructions = if trimmed.is_empty() {
            FieldPatch::Clear
        } else {
            FieldPatch::Set(trimmed.to_owned())
        };
    }

    match &input.model {
        OracleModelOverridePatch::Unchanged => {}
        OracleModelOverridePatch::Clear => patch.model = FieldPatch::Clear,
        OracleModelOverridePatch::Set(val) => {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return Err(HomieError::InvalidArgument(
                    "bot model override must not be empty".to_owned(),
                ));
            }
            patch.model = FieldPatch::Set(trimmed.to_owned());
        }
    }
    match &input.reasoning_effort {
        OracleEffortOverridePatch::Unchanged => {}
        OracleEffortOverridePatch::Clear => patch.reasoning_effort = FieldPatch::Clear,
        OracleEffortOverridePatch::Set(effort) => {
            patch.reasoning_effort = FieldPatch::Set(to_proto_reasoning_effort(*effort));
        }
    }

    if input.clear_project {
        patch.labels.insert(LABEL_WORKSPACE_NODE.to_owned(), None);
        patch.labels.insert(LABEL_WORKSPACE_ID.to_owned(), None);
    } else if let Some(ref proj) = input.project {
        patch
            .labels
            .insert(LABEL_WORKSPACE_NODE.to_owned(), Some(proj.node.clone()));
        patch.labels.insert(
            LABEL_WORKSPACE_ID.to_owned(),
            Some(proj.workspace_id.clone()),
        );
    }
    Ok(patch)
}

fn parse_bot_id(raw: &str) -> Result<BotId> {
    let trimmed = raw.trim();
    BotId::new(trimmed)
        .map_err(|err| HomieError::InvalidArgument(format!("invalid bot_id '{raw}': {err}")))
}
