// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-workspace [`WorkspaceManager`] implementing [`sdk::ExtensionHandler`] across:
//! - Upcall #1 (`Capability`): single fixed `"ws"` Bot group (`exec`, `proc`, `pull_blob`,
//!   `push_blob`, optional `install_skill` / `delete_skill`) routed dynamically via `Bot.labels`.
//! - Upcall #3 (`Hook`): `BeforeInfer` `<workspace_context>` injection for Foreground and Bots.
//! - Upcall #4 (`Signal`): `BotStatus::Closed` process reaping & `SkillsChanged` incremental sync.
//! - Upcall #5 (`Control`): 13 self-described `<ns>.*` RPCs including hot workspace CRUD backed by
//!   cloud `StateStore` (`ext:<id>:workspaces`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use proto::capability::{
    AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy, KERNEL_CAPABILITY_PATCH_BOT,
    KERNEL_CAPABILITY_SPAWN, namespace_remote_group,
};
use proto::event::Part;
use proto::hook::{
    BeforeInferOutput, HookFailurePolicy, HookInput, HookMeta, HookOutput, HookPoint,
};
use proto::permissions::is_valid_control_namespace;
use proto::signal::{Signal, SignalChannel, SignalSpec};
use proto::store::BotStatus;
use proto::{
    Actor, BotId, CapabilityOutput, ControlActionSpec, ControlServiceSpec, ExtensionConfigSnapshot,
    SourceId, Value,
};
use sdk::{
    CancelToken, ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSender,
    ExtensionSignalContext, OMachineClient,
};
use serde_json::json;
use tracing::{debug, info, warn};

use crate::blob_bridge::{PullBlobRequest, PushBlobRequest, pull_blob, push_blob};
use crate::call_bridge::{CallBridge, materialize_om_call_bin};
use crate::config::WorkspaceRuntimeConfig;
use crate::contract::{
    CONTROL_FS_EXPORT_BLOB, CONTROL_FS_LIST, CONTROL_FS_READ, CONTROL_KILL, CONTROL_PROC_GET,
    CONTROL_PROC_INPUT, CONTROL_PROC_LOGS, CONTROL_PROCS, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    CONTROL_WORKSPACE_LIST, CONTROL_WORKSPACE_REMOVE, CONTROL_WORKSPACE_UPSERT,
    DEFAULT_BEFORE_INFER_TIMEOUT_MS, DEFAULT_CLIENT_READ_MAX_BYTES, DEFAULT_PROC_DETAIL_TAIL_BYTES,
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, DEFAULT_WORKSPACE_GROUP, DEFAULT_WORKSPACE_ID,
    HOOK_WORKSPACE_CONTEXT, LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, MAX_BEFORE_INFER_BOT_BYTES,
    MAX_BEFORE_INFER_FG_BYTES, MAX_CLIENT_READ_BYTES, MAX_FS_LIST_DEPTH, MAX_FS_LIST_LIMIT,
    MAX_PROC_LOGS_WAIT_MS, MAX_WORKSPACE_EXTRA_DIRS, MAX_WORKSPACE_ID_LEN, MAX_WORKSPACE_NAME_LEN,
    MAX_WORKSPACES_PER_NODE, MirrorMode, MirrorProfile, PersistedWorkspacesState, ProcessState,
    ProcessSummary, Result, SIGNAL_SUFFIX_PROC_EXITED, SIGNAL_SUFFIX_PROC_STARTED,
    SIGNAL_SUFFIX_SKILLS_SYNCED, SIGNAL_SUFFIX_WORKSPACES_CHANGED, STATE_KEY_WORKSPACES,
    SandboxLevel, SandboxReport, TOOL_DELETE_SKILL, TOOL_EXEC, TOOL_INSTALL_SKILL, TOOL_PROC,
    TOOL_PULL_BLOB, TOOL_PUSH_BLOB, WORKSPACES_STATE_SCHEMA_VERSION, WorkspaceConfig,
    WorkspaceConfigTestReport, WorkspaceError, WorkspaceFsExportBlobRequest,
    WorkspaceFsExportBlobResponse, WorkspaceFsListRequest, WorkspaceFsListResponse,
    WorkspaceFsReadRequest, WorkspaceFsReadResponse, WorkspaceHealth, WorkspaceHealthCheck,
    WorkspaceKillReport, WorkspaceKillRequest, WorkspaceLimits, WorkspaceListRequest,
    WorkspaceListResponse, WorkspaceProbeSummary, WorkspaceProcDetail, WorkspaceProcGetRequest,
    WorkspaceProcInputRequest, WorkspaceProcInputResponse, WorkspaceProcLogsRequest,
    WorkspaceProcLogsResponse, WorkspaceProcsReport, WorkspaceProcsRequest, WorkspaceRecord,
    WorkspaceRemoveRequest, WorkspaceRemoveResponse, WorkspaceStatus, WorkspaceStatusReport,
    WorkspaceUpsertRequest, WorkspaceUpsertResponse, is_valid_workspace_id,
};
use crate::env::{OMACHINE_SKILLS_DIR, workspace_call_bin_override};
use crate::network::{apply_mirror_defaults, resolve_mirror_profile};
use crate::path::WorkspaceDirs;
use crate::platform::{active_shell, detect_host_temp_dirs, probe_sandbox};
use crate::probe::{WorkspaceProbe, probe_workspace};
use crate::proc_manager::{
    ExecRequest, ExecResponse, ProcRequest, ProcResponse, ProcessManager, ProcessManagerConfig,
};
use crate::skill_sync::SkillSyncer;
use crate::skill_tools::{
    DeleteSkillRequest, InstallSkillRequest, delete_skill, install_skill,
    skill_write_capability_specs,
};

const WORKSPACE_XML_CLOSE: &str = "</workspace_context>";
const WORKSPACE_XML_TRUNCATED_CLOSE: &str = "\n...</workspace_context>";

enum WorkspaceRuntime {
    Ready {
        dirs: Arc<WorkspaceDirs>,
        probe: WorkspaceProbe,
    },
    Unavailable {
        reason: String,
    },
}

struct LogicalWorkspace {
    record: WorkspaceRecord,
    is_default: bool,
    runtime: WorkspaceRuntime,
}

#[derive(Debug, Clone)]
struct WorkspaceLiveState {
    sandbox: SandboxReport,
    mirror_mode: MirrorMode,
    mirror_profile: MirrorProfile,
    allow_skill_write: bool,
    reap_on_bot_close: bool,
    limits: WorkspaceLimits,
    config_revision: u64,
}

/// Top-level workspace extension runtime managing dynamic logical workspaces over a single fixed
/// `"ws"` Bot capability group and a single node-wide [`ProcessManager`].
pub struct WorkspaceManager {
    source_id: SourceId,
    node_id: String,
    default_root: PathBuf,
    workspaces: RwLock<BTreeMap<String, Arc<LogicalWorkspace>>>,
    mutate_lock: tokio::sync::Mutex<()>,
    state_loaded: AtomicBool,
    procs: ProcessManager,
    call_bridge: Option<Arc<CallBridge>>,
    has_call_cli: bool,
    omachine: Option<OMachineClient>,
    spool_dir: PathBuf,
    skills_dir: Option<PathBuf>,
    skill_sync: Option<Arc<SkillSyncer>>,
    base_child_env: BTreeMap<String, String>,
    has_self_exe: bool,
    control_namespace: Option<String>,
    custom_claim: Option<String>,
    fallback_config: WorkspaceRuntimeConfig,
    live: RwLock<WorkspaceLiveState>,
    extension_sender: RwLock<Option<ExtensionSender>>,
}

impl std::fmt::Debug for WorkspaceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let workspace_ids: Vec<String> = self
            .workspaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        let live = self.live_state();
        f.debug_struct("WorkspaceManager")
            .field("source_id", &self.source_id)
            .field("node_id", &self.node_id)
            .field("workspaces", &workspace_ids)
            .field("sandbox", &live.sandbox)
            .field("mirror_profile", &live.mirror_profile)
            .field("config_revision", &live.config_revision)
            .field("spool_dir", &self.spool_dir)
            .field("skills_dir", &self.skills_dir)
            .field("allow_skill_write", &live.allow_skill_write)
            .field("reap_on_bot_close", &live.reap_on_bot_close)
            .field("control_namespace", &self.control_namespace)
            .finish_non_exhaustive()
    }
}

impl WorkspaceManager {
    /// Initializes the built-in `"default"` workspace, probes the OS sandbox posture (failing fast
    /// if `SandboxMode::Strict` cannot be satisfied), starts optional incremental
    /// `$OMACHINE_SKILLS_DIR` syncing, and constructs a [`WorkspaceManager`].
    pub fn new(config: WorkspaceConfig) -> Result<Self> {
        let control_namespace = validate_control_namespace(config.control_namespace.as_deref())?;
        let has_self_exe = config.self_exe.is_some();
        let sandbox = probe_sandbox(config.sandbox_mode, has_self_exe)?;
        let spool_dir = resolve_canonical_dir(&config.spool_dir, "spool_dir")?;
        let skills_dir = config
            .skills_dir
            .as_deref()
            .map(|dir| resolve_canonical_dir(dir, "skills_dir"))
            .transpose()?;
        let skill_sync = match (skills_dir.as_deref(), config.omachine.clone()) {
            (Some(dir), Some(client)) => Some(SkillSyncer::start_with_signal_namespace(
                dir,
                client,
                control_namespace.clone(),
            )?),
            _ => None,
        };

        let base_child_env = config.child_env.clone();
        let mut effective_child_env = base_child_env.clone();
        apply_mirror_defaults(&mut effective_child_env, config.mirror_profile);

        let initial_mirror_mode = match config.mirror_profile {
            MirrorProfile::Cn => MirrorMode::Cn,
            MirrorProfile::Global => MirrorMode::Auto,
        };
        let fallback_config = WorkspaceRuntimeConfig {
            mirror_mode: initial_mirror_mode,
            sandbox_mode: config.sandbox_mode,
            allow_skill_write: config.allow_skill_write,
            reap_on_bot_close: config.reap_on_bot_close,
            default_yield_ms: config.limits.default_yield_ms,
            max_concurrent_procs: config.limits.max_concurrent_procs,
            max_proc_lifetime_secs: config.limits.max_proc_lifetime_secs,
            max_exited_retained: config.limits.max_exited_retained,
            exited_ttl_secs: config.limits.exited_ttl_secs,
        };
        fallback_config.validate()?;

        let (default_root, workspaces) =
            open_default_workspace_map(&config.default_workdir, &effective_child_env)?;

        let (call_bin, call_bridge) = init_call_bridge_and_bin(
            &spool_dir,
            config.self_exe.as_deref(),
            config.omachine.as_ref(),
            config.limits.max_blob_transfer_bytes,
        );
        let has_call_cli = call_bin.is_some() && call_bridge.is_some();

        let procs = ProcessManager::new(ProcessManagerConfig {
            spool_dir: spool_dir.clone(),
            skills_dir: skills_dir.clone(),
            child_env: effective_child_env,
            sandbox_mode: config.sandbox_mode,
            self_exe: config.self_exe,
            host_home: crate::env::host_home_dir(),
            darwin_temp_dirs: detect_host_temp_dirs(),
            limits: config.limits.clone(),
        })
        .with_signal_client(config.omachine.clone(), control_namespace.clone())
        .with_call_bin(call_bin)
        .with_call_bridge(call_bridge.clone());

        let node_id = derive_node_id(&config.source_id);
        let live = WorkspaceLiveState {
            sandbox,
            mirror_mode: initial_mirror_mode,
            mirror_profile: config.mirror_profile,
            allow_skill_write: config.allow_skill_write,
            reap_on_bot_close: config.reap_on_bot_close,
            limits: config.limits,
            config_revision: 0,
        };

        Ok(Self {
            source_id: config.source_id,
            node_id,
            default_root,
            workspaces: RwLock::new(workspaces),
            mutate_lock: tokio::sync::Mutex::new(()),
            state_loaded: AtomicBool::new(false),
            procs,
            call_bridge,
            has_call_cli,
            omachine: config.omachine,
            spool_dir,
            skills_dir,
            skill_sync,
            base_child_env,
            has_self_exe,
            control_namespace,
            custom_claim: config.custom_claim,
            fallback_config,
            live: RwLock::new(live),
            extension_sender: RwLock::new(None),
        })
    }

    /// Reconciles persisted logical workspaces from cloud `StateStore` (`ext:<id>:workspaces`),
    /// merging `"default"` with the authoritative `--workdir`, opening existing directories
    /// without creating missing folders (degrading missing paths to [`WorkspaceHealth::Unavailable`]),
    /// and writing back `"default"` if not yet persisted so offline clients can read the full catalog.
    pub async fn sync_persisted_workspaces(&self) -> Result<()> {
        let _guard = self.mutate_lock.lock().await;
        self.sync_persisted_workspaces_locked().await
    }

    async fn sync_persisted_workspaces_locked(&self) -> Result<()> {
        let Some(client) = self.omachine.clone() else {
            self.state_loaded.store(true, Ordering::Release);
            return Ok(());
        };

        let maybe_raw = client
            .state()
            .get(STATE_KEY_WORKSPACES)
            .await
            .map_err(|err| {
                WorkspaceError::Transport(format!("failed to load persisted workspaces: {err}"))
            })?;

        let persisted: Option<PersistedWorkspacesState> = match maybe_raw {
            Some(val) => {
                let state: PersistedWorkspacesState = serde_json::from_value(val).map_err(|err| {
                    WorkspaceError::InvalidArgument(format!(
                        "invalid persisted workspaces state under '{STATE_KEY_WORKSPACES}': {err}"
                    ))
                })?;
                if state.schema_version != WORKSPACES_STATE_SCHEMA_VERSION {
                    return Err(WorkspaceError::InvalidArgument(format!(
                        "unsupported persisted workspaces schema_version {} (expected {WORKSPACES_STATE_SCHEMA_VERSION})",
                        state.schema_version
                    )));
                }
                Some(state)
            }
            None => None,
        };

        let effective_env = self.effective_child_env();
        let default_root = self.default_root.clone();
        let now_ms = system_now_ms();

        let (rebuilt, needs_writeback) = tokio::task::spawn_blocking(move || {
            rebuild_workspaces_from_state(&default_root, persisted, &effective_env, now_ms)
        })
        .await
        .map_err(|err| {
            WorkspaceError::Process(format!("workspace recovery task panicked: {err}"))
        })?;

        let snapshot_to_write = needs_writeback.then(|| build_persisted_state(&rebuilt));
        if let Some(state_doc) = snapshot_to_write {
            persist_state_doc(&client, &state_doc).await?;
        }

        let loaded_count = rebuilt.len();
        let unavailable_count = rebuilt
            .values()
            .filter(|ws| !matches!(ws.runtime, WorkspaceRuntime::Ready { .. }))
            .count();
        *self
            .workspaces
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = rebuilt;
        self.state_loaded.store(true, Ordering::Release);

        info!(
            node_id = %self.node_id,
            workspaces = loaded_count,
            unavailable = unavailable_count,
            "synchronized persisted logical workspaces from StateStore"
        );
        Ok(())
    }

    /// Attaches the live [`ExtensionSender`] so hot configuration changes (such as toggling
    /// `allow_skill_write`) can immediately re-sync the exposed `"ws"` [`CapabilityGroup`].
    pub fn set_extension_sender(&self, sender: ExtensionSender) {
        *self
            .extension_sender
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
    }

    fn live_state(&self) -> WorkspaceLiveState {
        self.live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn effective_child_env(&self) -> BTreeMap<String, String> {
        let mut env = self.base_child_env.clone();
        apply_mirror_defaults(&mut env, self.live_state().mirror_profile);
        env
    }

    /// Returns this node's logical identifier matched against `Bot.labels["workspace.node"]`.
    #[inline]
    #[must_use]
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// Returns the authoritative [`SourceId`] bound to this workspace node.
    #[inline]
    #[must_use]
    pub const fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Returns the active OS sandbox probe report.
    #[must_use]
    pub fn sandbox_report(&self) -> SandboxReport {
        self.live_state().sandbox
    }

    /// Returns the configured Control Plane namespace (`None` for capability-only nodes).
    #[inline]
    #[must_use]
    pub fn control_namespace(&self) -> Option<&str> {
        self.control_namespace.as_deref()
    }

    /// Declares the `BeforeInfer` hook injecting compact `<workspace_context>` XML for Foreground
    /// and Bots (`FailOpen`, `<1 ms` in-memory snapshot).
    #[must_use]
    pub fn hooks(&self) -> Vec<HookMeta> {
        vec![
            HookMeta::new(HOOK_WORKSPACE_CONTEXT, HookPoint::BeforeInfer)
                .with_timeout_ms(DEFAULT_BEFORE_INFER_TIMEOUT_MS)
                .with_on_error(HookFailurePolicy::FailOpen),
        ]
    }

    /// Declares the 4 custom `SignalSpec`s emitted by this workspace instance (empty when no
    /// Control Plane namespace is registered).
    #[must_use]
    pub fn signal_specs(&self) -> Vec<SignalSpec> {
        let Some(ns) = self.control_namespace.as_deref() else {
            return Vec::new();
        };
        let contract = proto::SignalContract::new(
            DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
            proto::ContractVersion::new(1, 0),
        )
        .ok();
        let attach = |mut spec: SignalSpec| {
            spec.contract.clone_from(&contract);
            spec
        };
        vec![
            attach(
                SignalSpec::new(format!("{ns}.{SIGNAL_SUFFIX_PROC_STARTED}")).with_description(
                    "Emitted when a managed workspace command spawns inside a logical workspace",
                ),
            ),
            attach(
                SignalSpec::new(format!("{ns}.{SIGNAL_SUFFIX_PROC_EXITED}")).with_description(
                    "Emitted when a managed workspace command exits, is killed, or is OOM-terminated",
                ),
            ),
            attach(
                SignalSpec::new(format!("{ns}.{SIGNAL_SUFFIX_SKILLS_SYNCED}")).with_description(
                    "Emitted when $OMACHINE_SKILLS_DIR reconciles a skill catalog update or sync error transition",
                ),
            ),
            attach(
                SignalSpec::new(format!("{ns}.{SIGNAL_SUFFIX_WORKSPACES_CHANGED}"))
                    .with_description(
                        "Emitted when a logical workspace is created, updated, or removed on this node",
                    ),
            ),
        ]
    }

    /// Declares the self-described `<ns>.*` Control Plane service (`13` actions with schemas,
    /// protocol `interface = "workspace@1.0"`), or empty when running in capability-only mode.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn control_services(&self) -> Vec<ControlServiceSpec> {
        let Some(ns) = self.control_namespace.as_deref() else {
            return Vec::new();
        };
        let mut spec = ControlServiceSpec::new(ns)
            .with_description(
                "Multi-workspace execution sandbox, dynamic workspace directory management, environment probes, process inspection/logs/stdin, and confined filesystem browsing",
            )
            .with_actions(vec![
                ControlActionSpec::new(
                        CONTROL_STATUS,
                        "Inspect logical workspaces, environment probes, sandbox posture, limits, and process totals",
                    ),
                    ControlActionSpec::new(
                        CONTROL_TEST_CONFIG,
                        "Run workspace configuration, directory health, spool, and sandbox diagnostics (backs ext.config.test)",
                    ),
                    ControlActionSpec::new(
                        CONTROL_WORKSPACE_LIST,
                        "List all logical workspaces on this node or inspect a single workspace by workspace_id",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "workspace_id": { "type": "string", "description": "Optional exact logical workspace_id to inspect." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_WORKSPACE_UPSERT,
                        "Hot-register or update a logical workspace (root + optional extra_dirs) and persist to cloud StateStore",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "required": ["workspace_id"],
                        "properties": {
                            "workspace_id": { "type": "string", "maxLength": MAX_WORKSPACE_ID_LEN, "description": "Logical workspace identifier ('default' or lowercase [a-z0-9._-])." },
                            "name": { "type": "string", "maxLength": MAX_WORKSPACE_NAME_LEN, "description": "Optional human-friendly display name." },
                            "root": { "type": "string", "description": "Primary root directory path (required for non-default workspaces; omit for 'default' to update name/extra_dirs only)." },
                            "extra_dirs": { "type": "array", "maxItems": MAX_WORKSPACE_EXTRA_DIRS, "items": { "type": "string" }, "description": "Optional additional accessible host directories." },
                            "create_if_missing": { "type": "boolean", "description": "Create missing directories automatically (default false)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_WORKSPACE_REMOVE,
                        "Remove a non-default logical workspace from this node and cloud StateStore",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "required": ["workspace_id"],
                        "properties": {
                            "workspace_id": { "type": "string", "description": "Logical workspace identifier to remove (cannot be 'default')." },
                            "force": { "type": "boolean", "description": "Terminate running processes in this workspace before removing (default false)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_PROCS,
                        "List active and recently exited workspace processes with optional workspace_id, Bot, and state filters",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "workspace_id": { "type": "string", "description": "Optional logical workspace_id filter." },
                            "bot_id": { "type": "string", "description": "Optional owning BotId filter." },
                            "state": { "type": "string", "enum": ["running", "exited", "killed"], "description": "Optional lifecycle state filter." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_PROC_GET,
                        "Inspect full details, full command, timestamps, and an optional non-destructive tail preview for one process",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "required": ["proc_id"],
                        "properties": {
                            "proc_id": { "type": "string", "description": "Node-wide unique process identifier (e.g. 'p1')." },
                            "tail_bytes": { "type": "integer", "minimum": 0, "maximum": MAX_CLIENT_READ_BYTES, "description": "Optional trailing output preview budget in bytes (default 4096; 0 skips)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_PROC_LOGS,
                        "Read bounded process stdout/stderr logs non-destructively by tail window or byte offset with optional live wait_ms streaming",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "required": ["proc_id"],
                        "properties": {
                            "proc_id": { "type": "string", "description": "Node-wide unique process identifier (e.g. 'p1')." },
                            "offset": { "type": "integer", "minimum": 0, "description": "Starting logical byte offset (omit to read trailing tail_bytes)." },
                            "tail_bytes": { "type": "integer", "minimum": 0, "maximum": MAX_CLIENT_READ_BYTES, "description": "Trailing byte window when offset is omitted (default 16384)." },
                            "max_bytes": { "type": "integer", "minimum": 128, "maximum": MAX_CLIENT_READ_BYTES, "description": "Maximum bytes returned per offset read (default 65536)." },
                            "wait_ms": { "type": "integer", "minimum": 0, "maximum": MAX_PROC_LOGS_WAIT_MS, "description": "Optional long-poll wait in ms when offset >= total_bytes and running." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_PROC_INPUT,
                        "Write operator stdin text and/or close stdin (EOF) on a running interactive workspace process",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "required": ["proc_id"],
                        "properties": {
                            "proc_id": { "type": "string", "description": "Node-wide unique running process identifier." },
                            "input": { "type": "string", "description": "UTF-8 text written into the process stdin pipe." },
                            "eof": { "type": "boolean", "description": "Close stdin after writing input (or immediately if input omitted)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_KILL,
                        "Terminate a specific running process, all processes for a Bot, or all running processes (optionally scoped to workspace_id)",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "workspace_id": { "type": "string", "description": "Optional logical workspace_id filter." },
                            "proc_id": { "type": "string", "description": "Specific process ID to terminate." },
                            "bot_id": { "type": "string", "description": "Terminate all running processes owned by this BotId." },
                            "all": { "type": "boolean", "description": "Terminate every running process matching workspace_id (or node-wide)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_FS_LIST,
                        "List confined workspace directory entries safely without following external symlinks",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "workspace_id": { "type": "string", "description": "Optional logical workspace_id (defaults to 'default')." },
                            "path": { "type": "string", "description": "Directory path relative to workspace root or absolute path inside the workspace (defaults to '.')." },
                            "recursive": { "type": "boolean", "description": "Recursively walk subdirectories up to max_depth." },
                            "max_depth": { "type": "integer", "minimum": 1, "maximum": MAX_FS_LIST_DEPTH, "description": "Maximum traversal depth (default 1, or 3 when recursive)." },
                            "include_hidden": { "type": "boolean", "description": "Include dot-prefixed hidden entries (default false)." },
                            "limit": { "type": "integer", "minimum": 1, "maximum": MAX_FS_LIST_LIMIT, "description": "Maximum entries returned (default 200)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_FS_READ,
                        "Read a bounded UTF-8 text preview slice of a confined regular workspace file with binary detection",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "required": ["path"],
                        "properties": {
                            "workspace_id": { "type": "string", "description": "Optional logical workspace_id (defaults to 'default')." },
                            "path": { "type": "string", "description": "File path relative to workspace root or absolute path inside the workspace." },
                            "offset_bytes": { "type": "integer", "minimum": 0, "description": "Byte offset to start reading from (default 0)." },
                            "max_bytes": { "type": "integer", "minimum": 1, "maximum": MAX_CLIENT_READ_BYTES, "description": "Maximum UTF-8 bytes returned (default 65536)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_FS_EXPORT_BLOB,
                        "Export a confined regular workspace file into BlobStore and return its downloadable BlobId receipt",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "required": ["path"],
                        "properties": {
                            "workspace_id": { "type": "string", "description": "Optional logical workspace_id (defaults to 'default')." },
                            "path": { "type": "string", "description": "File path relative to workspace root or absolute path inside the workspace." },
                            "mime": { "type": "string", "description": "Optional explicit MIME type override." },
                            "name": { "type": "string", "description": "Optional filename metadata stored with the blob." }
                        },
                        "additionalProperties": false
                    })),
                ]);
        spec.interface = proto::InterfaceContract::new(
            DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
            proto::ContractVersion::new(1, 0),
        )
        .ok();
        vec![spec]
    }

    /// Always returns the single fixed Bot [`CapabilityGroup`] (`"ws"`). Dynamic logical workspace
    /// changes never alter group cardinality or invalidate static prompt KV caches.
    #[must_use]
    pub fn capability_groups(&self) -> Vec<CapabilityGroup> {
        let live = self.live_state();
        vec![build_node_capability_group(
            self.custom_claim.as_deref(),
            &live.sandbox,
            live.mirror_profile,
            self.skills_dir.as_deref(),
            live.allow_skill_write,
            self.has_call_cli,
            &live.limits,
        )]
    }

    /// Renders compact, XML-escaped, budget-bounded `<workspace_context>` for `BeforeInfer`.
    #[must_use]
    pub fn render_workspace_context(
        &self,
        actor: &Actor,
        bot_labels: &BTreeMap<String, String>,
        remaining_bytes: usize,
    ) -> Option<String> {
        let wired_group = namespace_remote_group(&self.source_id, DEFAULT_WORKSPACE_GROUP);
        let node_attr = escape_xml_attr(&self.node_id);
        let group_attr = escape_xml_attr(&wired_group);

        match actor {
            Actor::Foreground => {
                let cap = remaining_bytes.min(MAX_BEFORE_INFER_FG_BYTES);
                let ordered = self.snapshot_ordered_workspaces();
                render_foreground_workspace_xml(
                    &self.node_id,
                    &wired_group,
                    &node_attr,
                    &group_attr,
                    &ordered,
                    cap,
                )
            }
            Actor::Bot { .. } => {
                let cap = remaining_bytes.min(MAX_BEFORE_INFER_BOT_BYTES);
                let label_node = bot_labels
                    .get(LABEL_WORKSPACE_NODE)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let label_ws = bot_labels
                    .get(LABEL_WORKSPACE_ID)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                match (label_node, label_ws) {
                    (Some(other), _) if other != self.node_id => None,
                    (None, None) => {
                        let default_ws = self.get_workspace(DEFAULT_WORKSPACE_ID)?;
                        render_unbound_bot_workspace_xml(&node_attr, &group_attr, &default_ws, cap)
                    }
                    (None, Some(ws_id)) => {
                        let ws_attr = escape_xml_attr(ws_id);
                        let header = format!(
                            "<workspace_context node=\"{node_attr}\" group=\"{group_attr}\" workspace_id=\"{ws_attr}\" status=\"not_found\">\n"
                        );
                        let full = format!(
                            "{header}Bot sets {LABEL_WORKSPACE_ID}='{}' without {LABEL_WORKSPACE_NODE}. Do not retry workspace commands; ask the user or coordinator to set {LABEL_WORKSPACE_NODE}='{}' or remove {LABEL_WORKSPACE_ID}.\n{WORKSPACE_XML_CLOSE}",
                            escape_xml_text(ws_id),
                            escape_xml_text(&self.node_id),
                        );
                        clamp_workspace_xml(full, header.len(), cap)
                    }
                    (Some(_), maybe_ws) => {
                        let target_id = maybe_ws.unwrap_or(DEFAULT_WORKSPACE_ID);
                        let target_ws = self.get_workspace(target_id);
                        render_bound_bot_workspace_xml(
                            &node_attr,
                            &group_attr,
                            target_id,
                            target_ws.as_deref(),
                            cap,
                        )
                    }
                }
            }
            Actor::Control { .. } | Actor::Extension { .. } => None,
        }
    }

    /// Returns live status across all logical workspaces (backs Control Plane `"<ns>.status"`).
    #[must_use]
    pub fn workspace_status(&self) -> WorkspaceStatusReport {
        let live = self.live_state();
        let ordered = self.snapshot_ordered_workspaces();
        let workspaces: Vec<WorkspaceStatus> = ordered
            .iter()
            .map(|ws| self.workspace_to_status(ws))
            .collect();
        let totals = self.procs.counts_all();

        let sync_snap = self.skill_sync.as_ref().map(|s| s.snapshot());
        WorkspaceStatusReport {
            node_id: self.node_id.clone(),
            sandbox: live.sandbox,
            mirror_profile: live.mirror_profile,
            config_revision: live.config_revision,
            reap_on_bot_close: live.reap_on_bot_close,
            limits: live.limits,
            spool_dir: self.spool_dir.display().to_string(),
            skills_dir: self.skills_dir.as_ref().map(|p| p.display().to_string()),
            synced_root_sha256: sync_snap.as_ref().and_then(|s| s.root_sha256.clone()),
            synced_skills: sync_snap.as_ref().map_or_default(|s| s.synced_skills),
            allow_skill_write: live.allow_skill_write,
            last_skill_sync_error: sync_snap.and_then(|s| s.last_error),
            workspaces,
            running_procs: totals.running,
            exited_procs: totals.exited,
        }
    }

    /// Runs live configuration, sandbox, spool, and logical workspace health diagnostics
    /// (backs `"<ns>.test_config"`).
    #[must_use]
    pub fn workspace_test_config(&self) -> WorkspaceConfigTestReport {
        let live = self.live_state();
        let mut checks = Vec::new();
        let mut all_ok = true;

        match probe_sandbox(live.sandbox.requested_mode, self.has_self_exe) {
            Ok(report) => checks.push(WorkspaceHealthCheck {
                name: "sandbox".to_owned(),
                ok: true,
                detail: format!("{} ({})", report.effective_level, report.note),
            }),
            Err(err) => {
                all_ok = false;
                checks.push(WorkspaceHealthCheck {
                    name: "sandbox".to_owned(),
                    ok: false,
                    detail: err.to_string(),
                });
            }
        }

        let spool_ok = self.spool_dir.is_dir();
        if !spool_ok {
            all_ok = false;
        }
        checks.push(WorkspaceHealthCheck {
            name: "spool_dir".to_owned(),
            ok: spool_ok,
            detail: if spool_ok {
                format!("accessible at {}", self.spool_dir.display())
            } else {
                format!("missing or unreadable: {}", self.spool_dir.display())
            },
        });

        let ordered = self.snapshot_ordered_workspaces();
        for ws in &ordered {
            let check = check_workspace_health(ws);
            if !check.ok {
                all_ok = false;
            }
            checks.push(check);
        }

        if let Some(syncer) = &self.skill_sync {
            let snap = syncer.snapshot();
            let skills_ok = snap.last_error.is_none();
            if !skills_ok {
                all_ok = false;
            }
            checks.push(WorkspaceHealthCheck {
                name: "skills_sync".to_owned(),
                ok: skills_ok,
                detail: snap.last_error.unwrap_or_else(|| {
                    format!(
                        "{} synced at {}",
                        snap.synced_skills,
                        snap.skills_dir.display()
                    )
                }),
            });
        }

        let workspaces_checked = ordered.len();
        let message = if all_ok {
            format!(
                "Workspace healthy: {workspaces_checked} workspace(s), sandbox {}, mirror {}, config rev {}",
                live.sandbox.effective_level, live.mirror_profile, live.config_revision
            )
        } else {
            let failed: Vec<&str> = checks
                .iter()
                .filter(|c| !c.ok)
                .map(|c| c.name.as_str())
                .collect();
            format!("Workspace check failed: {}", failed.join(", "))
        };

        WorkspaceConfigTestReport {
            ok: all_ok,
            config_revision: live.config_revision,
            sandbox_level: live.sandbox.effective_level,
            mirror_profile: live.mirror_profile,
            workspaces_checked,
            checks,
            message,
        }
    }

    /// Lists logical workspaces (or returns one matching `workspace_id`; backs `"<ns>.workspace.list"`).
    pub fn workspace_list(&self, req: &WorkspaceListRequest) -> Result<WorkspaceListResponse> {
        if let Some(raw_id) = req
            .workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ws = self
                .get_workspace(raw_id)
                .ok_or_else(|| WorkspaceError::NotFound(format!("unknown workspace '{raw_id}'")))?;
            return Ok(WorkspaceListResponse {
                workspaces: vec![self.workspace_to_status(&ws)],
            });
        }
        let ordered = self.snapshot_ordered_workspaces();
        let workspaces = ordered
            .iter()
            .map(|ws| self.workspace_to_status(ws))
            .collect();
        Ok(WorkspaceListResponse { workspaces })
    }

    /// Hot-registers or updates a logical workspace, persisting to cloud `StateStore` before
    /// swapping in-memory state (backs `"<ns>.workspace.upsert"`).
    pub async fn workspace_upsert(
        &self,
        req: &WorkspaceUpsertRequest,
    ) -> Result<WorkspaceUpsertResponse> {
        let _guard = self.mutate_lock.lock().await;
        if !self.state_loaded.load(Ordering::Acquire) {
            self.sync_persisted_workspaces_locked().await?;
        }

        let validated = self.validate_upsert_request(req)?;
        let workspace_id = validated.workspace_id;
        let extra_dirs_in = req.extra_dirs.clone();
        let create_if_missing = req.create_if_missing;
        let target_root = validated.target_root;
        let effective_env = self.effective_child_env();
        let (dirs, probe) = tokio::task::spawn_blocking(move || -> Result<_> {
            let dirs = WorkspaceDirs::open(&target_root, &extra_dirs_in, create_if_missing)?;
            let probe = probe_workspace(dirs.canonical_root(), &effective_env);
            Ok((Arc::new(dirs), probe))
        })
        .await
        .map_err(|err| WorkspaceError::Process(format!("workspace open task panicked: {err}")))??;

        let now_ms = system_now_ms();
        let created = validated.existing.is_none();
        let created_at_ms = validated
            .existing
            .as_ref()
            .map_or(now_ms, |prev| prev.record.created_at_ms);
        let record = WorkspaceRecord {
            workspace_id: workspace_id.clone(),
            name: validated.name,
            root: dirs.canonical_root().to_path_buf(),
            extra_dirs: dirs.extra_canonical_roots(),
            created_at_ms,
            updated_at_ms: now_ms,
        };
        let next_ws = Arc::new(LogicalWorkspace {
            record: record.clone(),
            is_default: validated.is_default,
            runtime: WorkspaceRuntime::Ready { dirs, probe },
        });

        let candidate_state = {
            let mut next_map = self
                .workspaces
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            next_map.insert(workspace_id.clone(), Arc::clone(&next_ws));
            build_persisted_state(&next_map)
        };
        if let Some(ref client) = self.omachine {
            persist_state_doc(client, &candidate_state).await?;
        }

        self.workspaces
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(workspace_id.clone(), Arc::clone(&next_ws));

        let status = self.workspace_to_status(&next_ws);
        self.emit_workspaces_changed_signal(
            if created { "created" } else { "updated" },
            &workspace_id,
            &json!({
                "root": status.root,
                "extra_dirs": status.extra_dirs,
            }),
        );
        info!(
            node_id = %self.node_id,
            workspace_id = %workspace_id,
            created,
            root = %record.root.display(),
            extra_dirs = record.extra_dirs.len(),
            "upserted logical workspace"
        );
        Ok(WorkspaceUpsertResponse {
            workspace: status,
            created,
        })
    }

    fn validate_upsert_request(&self, req: &WorkspaceUpsertRequest) -> Result<ValidatedUpsert> {
        let workspace_id = req.workspace_id.trim().to_owned();
        if !is_valid_workspace_id(&workspace_id) {
            return Err(WorkspaceError::InvalidArgument(format!(
                "invalid workspace_id '{}' (must be 1..={MAX_WORKSPACE_ID_LEN} lowercase ASCII [a-z0-9._-], starting/ending alphanumeric, without '..')",
                req.workspace_id
            )));
        }
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref display_name) = name
            && display_name.len() > MAX_WORKSPACE_NAME_LEN
        {
            return Err(WorkspaceError::InvalidArgument(format!(
                "workspace name exceeds maximum of {MAX_WORKSPACE_NAME_LEN} UTF-8 bytes"
            )));
        }
        if req.extra_dirs.len() > MAX_WORKSPACE_EXTRA_DIRS {
            return Err(WorkspaceError::LimitExceeded(format!(
                "extra_dirs exceeds maximum of {MAX_WORKSPACE_EXTRA_DIRS} directories"
            )));
        }

        let (existing, current_count) = {
            let map = self
                .workspaces
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (map.get(&workspace_id).cloned(), map.len())
        };
        if existing.is_none() && current_count >= MAX_WORKSPACES_PER_NODE {
            return Err(WorkspaceError::LimitExceeded(format!(
                "node reached maximum of {MAX_WORKSPACES_PER_NODE} logical workspaces"
            )));
        }

        let is_default = workspace_id == DEFAULT_WORKSPACE_ID;
        let target_root = if is_default {
            if let Some(ref req_root) = req.root {
                let candidate = req_root.canonicalize().unwrap_or_else(|_| req_root.clone());
                if candidate != self.default_root {
                    return Err(WorkspaceError::InvalidArgument(format!(
                        "cannot change root of built-in '{DEFAULT_WORKSPACE_ID}' workspace from '{}' to '{}'",
                        self.default_root.display(),
                        req_root.display()
                    )));
                }
            }
            self.default_root.clone()
        } else {
            let root = req.root.clone().ok_or_else(|| {
                WorkspaceError::InvalidArgument(
                    "workspace.upsert requires 'root' for non-default workspaces".to_owned(),
                )
            })?;
            if root.as_os_str().is_empty() {
                return Err(WorkspaceError::InvalidArgument(
                    "workspace 'root' path must not be empty".to_owned(),
                ));
            }
            root
        };

        Ok(ValidatedUpsert {
            workspace_id,
            name,
            existing,
            is_default,
            target_root,
        })
    }

    /// Removes a non-default logical workspace, enforcing running-process protection unless
    /// `force == true` and persisting to cloud `StateStore` before mutating memory
    /// (backs `"<ns>.workspace.remove"`).
    pub async fn workspace_remove(
        &self,
        req: &WorkspaceRemoveRequest,
    ) -> Result<WorkspaceRemoveResponse> {
        let _guard = self.mutate_lock.lock().await;
        if !self.state_loaded.load(Ordering::Acquire) {
            self.sync_persisted_workspaces_locked().await?;
        }

        let workspace_id = req.workspace_id.trim().to_owned();
        if workspace_id.is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "workspace.remove requires 'workspace_id'".to_owned(),
            ));
        }
        if workspace_id == DEFAULT_WORKSPACE_ID {
            return Err(WorkspaceError::InvalidArgument(format!(
                "cannot remove built-in '{DEFAULT_WORKSPACE_ID}' workspace"
            )));
        }

        let exists = self
            .workspaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&workspace_id);
        if !exists {
            return Ok(WorkspaceRemoveResponse {
                workspace_id,
                removed: false,
                killed_procs: Vec::new(),
            });
        }

        let running = self.procs.running_count_for_workspace(&workspace_id);
        if running > 0 && !req.force {
            return Err(WorkspaceError::InvalidArgument(format!(
                "workspace '{workspace_id}' still has {running} running process(es); pass force=true to terminate them before removing"
            )));
        }

        let killed_procs = if running > 0 {
            self.procs.kill_by_workspace(&workspace_id).await
        } else {
            Vec::new()
        };

        let candidate_state = {
            let mut next_map = self
                .workspaces
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            next_map.remove(&workspace_id);
            build_persisted_state(&next_map)
        };
        if let Some(ref client) = self.omachine {
            persist_state_doc(client, &candidate_state).await?;
        }

        self.workspaces
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&workspace_id);

        self.emit_workspaces_changed_signal(
            "removed",
            &workspace_id,
            &json!({
                "killed_procs": killed_procs,
            }),
        );
        info!(
            node_id = %self.node_id,
            workspace_id = %workspace_id,
            killed = killed_procs.len(),
            "removed logical workspace"
        );
        Ok(WorkspaceRemoveResponse {
            workspace_id,
            removed: true,
            killed_procs,
        })
    }

    /// Lists active and retained processes matching `req` (backs Control Plane `"<ns>.procs"`).
    #[must_use]
    pub fn workspace_procs(&self, req: &WorkspaceProcsRequest) -> WorkspaceProcsReport {
        let procs = self.procs.list_procs_filtered(
            req.workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            req.bot_id.as_ref(),
            req.state,
        );
        WorkspaceProcsReport { procs }
    }

    /// Returns full details and non-destructive tail preview for one process (`"<ns>.proc.get"`).
    pub fn workspace_proc_get(&self, req: &WorkspaceProcGetRequest) -> Result<WorkspaceProcDetail> {
        let tail_bytes = req.tail_bytes.unwrap_or(DEFAULT_PROC_DETAIL_TAIL_BYTES);
        self.procs.get_proc_detail(req.proc_id.trim(), tail_bytes)
    }

    /// Reads bounded process output logs non-destructively (`"<ns>.proc.logs"`).
    pub async fn workspace_proc_logs(
        &self,
        req: &WorkspaceProcLogsRequest,
        cancel: &CancelToken,
    ) -> Result<WorkspaceProcLogsResponse> {
        self.procs.read_proc_logs(req, cancel).await
    }

    /// Writes operator stdin bytes and/or closes stdin on a running process (`"<ns>.proc.input"`).
    pub async fn workspace_proc_input(
        &self,
        req: &WorkspaceProcInputRequest,
    ) -> Result<WorkspaceProcInputResponse> {
        self.procs
            .write_proc_input(req.proc_id.trim(), req.input.as_deref(), req.eof)
            .await
    }

    /// Lists directory entries inside a confined logical workspace (`"<ns>.fs.list"`).
    pub async fn workspace_fs_list(
        &self,
        req: &WorkspaceFsListRequest,
    ) -> Result<WorkspaceFsListResponse> {
        let (workspace_id, dirs) =
            self.resolve_control_workspace_dirs(req.workspace_id.as_deref())?;
        let path = req.path.clone();
        let recursive = req.recursive;
        let max_depth = req.max_depth;
        let include_hidden = req.include_hidden;
        let limit = req.limit;
        let (display_path, entries, truncated) = tokio::task::spawn_blocking(move || {
            dirs.list_entries(path.as_deref(), recursive, max_depth, include_hidden, limit)
        })
        .await
        .map_err(|err| WorkspaceError::Process(format!("fs list task panicked: {err}")))??;

        Ok(WorkspaceFsListResponse {
            workspace_id,
            path: display_path,
            entries,
            truncated,
        })
    }

    /// Reads a bounded preview slice of a confined regular file (`"<ns>.fs.read"`).
    pub async fn workspace_fs_read(
        &self,
        req: &WorkspaceFsReadRequest,
    ) -> Result<WorkspaceFsReadResponse> {
        let (workspace_id, dirs) =
            self.resolve_control_workspace_dirs(req.workspace_id.as_deref())?;
        let path = req.path.clone();
        let offset_bytes = req.offset_bytes;
        let max_bytes = req
            .max_bytes
            .unwrap_or(DEFAULT_CLIENT_READ_MAX_BYTES)
            .clamp(1, MAX_CLIENT_READ_BYTES);
        let slice = tokio::task::spawn_blocking(move || {
            dirs.read_file_slice(&path, offset_bytes, max_bytes)
        })
        .await
        .map_err(|err| WorkspaceError::Process(format!("fs read task panicked: {err}")))??;

        Ok(WorkspaceFsReadResponse {
            workspace_id,
            path: slice.path,
            mime: slice.mime,
            size_bytes: slice.size_bytes,
            offset_bytes: slice.offset_bytes,
            bytes_read: slice.bytes_read,
            is_binary: slice.is_binary,
            truncated: slice.truncated,
            content: slice.content,
        })
    }

    /// Exports a confined regular workspace file into `BlobStore` (`"<ns>.fs.export_blob"`).
    pub async fn workspace_fs_export_blob(
        &self,
        req: &WorkspaceFsExportBlobRequest,
        omachine: &OMachineClient,
        cancel: &CancelToken,
    ) -> Result<WorkspaceFsExportBlobResponse> {
        let (workspace_id, dirs) =
            self.resolve_control_workspace_dirs(req.workspace_id.as_deref())?;
        let max_blob = self.live_state().limits.max_blob_transfer_bytes;
        let out = push_blob(
            dirs,
            omachine,
            PushBlobRequest {
                path: req.path.clone(),
                mime: req.mime.clone(),
                name: req.name.clone(),
                attach: false,
            },
            max_blob,
            cancel,
        )
        .await?;
        Ok(WorkspaceFsExportBlobResponse {
            workspace_id,
            blob_id: out.response.blob_id,
            path: out.response.path,
            mime: out.response.mime,
            name: out.response.name,
            size_bytes: out.response.size_bytes,
        })
    }

    /// Kills matching running processes across the node (backs Control Plane `"<ns>.kill"`).
    pub async fn workspace_kill(&self, req: &WorkspaceKillRequest) -> Result<WorkspaceKillReport> {
        if !req.all && req.proc_id.is_none() && req.bot_id.is_none() {
            let ns = self
                .control_namespace
                .as_deref()
                .unwrap_or(DEFAULT_WORKSPACE_CONTROL_NAMESPACE);
            return Err(WorkspaceError::InvalidArgument(format!(
                "{ns}.{CONTROL_KILL} requires 'proc_id', 'bot_id', or 'all: true'"
            )));
        }

        let ws_filter = req
            .workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let killed = if req.all {
            self.procs.kill_all_running(ws_filter).await
        } else if let Some(ref bot_id) = req.bot_id {
            self.procs.kill_by_bot(bot_id, ws_filter).await
        } else if let Some(ref proc_id) = req.proc_id {
            if self.procs.kill_proc(proc_id.trim(), ws_filter).await {
                vec![proc_id.trim().to_owned()]
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        Ok(WorkspaceKillReport { killed })
    }

    /// Terminates every currently running process owned by `bot_id` across all workspaces on this node.
    pub async fn reap_bot_procs(&self, bot_id: &BotId) -> Vec<String> {
        self.procs.kill_by_bot(bot_id, None).await
    }

    /// Gracefully terminates all running processes, stops the `om-call` bridge and skill syncing,
    /// and cleans up spool files.
    pub async fn shutdown(&self) {
        if let Some(syncer) = &self.skill_sync {
            syncer.shutdown().await;
        }
        if let Some(bridge) = &self.call_bridge {
            bridge.shutdown();
        }
        self.procs.shutdown().await;
    }

    fn get_workspace(&self, workspace_id: &str) -> Option<Arc<LogicalWorkspace>> {
        self.workspaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(workspace_id)
            .cloned()
    }

    fn snapshot_ordered_workspaces(&self) -> Vec<Arc<LogicalWorkspace>> {
        let mut items: Vec<Arc<LogicalWorkspace>> = self
            .workspaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| b.record.updated_at_ms.cmp(&a.record.updated_at_ms))
                .then_with(|| a.record.workspace_id.cmp(&b.record.workspace_id))
        });
        items
    }

    fn workspace_to_status(&self, ws: &LogicalWorkspace) -> WorkspaceStatus {
        let counts = self.procs.counts_for_workspace(&ws.record.workspace_id);
        let (health, probe) = match &ws.runtime {
            WorkspaceRuntime::Ready { probe, .. } => {
                (WorkspaceHealth::Ready, Some(probe_to_dto(probe)))
            }
            WorkspaceRuntime::Unavailable { reason } => (
                WorkspaceHealth::Unavailable {
                    reason: reason.clone(),
                },
                None,
            ),
        };
        WorkspaceStatus {
            workspace_id: ws.record.workspace_id.clone(),
            name: ws.record.name.clone(),
            root: ws.record.root.display().to_string(),
            extra_dirs: ws
                .record
                .extra_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            is_default: ws.is_default,
            health,
            running_procs: counts.running,
            exited_procs: counts.exited,
            created_at_ms: ws.record.created_at_ms,
            updated_at_ms: ws.record.updated_at_ms,
            probe,
        }
    }

    fn resolve_control_workspace_dirs(
        &self,
        workspace_id: Option<&str>,
    ) -> Result<(String, Arc<WorkspaceDirs>)> {
        let target_id = workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WORKSPACE_ID);
        let ws = self
            .get_workspace(target_id)
            .ok_or_else(|| WorkspaceError::NotFound(format!("unknown workspace '{target_id}'")))?;
        match &ws.runtime {
            WorkspaceRuntime::Ready { dirs, .. } => {
                Ok((ws.record.workspace_id.clone(), Arc::clone(dirs)))
            }
            WorkspaceRuntime::Unavailable { reason } => Err(WorkspaceError::Unavailable(format!(
                "workspace '{target_id}' is unavailable: {reason}"
            ))),
        }
    }

    fn resolve_actor_workspace_dirs(
        &self,
        ctx: &ExtensionCallContext,
    ) -> Result<(String, Arc<WorkspaceDirs>)> {
        let labels = ctx.bot_labels();
        let label_node = labels
            .get(LABEL_WORKSPACE_NODE)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let label_ws = labels
            .get(LABEL_WORKSPACE_ID)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let target_id = match (label_node, label_ws) {
            (None, None) => DEFAULT_WORKSPACE_ID,
            (Some(node), maybe_ws) if node == self.node_id => {
                maybe_ws.unwrap_or(DEFAULT_WORKSPACE_ID)
            }
            (Some(other), _) => {
                return Err(WorkspaceError::NotFound(format!(
                    "bot is bound to workspace node '{other}', not node '{}'; do not retry on this node — invoke the workspace tools on node '{other}' (if no tools for '{other}' are mounted, that node is offline or not attached to this bot; report to the user or coordinator to switch {LABEL_WORKSPACE_NODE})",
                    self.node_id
                )));
            }
            (None, Some(ws_id)) => {
                return Err(WorkspaceError::NotFound(format!(
                    "bot sets {LABEL_WORKSPACE_ID}='{ws_id}' without {LABEL_WORKSPACE_NODE}; do not retry — ask the user or coordinator to set {LABEL_WORKSPACE_NODE}='{}' or remove {LABEL_WORKSPACE_ID}",
                    self.node_id
                )));
            }
        };

        let ws = self.get_workspace(target_id).ok_or_else(|| {
            WorkspaceError::NotFound(format!(
                "workspace '{target_id}' is not registered on node '{}'; do not retry — ask the user or coordinator to re-attach it or update {LABEL_WORKSPACE_ID}",
                self.node_id
            ))
        })?;
        match &ws.runtime {
            WorkspaceRuntime::Ready { dirs, .. } => {
                Ok((ws.record.workspace_id.clone(), Arc::clone(dirs)))
            }
            WorkspaceRuntime::Unavailable { reason } => Err(WorkspaceError::Unavailable(format!(
                "workspace '{target_id}' is currently unavailable ({reason}); do not retry until the directory is accessible again"
            ))),
        }
    }

    fn emit_workspaces_changed_signal(&self, action: &str, workspace_id: &str, extra: &Value) {
        let (Some(client), Some(ns)) = (self.omachine.clone(), self.control_namespace.clone())
        else {
            return;
        };
        let signal_name = format!("{ns}.{SIGNAL_SUFFIX_WORKSPACES_CHANGED}");
        let mut payload = json!({
            "node_id": self.node_id,
            "action": action,
            "workspace_id": workspace_id,
            "timestamp_ms": system_now_ms(),
        });
        if let (Some(dst), Some(src)) = (payload.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        tokio::spawn(async move {
            if let Err(err) = client.signals().emit_simple(&signal_name, payload).await {
                debug!(signal = %signal_name, error = %err, "best-effort workspaces.changed signal skipped");
            }
        });
    }

    async fn invoke_fs_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: &ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        match action {
            CONTROL_FS_LIST => {
                let req: WorkspaceFsListRequest = if payload.is_null() {
                    WorkspaceFsListRequest::default()
                } else {
                    decode_control_req(namespace, action, payload)?
                };
                let report = self
                    .workspace_fs_list(&req)
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(report)
            }
            CONTROL_FS_READ => {
                let req: WorkspaceFsReadRequest = decode_control_req(namespace, action, payload)?;
                let report = self
                    .workspace_fs_read(&req)
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(report)
            }
            CONTROL_FS_EXPORT_BLOB => {
                let req: WorkspaceFsExportBlobRequest =
                    decode_control_req(namespace, action, payload)?;
                let report = self
                    .workspace_fs_export_blob(&req, ctx.omachine(), ctx.cancel())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(report)
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown control action '{namespace}.{other}'"
            ))),
        }
    }

    async fn invoke_skill_capability(
        &self,
        name: &str,
        args: Value,
        ctx: &ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        if !self.live_state().allow_skill_write {
            return Err(ExtensionHandlerError::unauthorized(format!(
                "{name} is disabled on this workspace node"
            )));
        }
        match name {
            TOOL_INSTALL_SKILL => {
                let (_, dirs) = self
                    .resolve_actor_workspace_dirs(ctx)
                    .map_err(|err| map_handler_err(&err))?;
                let req: InstallSkillRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid install_skill args: {err}"
                    ))
                })?;
                let res = install_skill(
                    dirs,
                    ctx.omachine(),
                    self.skill_sync.as_ref(),
                    req,
                    ctx.cancel(),
                )
                .await
                .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(serialize_json(&res)?))
            }
            TOOL_DELETE_SKILL => {
                let req: DeleteSkillRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid delete_skill args: {err}"
                    ))
                })?;
                let res = delete_skill(ctx.omachine(), self.skill_sync.as_ref(), req, ctx.cancel())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(serialize_json(&res)?))
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown workspace skill capability '{other}'"
            ))),
        }
    }
}

#[async_trait]
impl ExtensionHandler for WorkspaceManager {
    async fn on_registered(&self, _epoch: u64, _reconnected: bool) {
        if let Some(syncer) = &self.skill_sync {
            syncer.request_sync(None);
        }
        if !self.state_loaded.load(Ordering::Acquire)
            && let Err(err) = self.sync_persisted_workspaces().await
        {
            warn!(error = %err, "failed to load persisted workspaces after registration");
        }
    }

    async fn on_config_changed(&self, config: Arc<ExtensionConfigSnapshot>) {
        let next_cfg = match WorkspaceRuntimeConfig::from_snapshot(&config, &self.fallback_config) {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(revision = config.revision, error = %err, "ignoring invalid workspace declarative config");
                return;
            }
        };

        let next_sandbox = match probe_sandbox(next_cfg.sandbox_mode, self.has_self_exe) {
            Ok(report) => report,
            Err(err) => {
                warn!(
                    revision = config.revision,
                    sandbox_mode = %next_cfg.sandbox_mode,
                    error = %err,
                    "rejecting workspace sandbox_mode hot reload; retaining previous policy"
                );
                return;
            }
        };

        let prev = self.live_state();
        let next_mirror_profile = if next_cfg.mirror_mode == prev.mirror_mode {
            prev.mirror_profile
        } else {
            resolve_mirror_profile(next_cfg.mirror_mode).await
        };

        let mut effective_env = self.base_child_env.clone();
        apply_mirror_defaults(&mut effective_env, next_mirror_profile);
        let next_limits = next_cfg.apply_to_limits(&prev.limits);

        let capabilities_changed = prev.allow_skill_write != next_cfg.allow_skill_write
            || prev.mirror_profile != next_mirror_profile
            || prev.sandbox.effective_level != next_sandbox.effective_level
            || prev.limits.default_yield_ms != next_limits.default_yield_ms
            || prev.limits.effective_max_yield_ms() != next_limits.effective_max_yield_ms()
            || prev.limits.effective_max_wait_ms() != next_limits.effective_max_wait_ms();

        {
            let mut live = self
                .live
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            live.sandbox = next_sandbox;
            live.mirror_mode = next_cfg.mirror_mode;
            live.mirror_profile = next_mirror_profile;
            live.allow_skill_write = next_cfg.allow_skill_write;
            live.reap_on_bot_close = next_cfg.reap_on_bot_close;
            live.limits = next_limits.clone();
            live.config_revision = config.revision;
        }

        self.procs
            .update_policy(next_limits, next_cfg.sandbox_mode, effective_env);

        if capabilities_changed {
            let maybe_sender = self
                .extension_sender
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(sender) = maybe_sender
                && let Err(err) = sender.sync_capabilities(self.capability_groups()).await
            {
                warn!(revision = config.revision, error = %err, "failed to re-sync workspace capability group after config reload");
            }
        }

        info!(
            revision = config.revision,
            mirror_profile = %next_mirror_profile,
            sandbox_mode = %next_cfg.sandbox_mode,
            allow_skill_write = next_cfg.allow_skill_write,
            reap_on_bot_close = next_cfg.reap_on_bot_close,
            "applied hot workspace declarative config"
        );
    }

    async fn invoke_hook(
        &self,
        hook_id: &str,
        input: HookInput,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<HookOutput, ExtensionHandlerError> {
        if hook_id != HOOK_WORKSPACE_CONTEXT {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown workspace hook '{hook_id}'"
            )));
        }
        match input {
            HookInput::BeforeInfer(payload) => {
                let inject_texts = self
                    .render_workspace_context(
                        &payload.actor,
                        ctx.bot_labels(),
                        payload.remaining_bytes,
                    )
                    .into_iter()
                    .collect();
                Ok(HookOutput::BeforeInfer(BeforeInferOutput { inject_texts }))
            }
            other => Err(ExtensionHandlerError::invalid_argument(format!(
                "hook '{HOOK_WORKSPACE_CONTEXT}' only supports before_infer, got {}",
                other.point().as_str()
            ))),
        }
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        if group != DEFAULT_WORKSPACE_GROUP {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown workspace capability group '{group}'"
            )));
        }
        let max_blob_bytes = self.live_state().limits.max_blob_transfer_bytes;
        let owner = ctx.actor().cloned().unwrap_or(Actor::Foreground);

        match name {
            TOOL_EXEC => {
                let (workspace_id, dirs) = self
                    .resolve_actor_workspace_dirs(&ctx)
                    .map_err(|err| map_handler_err(&err))?;
                let req: ExecRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!("invalid exec args: {err}"))
                })?;
                let res = self
                    .procs
                    .exec(
                        &workspace_id,
                        dirs,
                        req,
                        owner,
                        ctx.cancel(),
                        ctx.detach(),
                        Some(&ctx),
                    )
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(format_exec_output(&res)))
            }
            TOOL_PROC => {
                let req: ProcRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!("invalid proc args: {err}"))
                })?;
                if req.id.as_deref().map(str::trim).is_none_or(str::is_empty) {
                    let list = self.procs.list_procs_for_actor(&owner);
                    let summaries: Vec<Value> = list.iter().map(project_proc_summary).collect();
                    return Ok(CapabilityOutput::text(serialize_json(
                        &json!({ "procs": summaries }),
                    )?));
                }
                let res = self
                    .procs
                    .proc(req, &owner, ctx.cancel(), ctx.detach())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(format_proc_output(&res)))
            }
            TOOL_PULL_BLOB => {
                let (_, dirs) = self
                    .resolve_actor_workspace_dirs(&ctx)
                    .map_err(|err| map_handler_err(&err))?;
                let req: PullBlobRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid pull_blob args: {err}"
                    ))
                })?;
                let res = pull_blob(dirs, ctx.omachine(), req, max_blob_bytes, ctx.cancel())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(serialize_json(&res)?))
            }
            TOOL_PUSH_BLOB => {
                let (_, dirs) = self
                    .resolve_actor_workspace_dirs(&ctx)
                    .map_err(|err| map_handler_err(&err))?;
                let req: PushBlobRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid push_blob args: {err}"
                    ))
                })?;
                let out = push_blob(dirs, ctx.omachine(), req, max_blob_bytes, ctx.cancel())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                let mut parts = vec![Part::text(serialize_json(&out.response)?)];
                if let Some(attachment) = out.attachment {
                    parts.push(attachment);
                }
                Ok(CapabilityOutput::ok(parts))
            }
            TOOL_INSTALL_SKILL | TOOL_DELETE_SKILL => {
                self.invoke_skill_capability(name, args, &ctx).await
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown workspace capability '{group}.{other}'"
            ))),
        }
    }

    async fn on_signal(&self, signal: Signal, _ctx: ExtensionSignalContext) {
        match signal {
            Signal::BotStatusChanged {
                bot_id,
                status: BotStatus::Closed,
                ..
            } if self.live_state().reap_on_bot_close => {
                let killed = self.reap_bot_procs(&bot_id).await;
                if !killed.is_empty() {
                    info!(
                        bot_id = %bot_id,
                        killed = ?killed,
                        "reaped workspace processes owned by closed bot"
                    );
                }
            }
            Signal::SkillsChanged { root_sha256 } => {
                if let Some(syncer) = &self.skill_sync {
                    syncer.request_sync(Some(&root_sha256));
                }
            }
            _ => {}
        }
    }

    async fn on_signal_lagged(&self, channel: SignalChannel, skipped: u64) {
        if channel == SignalChannel::Fact
            && let Some(syncer) = &self.skill_sync
        {
            info!(
                skipped,
                "signal fact channel lagged; triggering skill catalog reconcile"
            );
            syncer.request_sync(None);
        }
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if self.control_namespace.as_deref() != Some(namespace) {
            return Err(ExtensionHandlerError::not_found(format!(
                "unhandled control namespace '{namespace}'"
            )));
        }
        if !matches!(
            ctx.actor(),
            Some(Actor::Control { .. } | Actor::Extension { .. })
        ) {
            return Err(ExtensionHandlerError::unauthorized(
                "workspace Control Plane RPCs require an authenticated control or extension actor",
            ));
        }

        match action {
            CONTROL_STATUS => to_control_json(self.workspace_status()),
            CONTROL_TEST_CONFIG => to_control_json(self.workspace_test_config()),
            CONTROL_WORKSPACE_LIST => {
                let req: WorkspaceListRequest = if payload.is_null() {
                    WorkspaceListRequest::default()
                } else {
                    decode_control_req(namespace, action, payload)?
                };
                let report = self
                    .workspace_list(&req)
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(report)
            }
            CONTROL_WORKSPACE_UPSERT => {
                let req: WorkspaceUpsertRequest = decode_control_req(namespace, action, payload)?;
                let report = self
                    .workspace_upsert(&req)
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(report)
            }
            CONTROL_WORKSPACE_REMOVE => {
                let req: WorkspaceRemoveRequest = decode_control_req(namespace, action, payload)?;
                let report = self
                    .workspace_remove(&req)
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(report)
            }
            CONTROL_PROCS => {
                let req: WorkspaceProcsRequest = if payload.is_null() {
                    WorkspaceProcsRequest::default()
                } else {
                    decode_control_req(namespace, action, payload)?
                };
                to_control_json(self.workspace_procs(&req))
            }
            CONTROL_PROC_GET => {
                let req: WorkspaceProcGetRequest = decode_control_req(namespace, action, payload)?;
                let detail = self
                    .workspace_proc_get(&req)
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(detail)
            }
            CONTROL_PROC_LOGS => {
                let req: WorkspaceProcLogsRequest = decode_control_req(namespace, action, payload)?;
                let logs = self
                    .workspace_proc_logs(&req, ctx.cancel())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(logs)
            }
            CONTROL_PROC_INPUT => {
                let req: WorkspaceProcInputRequest =
                    decode_control_req(namespace, action, payload)?;
                let receipt = self
                    .workspace_proc_input(&req)
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(receipt)
            }
            CONTROL_KILL => {
                let req: WorkspaceKillRequest = decode_control_req(namespace, action, payload)?;
                let report = self
                    .workspace_kill(&req)
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                to_control_json(report)
            }
            CONTROL_FS_LIST | CONTROL_FS_READ | CONTROL_FS_EXPORT_BLOB => {
                self.invoke_fs_control(namespace, action, payload, &ctx)
                    .await
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown control action '{namespace}.{other}'"
            ))),
        }
    }
}

struct ValidatedUpsert {
    workspace_id: String,
    name: Option<String>,
    existing: Option<Arc<LogicalWorkspace>>,
    is_default: bool,
    target_root: PathBuf,
}

fn check_workspace_health(ws: &LogicalWorkspace) -> WorkspaceHealthCheck {
    let (ok, detail) = match &ws.runtime {
        WorkspaceRuntime::Ready { dirs, probe } => {
            let root_ok = dirs.canonical_root().is_dir()
                && dirs.extra_canonical_roots().iter().all(|p| p.is_dir());
            if root_ok {
                (
                    true,
                    format!(
                        "{} ({} extra dirs, shell: {}, {} CLI tools)",
                        dirs.canonical_root().display(),
                        dirs.extra_canonical_roots().len(),
                        probe.shell,
                        probe.available_tools.len()
                    ),
                )
            } else {
                (
                    false,
                    format!(
                        "workspace directory no longer accessible: {}",
                        dirs.canonical_root().display()
                    ),
                )
            }
        }
        WorkspaceRuntime::Unavailable { reason } => (false, format!("unavailable: {reason}")),
    };
    WorkspaceHealthCheck {
        name: format!("workspace:{}", ws.record.workspace_id),
        ok,
        detail,
    }
}

fn derive_node_id(source_id: &SourceId) -> String {
    source_id
        .extension_id()
        .map_or_else(|| source_id.as_str().to_owned(), |id| id.to_string())
}

fn rebuild_workspaces_from_state(
    default_root: &Path,
    persisted: Option<PersistedWorkspacesState>,
    effective_env: &BTreeMap<String, String>,
    now_ms: i64,
) -> (BTreeMap<String, Arc<LogicalWorkspace>>, bool) {
    let mut map = BTreeMap::new();
    let persisted_list = persisted.map_or_default(|s| s.workspaces);

    let persisted_default = persisted_list
        .iter()
        .find(|r| r.workspace_id == DEFAULT_WORKSPACE_ID);
    let mut needs_writeback = persisted_default.is_none();

    let default_name = persisted_default.and_then(|r| r.name.clone());
    let default_extra_in = persisted_default.map_or_default(|r| r.extra_dirs.clone());
    let default_created_at = persisted_default.map_or(now_ms, |r| r.created_at_ms);
    let default_updated_at = persisted_default.map_or(now_ms, |r| r.updated_at_ms);
    if persisted_default.is_some_and(|r| r.root != default_root) {
        needs_writeback = true;
    }

    let (default_runtime, default_extra_out) =
        match WorkspaceDirs::open_default(default_root, &default_extra_in) {
            Ok(dirs) => {
                let probe = probe_workspace(dirs.canonical_root(), effective_env);
                let extra = dirs.extra_canonical_roots();
                (
                    WorkspaceRuntime::Ready {
                        dirs: Arc::new(dirs),
                        probe,
                    },
                    extra,
                )
            }
            Err(err) => {
                warn!(
                    root = %default_root.display(),
                    error = %err,
                    "default workspace extra_dirs unavailable during recovery; marking degraded"
                );
                (
                    WorkspaceRuntime::Unavailable {
                        reason: err.to_string(),
                    },
                    default_extra_in,
                )
            }
        };

    map.insert(
        DEFAULT_WORKSPACE_ID.to_owned(),
        Arc::new(LogicalWorkspace {
            record: WorkspaceRecord {
                workspace_id: DEFAULT_WORKSPACE_ID.to_owned(),
                name: default_name,
                root: default_root.to_path_buf(),
                extra_dirs: default_extra_out,
                created_at_ms: default_created_at,
                updated_at_ms: default_updated_at,
            },
            is_default: true,
            runtime: default_runtime,
        }),
    );

    for rec in persisted_list {
        if rec.workspace_id == DEFAULT_WORKSPACE_ID {
            continue;
        }
        if !is_valid_workspace_id(&rec.workspace_id) {
            warn!(
                workspace_id = %rec.workspace_id,
                "skipping persisted workspace with invalid workspace_id"
            );
            continue;
        }
        if map.len() >= MAX_WORKSPACES_PER_NODE {
            warn!(
                limit = MAX_WORKSPACES_PER_NODE,
                "reached maximum logical workspaces per node during recovery; skipping remainder"
            );
            break;
        }

        let ws = open_persisted_workspace_entry(rec, effective_env);
        map.insert(ws.record.workspace_id.clone(), Arc::new(ws));
    }

    (map, needs_writeback)
}

fn open_persisted_workspace_entry(
    rec: WorkspaceRecord,
    effective_env: &BTreeMap<String, String>,
) -> LogicalWorkspace {
    let (runtime, root_out, extra_out) =
        match WorkspaceDirs::open_existing(&rec.root, &rec.extra_dirs) {
            Ok(dirs) => {
                let probe = probe_workspace(dirs.canonical_root(), effective_env);
                let root = dirs.canonical_root().to_path_buf();
                let extra = dirs.extra_canonical_roots();
                (
                    WorkspaceRuntime::Ready {
                        dirs: Arc::new(dirs),
                        probe,
                    },
                    root,
                    extra,
                )
            }
            Err(err) => {
                warn!(
                    workspace_id = %rec.workspace_id,
                    root = %rec.root.display(),
                    error = %err,
                    "persisted workspace directory unavailable on startup; marking degraded"
                );
                (
                    WorkspaceRuntime::Unavailable {
                        reason: err.to_string(),
                    },
                    rec.root,
                    rec.extra_dirs,
                )
            }
        };

    LogicalWorkspace {
        record: WorkspaceRecord {
            workspace_id: rec.workspace_id,
            name: rec.name,
            root: root_out,
            extra_dirs: extra_out,
            created_at_ms: rec.created_at_ms,
            updated_at_ms: rec.updated_at_ms,
        },
        is_default: false,
        runtime,
    }
}

fn build_persisted_state(
    map: &BTreeMap<String, Arc<LogicalWorkspace>>,
) -> PersistedWorkspacesState {
    let mut records: Vec<WorkspaceRecord> = map.values().map(|ws| ws.record.clone()).collect();
    records.sort_by(|a, b| {
        let a_def = a.workspace_id == DEFAULT_WORKSPACE_ID;
        let b_def = b.workspace_id == DEFAULT_WORKSPACE_ID;
        b_def
            .cmp(&a_def)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.workspace_id.cmp(&b.workspace_id))
    });
    PersistedWorkspacesState {
        schema_version: WORKSPACES_STATE_SCHEMA_VERSION,
        workspaces: records,
    }
}

async fn persist_state_doc(
    client: &OMachineClient,
    state: &PersistedWorkspacesState,
) -> Result<()> {
    let encoded = serde_json::to_value(state).map_err(|err| {
        WorkspaceError::Process(format!(
            "failed to encode persisted workspaces state: {err}"
        ))
    })?;
    client
        .state()
        .set(STATE_KEY_WORKSPACES, encoded)
        .await
        .map_err(|err| {
            WorkspaceError::Transport(format!("failed to persist workspaces to StateStore: {err}"))
        })
}

fn render_foreground_workspace_xml(
    node_id: &str,
    wired_group: &str,
    node_attr: &str,
    group_attr: &str,
    ordered: &[Arc<LogicalWorkspace>],
    cap: usize,
) -> Option<String> {
    let header = format!("<workspace_context node=\"{node_attr}\" group=\"{group_attr}\">\n");
    let footer = format!(
        "Delegate via {KERNEL_CAPABILITY_SPAWN} or {KERNEL_CAPABILITY_PATCH_BOT} with labels {{\"{LABEL_WORKSPACE_NODE}\": \"{}\", \"{LABEL_WORKSPACE_ID}\": \"{{id}}\"}} and groups [\"{}\"].\n{WORKSPACE_XML_CLOSE}",
        escape_xml_text(node_id),
        escape_xml_text(wired_group)
    );
    let min_envelope = header.len().saturating_add(footer.len());
    if cap < min_envelope {
        return None;
    }

    let mut body = String::new();
    let total = ordered.len();
    for (idx, ws) in ordered.iter().enumerate() {
        let label = match &ws.record.name {
            Some(name) => format!("{} ({name})", ws.record.workspace_id),
            None => ws.record.workspace_id.clone(),
        };
        let extra_note = if ws.record.extra_dirs.is_empty() {
            String::new()
        } else {
            format!(" (+{} extra)", ws.record.extra_dirs.len())
        };
        let health_tag = match &ws.runtime {
            WorkspaceRuntime::Ready { .. } => "",
            WorkspaceRuntime::Unavailable { .. } => " [unavailable]",
        };
        let line = format!("- {}{extra_note}{health_tag}\n", escape_xml_text(&label));
        let remaining_after = total.saturating_sub(idx + 1);
        let overflow_reserve = if remaining_after > 0 {
            format!("... (+{remaining_after} more)\n").len()
        } else {
            0
        };
        if header.len() + body.len() + line.len() + overflow_reserve + footer.len() > cap {
            let omitted = total.saturating_sub(idx);
            let more_line = format!("... (+{omitted} more)\n");
            if header.len() + body.len() + more_line.len() + footer.len() <= cap {
                body.push_str(&more_line);
            }
            break;
        }
        body.push_str(&line);
    }

    let full = format!("{header}{body}{footer}");
    clamp_workspace_xml(full, header.len(), cap)
}

fn render_unbound_bot_workspace_xml(
    node_attr: &str,
    group_attr: &str,
    default_ws: &LogicalWorkspace,
    cap: usize,
) -> Option<String> {
    let header = format!(
        "<workspace_context node=\"{node_attr}\" group=\"{group_attr}\" workspace_id=\"{DEFAULT_WORKSPACE_ID}\">"
    );
    let body = match &default_ws.runtime {
        WorkspaceRuntime::Ready { dirs, .. } => {
            format!(
                "default: {}",
                escape_xml_text(&dirs.canonical_root().display().to_string())
            )
        }
        WorkspaceRuntime::Unavailable { reason } => {
            format!(
                "default [unavailable]: {} (do not retry until the directory is accessible again)",
                escape_xml_text(reason)
            )
        }
    };
    let full = format!("{header}{body}{WORKSPACE_XML_CLOSE}");
    clamp_workspace_xml(full, header.len(), cap)
}

fn render_bound_bot_workspace_xml(
    node_attr: &str,
    group_attr: &str,
    target_id: &str,
    target_ws: Option<&LogicalWorkspace>,
    cap: usize,
) -> Option<String> {
    let ws_attr = escape_xml_attr(target_id);
    let Some(ws) = target_ws else {
        let header = format!(
            "<workspace_context node=\"{node_attr}\" group=\"{group_attr}\" workspace_id=\"{ws_attr}\" status=\"not_found\">\n"
        );
        let full = format!(
            "{header}Workspace '{}' is not registered on this node. Do not retry workspace commands; ask the user or coordinator to re-attach it or update this bot's {LABEL_WORKSPACE_ID} label.\n{WORKSPACE_XML_CLOSE}",
            escape_xml_text(target_id)
        );
        return clamp_workspace_xml(full, header.len(), cap);
    };

    match &ws.runtime {
        WorkspaceRuntime::Unavailable { reason } => {
            let header = format!(
                "<workspace_context node=\"{node_attr}\" group=\"{group_attr}\" workspace_id=\"{ws_attr}\" status=\"unavailable\">\n"
            );
            let full = format!(
                "{header}Workspace '{}' (root: {}) is currently unavailable: {}. Do not retry workspace commands until the directory is accessible again.\n{WORKSPACE_XML_CLOSE}",
                escape_xml_text(target_id),
                escape_xml_text(&ws.record.root.display().to_string()),
                escape_xml_text(reason),
            );
            clamp_workspace_xml(full, header.len(), cap)
        }
        WorkspaceRuntime::Ready { dirs, probe } => {
            let header = format!(
                "<workspace_context node=\"{node_attr}\" group=\"{group_attr}\" workspace_id=\"{ws_attr}\">\n"
            );
            let mut out = header.clone();
            let _ = writeln!(
                out,
                "root: {}",
                escape_xml_text(&dirs.canonical_root().display().to_string())
            );
            if let Some(ref name) = ws.record.name {
                let _ = writeln!(out, "name: {}", escape_xml_text(name));
            }
            let extras = dirs.extra_canonical_roots();
            if !extras.is_empty() {
                let rendered: Vec<String> = extras
                    .iter()
                    .map(|p| escape_xml_text(&p.display().to_string()))
                    .collect();
                let _ = writeln!(out, "extra_dirs: {}", rendered.join(", "));
            }

            let mut project_parts = Vec::new();
            if probe.is_git_repo {
                project_parts.push("git repository".to_owned());
            }
            if !probe.manifests.is_empty() {
                project_parts.push(format!("manifests: {}", probe.manifests.join(", ")));
            }
            if !probe.guidance_files.is_empty() {
                let agent_docs = probe.agent_guidance_files();
                if agent_docs.is_empty() {
                    project_parts.push(format!("docs: {}", probe.guidance_files.join(", ")));
                } else {
                    project_parts.push(format!(
                        "guidance: {} (read {} before modifying code)",
                        probe.guidance_files.join(", "),
                        agent_docs.join("/")
                    ));
                }
            }
            if !project_parts.is_empty() {
                let _ = writeln!(
                    out,
                    "project: {}",
                    escape_xml_text(&project_parts.join("; "))
                );
            }
            if !probe.available_tools.is_empty() {
                let _ = writeln!(
                    out,
                    "tools: {}",
                    escape_xml_text(&probe.available_tools.join(", "))
                );
            }
            out.push_str(WORKSPACE_XML_CLOSE);
            clamp_workspace_xml(out, header.len(), cap)
        }
    }
}

/// Escapes XML text content (`&`, `<`, `>`).
fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes XML double-quoted attribute values (`&`, `<`, `>`, `"`, `'`).
fn escape_xml_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Clamps `<workspace_context>...</workspace_context>` strictly within `max_bytes` while
/// preserving UTF-8 char boundaries, opening tag integrity, and the closing XML tag.
fn clamp_workspace_xml(mut text: String, header_len: usize, max_bytes: usize) -> Option<String> {
    if text.len() <= max_bytes {
        return Some(text);
    }
    if max_bytes < header_len.saturating_add(WORKSPACE_XML_TRUNCATED_CLOSE.len()) {
        return None;
    }
    let keep = max_bytes.saturating_sub(WORKSPACE_XML_TRUNCATED_CLOSE.len());
    let mut end = keep.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    if let Some(pos) = text.rfind('\n')
        && pos >= header_len.saturating_sub(1)
    {
        text.truncate(pos);
    } else if let Some(amp_pos) = text[header_len..].rfind('&') {
        let abs_amp = header_len + amp_pos;
        if !text[abs_amp..].contains(';') {
            text.truncate(abs_amp);
        }
    }
    text.push_str(WORKSPACE_XML_TRUNCATED_CLOSE);
    Some(text)
}

fn probe_to_dto(probe: &WorkspaceProbe) -> WorkspaceProbeSummary {
    WorkspaceProbeSummary {
        root_name: probe.root_name.clone(),
        shell: probe.shell.to_owned(),
        is_git_repo: probe.is_git_repo,
        project_tags: probe
            .project_tags()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        guidance_files: probe
            .guidance_files
            .iter()
            .copied()
            .map(str::to_owned)
            .collect(),
        manifests: probe.manifests.iter().copied().map(str::to_owned).collect(),
        available_tools: probe
            .available_tools
            .iter()
            .copied()
            .map(str::to_owned)
            .collect(),
    }
}

fn decode_control_req<T: serde::de::DeserializeOwned>(
    namespace: &str,
    action: &str,
    payload: Value,
) -> std::result::Result<T, ExtensionHandlerError> {
    serde_json::from_value(payload).map_err(|err| {
        ExtensionHandlerError::invalid_argument(format!(
            "invalid {namespace}.{action} payload: {err}"
        ))
    })
}

fn to_control_json<T: serde::Serialize>(
    value: T,
) -> std::result::Result<Value, ExtensionHandlerError> {
    serde_json::to_value(value).map_err(|err| ExtensionHandlerError::internal(err.to_string()))
}

fn resolve_canonical_dir(raw: &Path, label: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(raw)?;
    let canonical = raw.canonicalize()?;
    if !canonical.is_dir() {
        return Err(WorkspaceError::InvalidArgument(format!(
            "{label} '{}' is not a directory",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn render_default_node_claim(sandbox: &SandboxReport, allow_skill_write: bool) -> String {
    let skill_note = if allow_skill_write {
        ", and skill authoring"
    } else {
        ""
    };
    format!(
        "Workspace '{{{{group}}}}' ({}/{}): shell execution, background process control, file blob transfer{skill_note} across this node's workspaces",
        sandbox.os, sandbox.arch
    )
}

fn format_sandbox_summary(sandbox: &SandboxReport, has_skills_dir: bool) -> String {
    match sandbox.effective_level {
        SandboxLevel::LinuxLandlock => {
            let skills_ro = if has_skills_dir {
                format!(", ${OMACHINE_SKILLS_DIR}")
            } else {
                String::new()
            };
            format!(
                "filesystem sandboxed (rw: workspace root and any attached extra directories, persistent workspace $HOME, per-command $TMPDIR, /tmp; ro: system paths, spool logs{skills_ro})"
            )
        }
        SandboxLevel::MacosSeatbelt => {
            "filesystem sandboxed (writes restricted to workspace root, attached extra directories, persistent workspace $HOME, and temporary directories; reads allowed for system and toolchains; sensitive host credentials, keychains, and private stores blocked)"
                .to_owned()
        }
        SandboxLevel::LinuxProcessGroup
        | SandboxLevel::ProcessGroupOnly
        | SandboxLevel::JobObjectOnly => {
            "process-tree isolated (no OS filesystem confinement; file transfers stay confined to the workspace directories)"
                .to_owned()
        }
    }
}

fn format_byte_budget(bytes: usize) -> String {
    const MIB: usize = 1024 * 1024;
    const KIB: usize = 1024;
    if bytes.is_multiple_of(MIB) && bytes >= MIB {
        format!("{} MiB", bytes / MIB)
    } else if bytes.is_multiple_of(KIB) && bytes >= KIB {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} bytes")
    }
}

fn render_node_instructions(
    sandbox: &SandboxReport,
    mirror_profile: MirrorProfile,
    skills_dir: Option<&Path>,
    allow_skill_write: bool,
    has_call_cli: bool,
) -> String {
    let mut out = format!(
        "Workspace tool group `{{{{group}}}}` ({}/{}, shell: `{}`). Active workspace root, attached extra directories, and project details are provided per turn in `<workspace_context>`.\n\
         - Sandbox: {}",
        sandbox.os,
        sandbox.arch,
        active_shell(),
        format_sandbox_summary(sandbox, skills_dir.is_some()),
    );

    let _ = write!(
        out,
        "\n- Persistent `$HOME` is isolated per workspace (outside the workspace root) and survives across `{{{{tool:{TOOL_EXEC}}}}}` calls for caches and tool configs; `$TMPDIR` is per-command ephemeral."
    );

    if mirror_profile == MirrorProfile::Cn {
        out.push_str(
            "\n- Package mirrors: Mainland China mirror profile active (uv/pip/npm/go/rustup/hf auto-configured).",
        );
    }

    if skills_dir.is_some() {
        let _ = write!(
            out,
            "\n- Synced skills are mounted read-only at `${OMACHINE_SKILLS_DIR}/<skill-name>/`; run bundled scripts directly via `${OMACHINE_SKILLS_DIR}/<skill-name>/...`."
        );
    }

    let notify_note = if has_call_cli {
        "pass `notify_on_exit: false` to mute, or run `om-call notify \"<message>\"` inside a script to send interim alerts without exiting; "
    } else {
        "pass `notify_on_exit: false` to mute; "
    };
    let _ = write!(
        out,
        "\n- Workflow: `{{{{tool:{TOOL_EXEC}}}}}` spawns a fresh shell per call (`cwd` does not persist; pass a path relative to workspace root or an absolute path inside the workspace). Fast commands return immediately; long commands or `background: true` hand off returning `proc_id` and notify you automatically when they exit ({notify_note}follow up via `{{{{tool:{TOOL_PROC}}}}}` rather than re-running). Use `{{{{tool:{TOOL_PULL_BLOB}}}}}` / `{{{{tool:{TOOL_PUSH_BLOB}}}}}` to transfer files between stored blobs and the workspace (pass `attach: true` on `{{{{tool:{TOOL_PUSH_BLOB}}}}}` to inspect a workspace image, PDF, audio, or video directly)."
    );

    if has_call_cli {
        let _ = write!(
            out,
            "\n- Capability CLI (`om-call`): `om-call` is on `PATH` inside `{{{{tool:{TOOL_EXEC}}}}}` to invoke any of your mounted capabilities from shell or Python scripts (`om-call list`, `om-call <group>`, `om-call <group> <tool> --help`, `-o json`, `--json @file.json`, `--blob-file field=path`, `--save-blobs dir`). Use direct tools for quick single-step actions; use `{{{{tool:{TOOL_EXEC}}}}}` + `om-call` for multi-step scripts, data processing, or background watchers."
        );
    }

    if allow_skill_write {
        let _ = write!(
            out,
            "\n- Skill authoring: use `{{{{tool:{TOOL_INSTALL_SKILL}}}}}` to publish or update a cloud skill from a workspace directory (containing `SKILL.md`) or single markdown file, and `{{{{tool:{TOOL_DELETE_SKILL}}}}}` to delete a cloud skill by name."
        );
    }

    out
}

fn exec_capability_spec(
    sandbox: &SandboxReport,
    limits: &WorkspaceLimits,
    has_call_cli: bool,
) -> CapabilitySpec {
    let inline_budget = format_byte_budget(limits.effective_inline_output_bytes());
    let default_yield_ms = limits.default_yield_ms;
    let max_yield_ms = limits.effective_max_yield_ms();

    let mut description = format!(
        "Execute a shell command inside your assigned workspace (see `<workspace_context>` for root and any extra directories). Each call spawns a fresh shell process \
         (working directory and shell variables do NOT persist across calls — pass `cwd` or chain `cd ... && ...`). \
         Stdout and stderr are merged; output exceeding {inline_budget} is head+tail truncated with the full log saved to `spool_path` \
         (readable via `rg`, `sed`, or `tail`). Stdin defaults to `/dev/null` with non-interactive defaults (`CI=true`, `PAGER=cat`, `GIT_TERMINAL_PROMPT=0`); \
         pass `interactive: true` only when sending stdin via `{{{{tool:{TOOL_PROC}}}}}`. Fast commands return immediately on exit; \
         commands still running past `yield_ms` (default {default_yield_ms} ms), started with `background: true`, or interrupted by a high-priority incoming message hand off to background (`state=running`, `proc_id`) without terminating the process and notify you automatically on exit (unless `notify_on_exit: false`; follow up via `{{{{tool:{TOOL_PROC}}}}}` instead of re-running)."
    );
    if has_call_cli {
        description.push_str(
            " Mounted capabilities are callable from scripts via `om-call` on PATH (`om-call list`, `om-call <group>`, `om-call <group> <tool> --help`, `-o json`, `om-call notify \"<text>\"`).",
        );
    }
    if sandbox.os == "windows" {
        description.push_str(
            " Runs under PowerShell with UTF-8 console output; avoid POSIX-only syntax (use `;` instead of `&&` on Windows PowerShell 5.1, and quote paths containing spaces).",
        );
    }

    CapabilitySpec {
        name: TOOL_EXEC.to_owned(),
        description,
        params_schema: json!({
            "type": "object",
            "required": ["cmd"],
            "properties": {
                "cmd": {
                    "type": "string",
                    "description": "Shell command string to execute."
                },
                "cwd": {
                    "type": "string",
                    "description": "Optional working directory: relative to workspace root or an absolute path inside the workspace (defaults to workspace root; does not persist to later calls)."
                },
                "yield_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": max_yield_ms,
                    "description": format!(
                        "Bounded synchronous wait window in milliseconds (exact parameter name `yield_ms`; default {default_yield_ms}, max {max_yield_ms}). Returns immediately when the command exits; if still running after `yield_ms`, hands off to background and returns `proc_id` (0 hands off immediately unless already exited)."
                    )
                },
                "background": {
                    "type": "boolean",
                    "description": "Start immediately in background with stdin piped and return proc_id."
                },
                "interactive": {
                    "type": "boolean",
                    "description": format!("Keep stdin pipe open so subsequent {{{{tool:{TOOL_PROC}}}}}(id=..., input=...) calls can write to the process.")
                },
                "notify_on_exit": {
                    "type": "boolean",
                    "description": "Notify you automatically when a backgrounded command exits (default true; ignored when the command finishes synchronously)."
                }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Detach,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    }
}

fn proc_capability_spec(limits: &WorkspaceLimits) -> CapabilitySpec {
    let max_wait_ms = limits.effective_max_wait_ms();
    CapabilitySpec {
        name: TOOL_PROC.to_owned(),
        description: "Inspect, interact with, or terminate background processes you spawned. \
                      Omit `id` to list your active and recently exited processes (each showing `workspace_id` and `cwd`). \
                      With `id`, reads incremental output past the last cursor: omitting `wait_ms` (or `0`) polls immediately; \
                      `wait_ms > 0` returns immediately if unread output is already buffered, otherwise waits cleanly for new output, process exit, or an early handoff (`handoff=detached`) if a high-priority incoming message arrives (keeping the process alive and exit notifications active). \
                      Combine `input` (and optional `eof: true`) with `wait_ms` for interactive commands, or pass `kill: true` to terminate the entire process tree."
            .to_owned(),
        params_schema: json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Target proc_id you spawned (omit to list all active and retained processes you spawned)."
                },
                "input": {
                    "type": "string",
                    "description": "UTF-8 text to write to the process stdin pipe (requires interactive=true or background=true at launch)."
                },
                "eof": {
                    "type": "boolean",
                    "description": "Close the stdin pipe after writing `input` (or immediately if `input` is omitted)."
                },
                "wait_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": max_wait_ms,
                    "description": format!(
                        "Bounded wait window in milliseconds for new output or exit (max {max_wait_ms}; 0 or omitted polls immediately; returns immediately if unread output is already buffered or a high-priority incoming message arrives)."
                    )
                },
                "kill": {
                    "type": "boolean",
                    "description": "Gracefully terminate the entire process tree (SIGTERM -> SIGKILL / JobObject)."
                }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Detach,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    }
}

fn blob_capability_specs() -> [CapabilitySpec; 2] {
    [
        CapabilitySpec {
            name: TOOL_PULL_BLOB.to_owned(),
            description: "Download a stored blob into a workspace file path \
                          (relative to workspace root or an absolute path inside the workspace; rejects `..`, paths outside the workspace, symlink escapes, and special files). \
                          Creates missing parent directories automatically and writes atomically."
                .to_owned(),
            params_schema: json!({
                "type": "object",
                "required": ["blob_id", "path"],
                "properties": {
                    "blob_id": {
                        "type": "string",
                        "description": "Source blob ID."
                    },
                    "path": {
                        "type": "string",
                        "description": "Destination file path: relative to workspace root or an absolute path inside the workspace (no `..`)."
                    },
                    "overwrite": {
                        "type": "boolean",
                        "description": "Replace destination if it already exists (default false)."
                    }
                },
                "additionalProperties": false
            }),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
surface: proto::InvocationSurface::Direct,
        },
        CapabilitySpec {
            name: TOOL_PUSH_BLOB.to_owned(),
            description: "Upload a regular file from the workspace as a stored blob \
                          (relative to workspace root or an absolute path inside the workspace; rejects `..`, paths outside the workspace, symlink escapes, FIFOs, and device nodes). \
                          Auto-detects MIME type and returns only the `blob_id` receipt by default; \
                          pass `attach: true` to also inspect a workspace image, PDF, audio, or video directly in context."
                .to_owned(),
            params_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Source file path: relative to workspace root or an absolute path inside the workspace (must be a regular file inside the workspace)."
                    },
                    "mime": {
                        "type": "string",
                        "description": "Optional explicit MIME type override."
                    },
                    "name": {
                        "type": "string",
                        "description": "Optional filename metadata stored with the blob."
                    },
                    "attach": {
                        "type": "boolean",
                        "description": "Attach inline media in the tool result for direct visual/document inspection (default false)."
                    }
                },
                "additionalProperties": false
            }),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
surface: proto::InvocationSurface::Direct,
        },
    ]
}

fn build_node_capability_group(
    custom_claim: Option<&str>,
    sandbox: &SandboxReport,
    mirror_profile: MirrorProfile,
    skills_dir: Option<&Path>,
    allow_skill_write: bool,
    has_call_cli: bool,
    limits: &WorkspaceLimits,
) -> CapabilityGroup {
    let instructions = render_node_instructions(
        sandbox,
        mirror_profile,
        skills_dir,
        allow_skill_write,
        has_call_cli,
    );

    let mut entries = Vec::with_capacity(if allow_skill_write { 6 } else { 4 });
    entries.push(exec_capability_spec(sandbox, limits, has_call_cli));
    entries.push(proc_capability_spec(limits));
    entries.extend(blob_capability_specs());
    if allow_skill_write {
        entries.extend(skill_write_capability_specs());
    }

    let claim = custom_claim
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || render_default_node_claim(sandbox, allow_skill_write),
            ToOwned::to_owned,
        );

    CapabilityGroup {
        name: DEFAULT_WORKSPACE_GROUP.to_owned(),
        exposure: AgentExposure::Bot,
        interface: proto::InterfaceContract::parse("workspace@1.0").ok(),
        claim: Some(claim),
        instructions: Some(instructions),
        entries,
        requires: Vec::new(),
    }
}

fn open_default_workspace_map(
    default_workdir: &Path,
    effective_child_env: &BTreeMap<String, String>,
) -> Result<(PathBuf, BTreeMap<String, Arc<LogicalWorkspace>>)> {
    let default_dirs = Arc::new(WorkspaceDirs::open_default(default_workdir, &[])?);
    let default_root = default_dirs.canonical_root().to_path_buf();
    let default_probe = probe_workspace(&default_root, effective_child_env);
    let now_ms = system_now_ms();
    let default_ws = Arc::new(LogicalWorkspace {
        record: WorkspaceRecord {
            workspace_id: DEFAULT_WORKSPACE_ID.to_owned(),
            name: None,
            root: default_root.clone(),
            extra_dirs: Vec::new(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        },
        is_default: true,
        runtime: WorkspaceRuntime::Ready {
            dirs: default_dirs,
            probe: default_probe,
        },
    });
    let mut workspaces = BTreeMap::new();
    workspaces.insert(DEFAULT_WORKSPACE_ID.to_owned(), default_ws);
    Ok((default_root, workspaces))
}

fn init_call_bridge_and_bin(
    spool_dir: &Path,
    self_exe: Option<&Path>,
    omachine: Option<&OMachineClient>,
    max_blob_transfer_bytes: u64,
) -> (
    Option<crate::call_bridge::MaterializedCallBin>,
    Option<Arc<CallBridge>>,
) {
    let call_bin_source = workspace_call_bin_override().or_else(|| self_exe.map(Path::to_path_buf));
    let call_bin = match call_bin_source {
        Some(src) if src.is_file() => {
            let bin_dir = spool_dir.join(".bin");
            match materialize_om_call_bin(&bin_dir, &src) {
                Ok(bin) => Some(bin),
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to materialize om-call helper binary; continuing without PATH helper"
                    );
                    None
                }
            }
        }
        _ => None,
    };
    let call_bridge = omachine.and_then(|client| {
        match CallBridge::start(client.clone(), max_blob_transfer_bytes) {
            Ok(bridge) => Some(bridge),
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to start om-call bridge; continuing without bridge"
                );
                None
            }
        }
    });
    (call_bin, call_bridge)
}

fn map_handler_err(err: &WorkspaceError) -> ExtensionHandlerError {
    ExtensionHandlerError::new(err.code(), err.to_string())
}

fn serialize_json<T: serde::Serialize>(
    value: &T,
) -> std::result::Result<String, ExtensionHandlerError> {
    serde_json::to_string(value).map_err(|err| ExtensionHandlerError::internal(err.to_string()))
}

const fn process_state_label(state: ProcessState) -> &'static str {
    match state {
        ProcessState::Running => "running",
        ProcessState::Exited => "exited",
        ProcessState::Killed => "killed",
    }
}

fn actor_short_label(actor: &Actor) -> String {
    match actor {
        Actor::Foreground => "foreground".to_owned(),
        Actor::Bot { id, .. } => format!("bot:{id}"),
        Actor::Control { source_id, .. } => format!("control:{source_id}"),
        Actor::Extension { id } => format!("ext:{id}"),
    }
}

fn format_exec_output(res: &ExecResponse) -> String {
    let mut header = format!(
        "state={} workspace={}",
        process_state_label(res.state),
        res.workspace_id
    );
    if let Some(code) = res.exit_code {
        let _ = write!(header, " exit_code={code}");
    }
    if let Some(sig) = res.signal {
        let _ = write!(header, " signal={sig}");
    }
    if res.oom_killed {
        header.push_str(" oom_killed=true");
    }
    if let Some(ref proc_id) = res.proc_id {
        let _ = write!(header, " proc_id={proc_id}");
    }
    let _ = write!(header, " cwd={} elapsed_ms={}", res.cwd, res.elapsed_ms);
    if res.silent_for_ms > 0 {
        let _ = write!(header, " silent_for_ms={}", res.silent_for_ms);
    }
    if let Some(ref reason) = res.handoff_reason {
        let _ = write!(header, " handoff={reason}");
    }
    if res.truncated_bytes > 0 {
        let _ = write!(header, " truncated_bytes={}", res.truncated_bytes);
    }
    if res.dropped_bytes > 0 {
        let _ = write!(header, " dropped_bytes={}", res.dropped_bytes);
    }
    if let Some(ref spool) = res.spool_path {
        let _ = write!(header, " spool_path={spool}");
    }
    if res.output.is_empty() {
        header
    } else {
        format!("{header}\n--- output ---\n{}", res.output)
    }
}

fn format_proc_output(res: &ProcResponse) -> String {
    let mut header = format!(
        "proc_id={} workspace={} state={} owner={}",
        res.proc_id,
        res.workspace_id,
        process_state_label(res.state),
        actor_short_label(&res.owner)
    );
    if let Some(code) = res.exit_code {
        let _ = write!(header, " exit_code={code}");
    }
    if let Some(sig) = res.signal {
        let _ = write!(header, " signal={sig}");
    }
    if res.oom_killed {
        header.push_str(" oom_killed=true");
    }
    let _ = write!(
        header,
        " elapsed_ms={} silent_for_ms={} stdin_open={}",
        res.elapsed_ms, res.silent_for_ms, res.stdin_open
    );
    if let Some(ref reason) = res.handoff_reason {
        let _ = write!(header, " handoff={reason}");
    }
    if res.skipped_bytes > 0 {
        let _ = write!(header, " skipped_bytes={}", res.skipped_bytes);
    }
    if res.has_more {
        header.push_str(" has_more=true");
    }
    if res.dropped_bytes > 0 {
        let _ = write!(header, " dropped_bytes={}", res.dropped_bytes);
    }
    if let Some(ref spool) = res.spool_path {
        let _ = write!(header, " spool_path={spool}");
    }
    if res.output.is_empty() {
        header
    } else {
        format!("{header}\n--- output ---\n{}", res.output)
    }
}

fn project_proc_summary(summary: &ProcessSummary) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("proc_id".to_owned(), json!(summary.proc_id));
    obj.insert("workspace_id".to_owned(), json!(summary.workspace_id));
    obj.insert("owner".to_owned(), json!(actor_short_label(&summary.owner)));
    obj.insert("command".to_owned(), json!(summary.command));
    obj.insert("cwd".to_owned(), json!(summary.cwd));
    obj.insert("state".to_owned(), json!(summary.state));
    if let Some(code) = summary.exit_code {
        obj.insert("exit_code".to_owned(), json!(code));
    }
    if let Some(sig) = summary.signal {
        obj.insert("signal".to_owned(), json!(sig));
    }
    if summary.oom_killed {
        obj.insert("oom_killed".to_owned(), json!(true));
    }
    obj.insert("elapsed_ms".to_owned(), json!(summary.elapsed_ms));
    obj.insert("silent_for_ms".to_owned(), json!(summary.silent_for_ms));
    obj.insert("stdin_open".to_owned(), json!(summary.stdin_open));
    if let Some(ref spool) = summary.spool_path {
        obj.insert("spool_path".to_owned(), json!(spool));
    }
    Value::Object(obj)
}

fn validate_control_namespace(raw: Option<&str>) -> Result<Option<String>> {
    raw.map(|value| {
        let trimmed = value.trim();
        if !is_valid_control_namespace(trimmed) {
            return Err(WorkspaceError::InvalidArgument(format!(
                "invalid control namespace '{value}' (must be valid kebab-case and not reserved by the kernel)"
            )));
        }
        Ok(trimmed.to_owned())
    })
    .transpose()
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
