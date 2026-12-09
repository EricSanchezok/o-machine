// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-mount [`WorkspaceManager`] implementing [`sdk::ExtensionHandler`] across Capability
//! Upcalls (`exec`, `proc`, `pull_blob`, `push_blob`), Signal Upcalls (`BotStatus::Closed`
//! process reaping & `SkillsChanged` sync), and Control Upcalls (`workspace.*`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::Part;
use proto::permissions::is_valid_control_namespace;
use proto::signal::{Signal, SignalChannel, SignalSpec};
use proto::store::BotStatus;
use proto::{
    Actor, BotId, CapabilityOutput, ControlActionSpec, ControlServiceSpec, ExtensionConfigSnapshot,
    Value,
};
use sdk::{
    CancelToken, ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSender,
    ExtensionSignalContext, OMachineClient,
};
use serde_json::json;
use tracing::{info, warn};

use crate::blob_bridge::{PullBlobRequest, PushBlobRequest, pull_blob, push_blob};
use crate::config::WorkspaceRuntimeConfig;
use crate::contract::{
    CONTROL_FS_EXPORT_BLOB, CONTROL_FS_LIST, CONTROL_FS_READ, CONTROL_KILL, CONTROL_PROC_GET,
    CONTROL_PROC_INPUT, CONTROL_PROC_LOGS, CONTROL_PROCS, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    DEFAULT_CLIENT_READ_MAX_BYTES, DEFAULT_PROC_DETAIL_TAIL_BYTES,
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, MAX_CLIENT_READ_BYTES, MAX_FS_LIST_DEPTH,
    MAX_FS_LIST_LIMIT, MAX_PROC_LOGS_WAIT_MS, MirrorMode, MirrorProfile, ProcessState,
    ProcessSummary, Result, SandboxLevel, SandboxReport, TOOL_DELETE_SKILL, TOOL_EXEC,
    TOOL_INSTALL_SKILL, TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB, WorkspaceConfig,
    WorkspaceConfigTestReport, WorkspaceError, WorkspaceFsExportBlobRequest,
    WorkspaceFsExportBlobResponse, WorkspaceFsListRequest, WorkspaceFsListResponse,
    WorkspaceFsReadRequest, WorkspaceFsReadResponse, WorkspaceHealthCheck, WorkspaceKillReport,
    WorkspaceKillRequest, WorkspaceLimits, WorkspaceMountProbe, WorkspaceMountStatus,
    WorkspaceProcDetail, WorkspaceProcGetRequest, WorkspaceProcInputRequest,
    WorkspaceProcInputResponse, WorkspaceProcLogsRequest, WorkspaceProcLogsResponse,
    WorkspaceProcsReport, WorkspaceProcsRequest, WorkspaceStatusReport,
};
use crate::env::OMACHINE_SKILLS_DIR;
use crate::network::{apply_mirror_defaults, resolve_mirror_profile};
use crate::path::WorkspaceDir;
use crate::platform::probe_sandbox;
use crate::probe::{WorkspaceProbe, probe_workspace};
use crate::proc_manager::{
    ExecRequest, ExecResponse, ProcRequest, ProcResponse, ProcessManager, ProcessManagerConfig,
};
use crate::skill_sync::SkillSyncer;
use crate::skill_tools::{
    DeleteSkillRequest, InstallSkillRequest, delete_skill, install_skill,
    skill_write_capability_specs,
};

struct MountedWorkspace {
    group: String,
    custom_claim: Option<String>,
    dir: Arc<WorkspaceDir>,
    probe: WorkspaceProbe,
    procs: ProcessManager,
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

/// Top-level workspace extension runtime managing one or more confined mounts and implementing
/// [`sdk::ExtensionHandler`] for `WS /v1/extension`.
pub struct WorkspaceManager {
    mounts: BTreeMap<String, Arc<MountedWorkspace>>,
    spool_dir: PathBuf,
    skills_dir: Option<PathBuf>,
    skill_sync: Option<Arc<SkillSyncer>>,
    base_child_env: BTreeMap<String, String>,
    has_self_exe: bool,
    control_namespace: Option<String>,
    fallback_config: WorkspaceRuntimeConfig,
    live: RwLock<WorkspaceLiveState>,
    extension_sender: RwLock<Option<ExtensionSender>>,
}

impl std::fmt::Debug for WorkspaceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mount_names: Vec<&str> = self.mounts.keys().map(String::as_str).collect();
        let live = self.live_state();
        f.debug_struct("WorkspaceManager")
            .field("mounts", &mount_names)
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
    /// Initializes every configured workspace mount, probes the OS sandbox posture (failing fast
    /// if `SandboxMode::Strict` cannot be satisfied), starts optional incremental `$OMACHINE_SKILLS_DIR`
    /// syncing, and constructs a [`WorkspaceManager`].
    pub fn new(config: WorkspaceConfig) -> Result<Self> {
        if config.mounts.is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "WorkspaceConfig requires at least one mounted workspace".to_owned(),
            ));
        }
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
        let mounts = open_mounted_workspaces(
            &config,
            &spool_dir,
            skills_dir.as_deref(),
            &effective_child_env,
            control_namespace.as_deref(),
        )?;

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
            mounts,
            spool_dir,
            skills_dir,
            skill_sync,
            base_child_env,
            has_self_exe,
            control_namespace,
            fallback_config,
            live: RwLock::new(live),
            extension_sender: RwLock::new(None),
        })
    }

    /// Attaches the live [`ExtensionSender`] so hot configuration changes (such as toggling
    /// `allow_skill_write`) can immediately re-sync exposed [`CapabilityGroup`]s.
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

    /// Declares the 3 custom `SignalSpec`s emitted by this workspace instance (empty when no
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
            attach(SignalSpec::new(format!("{ns}.proc.started")).with_description(
                "Emitted when a managed workspace command spawns inside a mounted workspace",
            )),
            attach(SignalSpec::new(format!("{ns}.proc.exited")).with_description(
                "Emitted when a managed workspace command exits, is killed, or is OOM-terminated",
            )),
            attach(SignalSpec::new(format!("{ns}.skills.synced")).with_description(
                "Emitted when $OMACHINE_SKILLS_DIR reconciles a skill catalog update or sync error transition",
            )),
        ]
    }

    /// Declares the self-described `<ns>.*` Control Plane service (`10` actions with schemas,
    /// protocol `interface = "workspace"`), or empty when running in capability-only mode.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn control_services(&self) -> Vec<ControlServiceSpec> {
        let Some(ns) = self.control_namespace.as_deref() else {
            return Vec::new();
        };
        let mut spec = ControlServiceSpec::new(ns)
            .with_description(
                "Workspace execution sandbox, environment probes, process inspection/logs/stdin, and read-only filesystem browsing",
            )
            .with_actions(vec![
                    ControlActionSpec::new(
                        CONTROL_STATUS,
                        "Inspect mounted workspaces, environment probes, sandbox posture, limits, and process totals",
                    ),
                    ControlActionSpec::new(
                        CONTROL_TEST_CONFIG,
                        "Run workspace configuration, mount, spool, and sandbox health checks (backs ext.config.test)",
                    ),
                    ControlActionSpec::new(
                        CONTROL_PROCS,
                        "List active and recently exited workspace processes with optional mount, Bot, and state filters",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "group": { "type": "string", "description": "Optional workspace mount group filter." },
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
                            "group": { "type": "string", "description": "Optional workspace mount group (auto-resolved when single mount)." },
                            "proc_id": { "type": "string", "description": "Target process identifier (e.g. 'p1')." },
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
                            "group": { "type": "string", "description": "Optional workspace mount group (auto-resolved when single mount)." },
                            "proc_id": { "type": "string", "description": "Target process identifier (e.g. 'p1')." },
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
                            "group": { "type": "string", "description": "Optional workspace mount group (auto-resolved when single mount)." },
                            "proc_id": { "type": "string", "description": "Target running process identifier." },
                            "input": { "type": "string", "description": "UTF-8 text written into the process stdin pipe." },
                            "eof": { "type": "boolean", "description": "Close stdin after writing input (or immediately if input omitted)." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_KILL,
                        "Terminate a specific running process, all processes for a Bot, or all running processes",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "group": { "type": "string", "description": "Optional workspace mount group filter." },
                            "proc_id": { "type": "string", "description": "Specific process ID to terminate." },
                            "bot_id": { "type": "string", "description": "Terminate all running processes owned by this BotId." },
                            "all": { "type": "boolean", "description": "Terminate every running process across matching mounts." }
                        },
                        "additionalProperties": false
                    })),
                    ControlActionSpec::new(
                        CONTROL_FS_LIST,
                        "List confined workspace directory entries safely through cap-std without following external symlinks",
                    )
                    .with_input_schema(json!({
                        "type": "object",
                        "properties": {
                            "group": { "type": "string", "description": "Optional workspace mount group (auto-resolved when single mount)." },
                            "path": { "type": "string", "description": "Workspace-relative directory path (defaults to '.')." },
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
                            "group": { "type": "string", "description": "Optional workspace mount group (auto-resolved when single mount)." },
                            "path": { "type": "string", "description": "Workspace-relative path to a regular file." },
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
                            "group": { "type": "string", "description": "Optional workspace mount group (auto-resolved when single mount)." },
                            "path": { "type": "string", "description": "Workspace-relative path to a regular file." },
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

    /// Builds the [`CapabilityGroup`] definitions registered on `WS /v1/extension`.
    #[must_use]
    pub fn capability_groups(&self) -> Vec<CapabilityGroup> {
        let live = self.live_state();
        self.mounts
            .values()
            .map(|mount| {
                build_capability_group(
                    mount,
                    &live.sandbox,
                    live.mirror_profile,
                    self.skills_dir.as_deref(),
                    live.allow_skill_write,
                    &live.limits,
                )
            })
            .collect()
    }

    /// Returns live status across all mounted workspaces (backs Control Plane `"workspace.status"`).
    #[must_use]
    pub fn workspace_status(&self) -> WorkspaceStatusReport {
        let live = self.live_state();
        let mut mount_statuses = Vec::with_capacity(self.mounts.len());
        let mut total_running = 0_usize;
        let mut total_exited = 0_usize;

        for mount in self.mounts.values() {
            let counts = mount.procs.counts();
            total_running += counts.running;
            total_exited += counts.exited;
            mount_statuses.push(WorkspaceMountStatus {
                group: mount.group.clone(),
                root: mount.dir.canonical_root().display().to_string(),
                running_procs: counts.running,
                exited_procs: counts.exited,
                probe: Some(probe_to_dto(&mount.probe)),
            });
        }

        let sync_snap = self.skill_sync.as_ref().map(|s| s.snapshot());
        WorkspaceStatusReport {
            sandbox: live.sandbox,
            mirror_profile: live.mirror_profile,
            config_revision: live.config_revision,
            reap_on_bot_close: live.reap_on_bot_close,
            limits: live.limits,
            spool_dir: self.spool_dir.display().to_string(),
            skills_dir: self.skills_dir.as_ref().map(|p| p.display().to_string()),
            synced_root_sha256: sync_snap.as_ref().and_then(|s| s.root_sha256.clone()),
            synced_skills: sync_snap.as_ref().map_or(0, |s| s.synced_skills),
            allow_skill_write: live.allow_skill_write,
            last_skill_sync_error: sync_snap.and_then(|s| s.last_error),
            mounts: mount_statuses,
            running_procs: total_running,
            exited_procs: total_exited,
        }
    }

    /// Runs live configuration, sandbox, spool, and mount health diagnostics (backs `"workspace.test_config"`).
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

        for (group, mount) in &self.mounts {
            let root = mount.dir.canonical_root();
            let mount_ok = root.is_dir();
            if !mount_ok {
                all_ok = false;
            }
            checks.push(WorkspaceHealthCheck {
                name: format!("mount:{group}"),
                ok: mount_ok,
                detail: if mount_ok {
                    format!(
                        "{} (shell: {}, {} CLI tools)",
                        root.display(),
                        mount.probe.shell,
                        mount.probe.available_tools.len()
                    )
                } else {
                    format!("mount directory unavailable: {}", root.display())
                },
            });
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

        let message = if all_ok {
            format!(
                "Workspace healthy: {} mount(s), sandbox {}, mirror {}, config rev {}",
                self.mounts.len(),
                live.sandbox.effective_level,
                live.mirror_profile,
                live.config_revision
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
            mounts_checked: self.mounts.len(),
            checks,
            message,
        }
    }

    /// Lists active and retained processes matching `req` (backs Control Plane `"workspace.procs"`).
    #[must_use]
    pub fn workspace_procs(&self, req: &WorkspaceProcsRequest) -> WorkspaceProcsReport {
        let mut procs = Vec::new();
        for (group, mount) in &self.mounts {
            if req.group.as_deref().is_some_and(|want| want != group) {
                continue;
            }
            procs.extend(
                mount
                    .procs
                    .list_procs_filtered(req.bot_id.as_ref(), req.state),
            );
        }
        WorkspaceProcsReport { procs }
    }

    /// Returns full details and non-destructive tail preview for one process (`"workspace.proc.get"`).
    pub fn workspace_proc_get(&self, req: &WorkspaceProcGetRequest) -> Result<WorkspaceProcDetail> {
        let mount = self.resolve_optional_mount(req.group.as_deref())?;
        let tail_bytes = req.tail_bytes.unwrap_or(DEFAULT_PROC_DETAIL_TAIL_BYTES);
        mount.procs.get_proc_detail(req.proc_id.trim(), tail_bytes)
    }

    /// Reads bounded process output logs non-destructively (`"workspace.proc.logs"`).
    pub async fn workspace_proc_logs(
        &self,
        req: &WorkspaceProcLogsRequest,
        cancel: &CancelToken,
    ) -> Result<WorkspaceProcLogsResponse> {
        let mount = self.resolve_optional_mount(req.group.as_deref())?;
        mount.procs.read_proc_logs(req, cancel).await
    }

    /// Writes operator stdin bytes and/or closes stdin on a running process (`"workspace.proc.input"`).
    pub async fn workspace_proc_input(
        &self,
        req: &WorkspaceProcInputRequest,
    ) -> Result<WorkspaceProcInputResponse> {
        let mount = self.resolve_optional_mount(req.group.as_deref())?;
        mount
            .procs
            .write_proc_input(req.proc_id.trim(), req.input.as_deref(), req.eof)
            .await
    }

    /// Lists directory entries inside a confined workspace (`"workspace.fs.list"`).
    pub async fn workspace_fs_list(
        &self,
        req: &WorkspaceFsListRequest,
    ) -> Result<WorkspaceFsListResponse> {
        let mount = Arc::clone(self.resolve_optional_mount(req.group.as_deref())?);
        let group = mount.group.clone();
        let path = req.path.clone();
        let recursive = req.recursive;
        let max_depth = req.max_depth;
        let include_hidden = req.include_hidden;
        let limit = req.limit;
        let (display_path, entries, truncated) = tokio::task::spawn_blocking(move || {
            mount
                .dir
                .list_entries(path.as_deref(), recursive, max_depth, include_hidden, limit)
        })
        .await
        .map_err(|err| WorkspaceError::Process(format!("fs list task panicked: {err}")))??;

        Ok(WorkspaceFsListResponse {
            group,
            path: display_path,
            entries,
            truncated,
        })
    }

    /// Reads a bounded preview slice of a confined regular file (`"workspace.fs.read"`).
    pub async fn workspace_fs_read(
        &self,
        req: &WorkspaceFsReadRequest,
    ) -> Result<WorkspaceFsReadResponse> {
        let mount = Arc::clone(self.resolve_optional_mount(req.group.as_deref())?);
        let group = mount.group.clone();
        let path = req.path.clone();
        let offset_bytes = req.offset_bytes;
        let max_bytes = req
            .max_bytes
            .unwrap_or(DEFAULT_CLIENT_READ_MAX_BYTES)
            .clamp(1, MAX_CLIENT_READ_BYTES);
        let slice = tokio::task::spawn_blocking(move || {
            mount.dir.read_file_slice(&path, offset_bytes, max_bytes)
        })
        .await
        .map_err(|err| WorkspaceError::Process(format!("fs read task panicked: {err}")))??;

        Ok(WorkspaceFsReadResponse {
            group,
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

    /// Exports a confined regular workspace file into `BlobStore` (`"workspace.fs.export_blob"`).
    pub async fn workspace_fs_export_blob(
        &self,
        req: &WorkspaceFsExportBlobRequest,
        omachine: &OMachineClient,
        cancel: &CancelToken,
    ) -> Result<WorkspaceFsExportBlobResponse> {
        let mount = self.resolve_optional_mount(req.group.as_deref())?;
        let max_blob = self.live_state().limits.max_blob_transfer_bytes;
        let out = push_blob(
            Arc::clone(&mount.dir),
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
            group: mount.group.clone(),
            blob_id: out.response.blob_id,
            path: out.response.path,
            mime: out.response.mime,
            name: out.response.name,
            size_bytes: out.response.size_bytes,
        })
    }

    /// Kills matching running processes across mounts (backs Control Plane `"workspace.kill"`).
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

        let mut killed = Vec::new();
        for (group, mount) in &self.mounts {
            if req.group.as_deref().is_some_and(|want| want != group) {
                continue;
            }
            if req.all {
                killed.extend(mount.procs.kill_all_running().await);
            } else if let Some(ref bot_id) = req.bot_id {
                killed.extend(mount.procs.kill_by_bot(bot_id).await);
            } else if let Some(ref proc_id) = req.proc_id
                && mount.procs.kill_proc(proc_id).await
            {
                killed.push(proc_id.clone());
            }
        }
        Ok(WorkspaceKillReport { killed })
    }

    /// Terminates every currently running process owned by `bot_id` across all mounted workspaces.
    pub async fn reap_bot_procs(&self, bot_id: &BotId) -> Vec<String> {
        let mut killed = Vec::new();
        for mount in self.mounts.values() {
            killed.extend(mount.procs.kill_by_bot(bot_id).await);
        }
        killed
    }

    /// Gracefully terminates all running processes, stops skill syncing, and cleans up spool files.
    pub async fn shutdown(&self) {
        if let Some(syncer) = &self.skill_sync {
            syncer.shutdown().await;
        }
        for mount in self.mounts.values() {
            mount.procs.shutdown().await;
        }
    }

    fn resolve_mount(&self, group: &str) -> Result<&Arc<MountedWorkspace>> {
        self.mounts
            .get(group)
            .ok_or_else(|| WorkspaceError::NotFound(format!("unknown workspace group '{group}'")))
    }

    fn resolve_optional_mount(&self, group: Option<&str>) -> Result<&Arc<MountedWorkspace>> {
        if let Some(name) = group.map(str::trim).filter(|s| !s.is_empty()) {
            return self.resolve_mount(name);
        }
        if self.mounts.len() == 1
            && let Some(sole) = self.mounts.values().next()
        {
            return Ok(sole);
        }
        let available: Vec<&str> = self.mounts.keys().map(String::as_str).collect();
        Err(WorkspaceError::InvalidArgument(format!(
            "multiple workspace mounts are active; specify 'group' (available: {})",
            available.join(", ")
        )))
    }

    async fn invoke_skill_capability(
        &self,
        mount: &MountedWorkspace,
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
                let req: InstallSkillRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid install_skill args: {err}"
                    ))
                })?;
                let res = install_skill(
                    Arc::clone(&mount.dir),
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
            || prev.limits.default_yield_ms != next_limits.default_yield_ms;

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

        for mount in self.mounts.values() {
            mount.procs.update_policy(
                next_limits.clone(),
                next_cfg.sandbox_mode,
                effective_env.clone(),
            );
        }

        if capabilities_changed {
            let maybe_sender = self
                .extension_sender
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(sender) = maybe_sender
                && let Err(err) = sender.sync_capabilities(self.capability_groups()).await
            {
                warn!(revision = config.revision, error = %err, "failed to re-sync workspace capability groups after config reload");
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

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        let mount = self
            .resolve_mount(group)
            .map_err(|err| map_handler_err(&err))?;
        let max_blob_bytes = self.live_state().limits.max_blob_transfer_bytes;

        match name {
            TOOL_EXEC => {
                let req: ExecRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!("invalid exec args: {err}"))
                })?;
                let owner = ctx.actor().cloned().unwrap_or(Actor::Foreground);
                let res = mount
                    .procs
                    .exec(req, owner, ctx.cancel(), Some(&ctx))
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(format_exec_output(&res)))
            }
            TOOL_PROC => {
                let req: ProcRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!("invalid proc args: {err}"))
                })?;
                if req.id.as_deref().map(str::trim).is_none_or(str::is_empty) {
                    let list = mount.procs.list_procs(None);
                    let summaries: Vec<Value> = list.iter().map(project_proc_summary).collect();
                    return Ok(CapabilityOutput::text(serialize_json(
                        &json!({ "procs": summaries }),
                    )?));
                }
                let res = mount
                    .procs
                    .proc(req, ctx.cancel())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(format_proc_output(&res)))
            }
            TOOL_PULL_BLOB => {
                let req: PullBlobRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid pull_blob args: {err}"
                    ))
                })?;
                let res = pull_blob(
                    Arc::clone(&mount.dir),
                    ctx.omachine(),
                    req,
                    max_blob_bytes,
                    ctx.cancel(),
                )
                .await
                .map_err(|err| map_handler_err(&err))?;
                Ok(CapabilityOutput::text(serialize_json(&res)?))
            }
            TOOL_PUSH_BLOB => {
                let req: PushBlobRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid push_blob args: {err}"
                    ))
                })?;
                let out = push_blob(
                    Arc::clone(&mount.dir),
                    ctx.omachine(),
                    req,
                    max_blob_bytes,
                    ctx.cancel(),
                )
                .await
                .map_err(|err| map_handler_err(&err))?;
                let mut parts = vec![Part::text(serialize_json(&out.response)?)];
                if let Some(attachment) = out.attachment {
                    parts.push(attachment);
                }
                Ok(CapabilityOutput::ok(parts))
            }
            TOOL_INSTALL_SKILL | TOOL_DELETE_SKILL => {
                self.invoke_skill_capability(mount, name, args, &ctx).await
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
                "signal fact channel lagged; triggering OMS skill catalog reconcile"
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

        match action {
            CONTROL_STATUS => to_control_json(self.workspace_status()),
            CONTROL_TEST_CONFIG => to_control_json(self.workspace_test_config()),
            CONTROL_PROCS => {
                let req: WorkspaceProcsRequest =
                    serde_json::from_value(payload).unwrap_or_default();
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
}

fn probe_to_dto(probe: &WorkspaceProbe) -> WorkspaceMountProbe {
    WorkspaceMountProbe {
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

fn render_default_claim(
    probe: &WorkspaceProbe,
    sandbox: &SandboxReport,
    allow_skill_write: bool,
) -> String {
    let tags = probe.project_tags();
    let project_label = if tags.is_empty() {
        probe.root_name.clone()
    } else {
        format!("{} [{}]", probe.root_name, tags.join(", "))
    };
    let skill_note = if allow_skill_write {
        " & skill authoring"
    } else {
        ""
    };
    format!(
        "Workspace '{{{{group}}}}' ({project_label}, {}/{}): shell execution, file blob transfer{skill_note}",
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
                "filesystem sandboxed (rw: workspace root, persistent mount $HOME, per-command $TMPDIR, /tmp; ro: system paths, spool logs{skills_ro})"
            )
        }
        SandboxLevel::LinuxProcessGroup
        | SandboxLevel::ProcessGroupOnly
        | SandboxLevel::JobObjectOnly => {
            "process-tree isolated (no OS filesystem confinement; blob file transfers stay confined to workspace root)"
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

fn render_mount_instructions(
    mount: &MountedWorkspace,
    sandbox: &SandboxReport,
    mirror_profile: MirrorProfile,
    skills_dir: Option<&Path>,
    allow_skill_write: bool,
) -> String {
    let mut out = format!(
        "Workspace mount `{{{{group}}}}`: `{}` ({}/{}, shell: `{}`).\n\
         - Sandbox: {}",
        mount.dir.canonical_root().display(),
        sandbox.os,
        sandbox.arch,
        mount.probe.shell,
        format_sandbox_summary(sandbox, skills_dir.is_some()),
    );

    let mut project_parts = Vec::new();
    if mount.probe.is_git_repo {
        project_parts.push("git repository".to_owned());
    }
    if !mount.probe.manifests.is_empty() {
        project_parts.push(format!("manifests: {}", mount.probe.manifests.join(", ")));
    }
    if !mount.probe.guidance_files.is_empty() {
        let agent_docs = mount.probe.agent_guidance_files();
        if agent_docs.is_empty() {
            project_parts.push(format!("docs: {}", mount.probe.guidance_files.join(", ")));
        } else {
            project_parts.push(format!(
                "guidance: {} (read {} before modifying code)",
                mount.probe.guidance_files.join(", "),
                agent_docs.join("/")
            ));
        }
    }
    if !project_parts.is_empty() {
        let _ = write!(out, "\n- Project: {}", project_parts.join("; "));
    }

    if !mount.probe.available_tools.is_empty() {
        let _ = write!(
            out,
            "\n- Available CLI tools on PATH: {}",
            mount.probe.available_tools.join(", ")
        );
    }

    let _ = write!(
        out,
        "\n- Persistent `$HOME` is isolated per mount (outside the workspace root) and survives across `{{{{tool:{TOOL_EXEC}}}}}` calls for caches/configs; `$TMPDIR` is per-command ephemeral."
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

    let _ = write!(
        out,
        "\n- Workflow: `{{{{tool:{TOOL_EXEC}}}}}` spawns a fresh shell per call (`cwd` does not persist); fast commands return immediately, while long commands hand off to background returning `proc_id` (follow up via `{{{{tool:{TOOL_PROC}}}}}`, never re-run; for long jobs, pair with a scheduled wakeup when available instead of tight polling). Use `{{{{tool:{TOOL_PULL_BLOB}}}}}` / `{{{{tool:{TOOL_PUSH_BLOB}}}}}` to transfer files between stored blobs and the workspace (pass `attach: true` on `{{{{tool:{TOOL_PUSH_BLOB}}}}}` to also inspect a workspace image, PDF, audio, or video directly in context)."
    );

    if allow_skill_write {
        let _ = write!(
            out,
            "\n- Skill authoring: use `{{{{tool:{TOOL_INSTALL_SKILL}}}}}` to publish or update a cloud skill from a workspace directory (containing `SKILL.md`) or single markdown file, and `{{{{tool:{TOOL_DELETE_SKILL}}}}}` to delete a cloud skill by name."
        );
    }

    out
}

fn exec_capability_spec(sandbox: &SandboxReport, limits: &WorkspaceLimits) -> CapabilitySpec {
    let inline_budget = format_byte_budget(limits.effective_inline_output_bytes());
    let default_yield_ms = limits.default_yield_ms;

    let mut description = format!(
        "Execute a shell command inside the mounted workspace. Each call spawns a fresh shell process \
         (working directory and shell variables do NOT persist across calls — pass relative `cwd` or chain `cd ... && ...`). \
         Stdout and stderr are merged; output exceeding {inline_budget} is head+tail truncated with the full log saved to `spool_path` \
         (readable via `rg`, `sed`, or `tail`). Stdin defaults to `/dev/null` with non-interactive defaults (`CI=true`, `PAGER=cat`, `GIT_TERMINAL_PROMPT=0`); \
         pass `interactive: true` only when sending stdin via `{{{{tool:{TOOL_PROC}}}}}`. Fast commands return immediately on exit; \
         commands still running past `yield_ms` (default {default_yield_ms} ms) or with `background: true` return `state=running` and `proc_id` — \
         follow up via `{{{{tool:{TOOL_PROC}}}}}` instead of re-running."
    );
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
                    "description": "Optional workspace-relative working directory (defaults to workspace root; does not persist to later calls)."
                },
                "yield_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "description": format!("Milliseconds to wait synchronously before handing off to background (default {default_yield_ms}; 0 hands off immediately unless the command already exited).")
                },
                "background": {
                    "type": "boolean",
                    "description": "Start immediately in background with stdin piped and return proc_id."
                },
                "interactive": {
                    "type": "boolean",
                    "description": format!("Keep stdin pipe open so subsequent {{{{tool:{TOOL_PROC}}}}}(id=..., input=...) calls can write to the process.")
                }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
    }
}

fn proc_capability_spec() -> CapabilitySpec {
    CapabilitySpec {
        name: TOOL_PROC.to_owned(),
        description: "Inspect, interact with, or terminate managed workspace processes. \
                      Omit `id` to list active and recently exited processes (each showing `owner` and `cwd`). \
                      With `id`, reads incremental output past the last cursor: omitting `wait_ms` (or `0`) polls immediately; \
                      `wait_ms > 0` returns immediately if unread output is already buffered, otherwise waits cleanly for new output or process exit. \
                      Combine `input` (and optional `eof: true`) with `wait_ms` for interactive commands, or pass `kill: true` to terminate the entire process tree."
            .to_owned(),
        params_schema: json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Target proc_id (omit to list all active and retained processes for this workspace mount)."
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
                    "description": "Wait up to wait_ms for new output or exit (0 or omitted polls immediately; returns immediately if unread output is already buffered)."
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
        interrupt_policy: InterruptPolicy::Cancel,
    }
}

fn blob_capability_specs() -> [CapabilitySpec; 2] {
    [
        CapabilitySpec {
            name: TOOL_PULL_BLOB.to_owned(),
            description: "Download a stored blob into a workspace-relative file path \
                          (rejects absolute paths, `..`, symlink escapes, and special files). \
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
                        "description": "Workspace-relative destination path (no leading slash or `..`)."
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
        },
        CapabilitySpec {
            name: TOOL_PUSH_BLOB.to_owned(),
            description: "Upload a regular file from a workspace-relative path as a stored blob \
                          (rejects absolute paths, `..`, symlink escapes, FIFOs, and device nodes). \
                          Auto-detects MIME type and returns only the `blob_id` receipt by default; \
                          pass `attach: true` to also inspect a workspace image, PDF, audio, or video directly in context."
                .to_owned(),
            params_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative source file path (must be a regular file inside the mount)."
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
        },
    ]
}

fn build_capability_group(
    mount: &MountedWorkspace,
    sandbox: &SandboxReport,
    mirror_profile: MirrorProfile,
    skills_dir: Option<&Path>,
    allow_skill_write: bool,
    limits: &WorkspaceLimits,
) -> CapabilityGroup {
    let instructions = render_mount_instructions(
        mount,
        sandbox,
        mirror_profile,
        skills_dir,
        allow_skill_write,
    );

    let mut entries = Vec::with_capacity(if allow_skill_write { 6 } else { 4 });
    entries.push(exec_capability_spec(sandbox, limits));
    entries.push(proc_capability_spec());
    entries.extend(blob_capability_specs());
    if allow_skill_write {
        entries.extend(skill_write_capability_specs());
    }

    let claim = mount
        .custom_claim
        .clone()
        .unwrap_or_else(|| render_default_claim(&mount.probe, sandbox, allow_skill_write));

    CapabilityGroup {
        name: mount.group.clone(),
        exposure: AgentExposure::Bot,
        claim: Some(claim),
        instructions: Some(instructions),
        entries,
    }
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
    let mut header = format!("state={}", process_state_label(res.state));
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
        "proc_id={} state={} owner={}",
        res.proc_id,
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

fn open_mounted_workspaces(
    config: &WorkspaceConfig,
    spool_dir: &Path,
    skills_dir: Option<&Path>,
    effective_child_env: &BTreeMap<String, String>,
    control_namespace: Option<&str>,
) -> Result<BTreeMap<String, Arc<MountedWorkspace>>> {
    let mut mounts = BTreeMap::new();
    for mount in &config.mounts {
        if mounts.contains_key(&mount.group) {
            return Err(WorkspaceError::InvalidArgument(format!(
                "duplicate workspace mount group '{}'",
                mount.group
            )));
        }
        let dir = Arc::new(WorkspaceDir::open(&mount.root)?);
        let probe = probe_workspace(dir.canonical_root(), effective_child_env);
        let procs = ProcessManager::new(ProcessManagerConfig {
            group: mount.group.clone(),
            workspace_dir: Arc::clone(&dir),
            spool_dir: spool_dir.to_path_buf(),
            skills_dir: skills_dir.map(Path::to_path_buf),
            child_env: effective_child_env.clone(),
            sandbox_mode: config.sandbox_mode,
            self_exe: config.self_exe.clone(),
            limits: config.limits.clone(),
        })
        .with_signal_client(
            config.omachine.clone(),
            control_namespace.map(str::to_owned),
        );
        mounts.insert(
            mount.group.clone(),
            Arc::new(MountedWorkspace {
                group: mount.group.clone(),
                custom_claim: mount.claim.clone(),
                dir,
                probe,
                procs,
            }),
        );
    }
    Ok(mounts)
}
