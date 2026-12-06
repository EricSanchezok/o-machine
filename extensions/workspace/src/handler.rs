// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-mount [`WorkspaceManager`] implementing [`sdk::ExtensionHandler`] across Capability
//! Upcalls (`exec`, `proc`, `pull_blob`, `push_blob`), Observe Upcalls (`BotStatus::Closed`
//! process reaping), and Control Upcalls (`workspace.*`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::Part;
use proto::observe::{ObserveChannel, ObserveEvent};
use proto::store::BotStatus;
use proto::{Actor, BotId, Value};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError};
use serde_json::json;
use tracing::info;

use crate::blob_bridge::{PullBlobRequest, PushBlobRequest, pull_blob, push_blob};
use crate::contract::{
    CONTROL_KILL, CONTROL_PROCS, CONTROL_STATUS, Result, SandboxReport, TOOL_DELETE_SKILL,
    TOOL_EXEC, TOOL_INSTALL_SKILL, TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB,
    WORKSPACE_CONTROL_NAMESPACE, WorkspaceConfig, WorkspaceError, WorkspaceKillReport,
    WorkspaceKillRequest, WorkspaceLimits, WorkspaceMountStatus, WorkspaceProcsReport,
    WorkspaceProcsRequest, WorkspaceStatusReport,
};
use crate::path::WorkspaceDir;
use crate::platform::probe_sandbox;
use crate::proc_manager::{ExecRequest, ProcRequest, ProcessManager, ProcessManagerConfig};
use crate::skill_sync::SkillSyncer;
use crate::skill_tools::{
    DeleteSkillRequest, InstallSkillRequest, delete_skill, install_skill,
    skill_write_capability_specs,
};

struct MountedWorkspace {
    group: String,
    claim: String,
    dir: Arc<WorkspaceDir>,
    procs: ProcessManager,
}

/// Top-level workspace extension runtime managing one or more confined mounts and implementing
/// [`sdk::ExtensionHandler`] for `WS /v1/extension`.
pub struct WorkspaceManager {
    mounts: BTreeMap<String, Arc<MountedWorkspace>>,
    sandbox: SandboxReport,
    spool_dir: PathBuf,
    skills_dir: Option<PathBuf>,
    skill_sync: Option<Arc<SkillSyncer>>,
    allow_skill_write: bool,
    reap_on_bot_close: bool,
    limits: WorkspaceLimits,
}

impl std::fmt::Debug for WorkspaceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mount_names: Vec<&str> = self.mounts.keys().map(String::as_str).collect();
        f.debug_struct("WorkspaceManager")
            .field("mounts", &mount_names)
            .field("sandbox", &self.sandbox)
            .field("spool_dir", &self.spool_dir)
            .field("skills_dir", &self.skills_dir)
            .field("allow_skill_write", &self.allow_skill_write)
            .field("reap_on_bot_close", &self.reap_on_bot_close)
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

        let sandbox = probe_sandbox(config.sandbox_mode, config.self_exe.is_some())?;
        std::fs::create_dir_all(&config.spool_dir)?;
        let skills_dir = resolve_canonical_skills_dir(config.skills_dir)?;
        let skill_sync = match (skills_dir.as_deref(), config.omachine) {
            (Some(dir), Some(client)) => Some(SkillSyncer::start(dir, client)?),
            _ => None,
        };

        let mut mounts = BTreeMap::new();
        for mount in config.mounts {
            if mounts.contains_key(&mount.group) {
                return Err(WorkspaceError::InvalidArgument(format!(
                    "duplicate workspace mount group '{}'",
                    mount.group
                )));
            }
            let dir = Arc::new(WorkspaceDir::open(&mount.root)?);
            let claim = mount.claim.unwrap_or_else(|| {
                let skill_note = if config.allow_skill_write {
                    " & skill authoring"
                } else {
                    ""
                };
                format!(
                    "Workspace '{}' ({}/{}): exec/proc shell execution, pull_blob/push_blob file transfer{skill_note}",
                    mount.group, sandbox.os, sandbox.arch
                )
            });
            let procs = ProcessManager::new(ProcessManagerConfig {
                group: mount.group.clone(),
                workspace_dir: Arc::clone(&dir),
                spool_dir: config.spool_dir.clone(),
                skills_dir: skills_dir.clone(),
                child_env: config.child_env.clone(),
                sandbox_mode: config.sandbox_mode,
                self_exe: config.self_exe.clone(),
                limits: config.limits.clone(),
            });
            mounts.insert(
                mount.group.clone(),
                Arc::new(MountedWorkspace {
                    group: mount.group,
                    claim,
                    dir,
                    procs,
                }),
            );
        }

        Ok(Self {
            mounts,
            sandbox,
            spool_dir: config.spool_dir,
            skills_dir,
            skill_sync,
            allow_skill_write: config.allow_skill_write,
            reap_on_bot_close: config.reap_on_bot_close,
            limits: config.limits,
        })
    }

    /// Returns the startup OS sandbox probe report.
    #[inline]
    #[must_use]
    pub const fn sandbox_report(&self) -> &SandboxReport {
        &self.sandbox
    }

    /// Returns the active [`SkillSyncer`] handle when cloud skill syncing is enabled.
    #[inline]
    #[must_use]
    pub const fn skill_sync(&self) -> Option<&Arc<SkillSyncer>> {
        self.skill_sync.as_ref()
    }

    /// Builds the [`CapabilityGroup`] definitions registered on `WS /v1/extension`.
    #[must_use]
    pub fn capability_groups(&self) -> Vec<CapabilityGroup> {
        self.mounts
            .values()
            .map(|mount| {
                build_capability_group(
                    mount,
                    &self.sandbox,
                    self.skills_dir.as_deref(),
                    self.allow_skill_write,
                )
            })
            .collect()
    }

    /// Returns live status across all mounted workspaces (backs Control Plane `"workspace.status"`).
    #[must_use]
    pub fn workspace_status(&self) -> WorkspaceStatusReport {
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
            });
        }

        let sync_snap = self.skill_sync.as_ref().map(|s| s.snapshot());
        WorkspaceStatusReport {
            sandbox: self.sandbox.clone(),
            spool_dir: self.spool_dir.display().to_string(),
            skills_dir: self.skills_dir.as_ref().map(|p| p.display().to_string()),
            synced_root_sha256: sync_snap.as_ref().and_then(|s| s.root_sha256.clone()),
            synced_skills: sync_snap.as_ref().map_or(0, |s| s.synced_skills),
            allow_skill_write: self.allow_skill_write,
            last_skill_sync_error: sync_snap.and_then(|s| s.last_error),
            mounts: mount_statuses,
            running_procs: total_running,
            exited_procs: total_exited,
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
            procs.extend(mount.procs.list_procs(req.bot_id.as_ref()));
        }
        WorkspaceProcsReport { procs }
    }

    /// Kills matching running processes across mounts (backs Control Plane `"workspace.kill"`).
    pub async fn workspace_kill(&self, req: &WorkspaceKillRequest) -> Result<WorkspaceKillReport> {
        if !req.all && req.proc_id.is_none() && req.bot_id.is_none() {
            return Err(WorkspaceError::InvalidArgument(
                "workspace.kill requires 'proc_id', 'bot_id', or 'all: true'".to_owned(),
            ));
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

    async fn invoke_skill_capability(
        &self,
        mount: &MountedWorkspace,
        name: &str,
        args: Value,
        ctx: &ExtensionCallContext,
    ) -> std::result::Result<Vec<Part>, ExtensionHandlerError> {
        if !self.allow_skill_write {
            return Err(ExtensionHandlerError::unauthorized(format!(
                "{name} is disabled on this workspace node (allow_skill_write = false)"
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
                Ok(vec![Part::text(serialize_json(&res)?)])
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
                Ok(vec![Part::text(serialize_json(&res)?)])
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

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<Vec<Part>, ExtensionHandlerError> {
        let mount = self
            .resolve_mount(group)
            .map_err(|err| map_handler_err(&err))?;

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
                Ok(vec![Part::text(serialize_json(&res)?)])
            }
            TOOL_PROC => {
                let req: ProcRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!("invalid proc args: {err}"))
                })?;
                if req.id.as_deref().map(str::trim).is_none_or(str::is_empty) {
                    let list = mount.procs.list_procs(None);
                    return Ok(vec![Part::text(serialize_json(&json!({ "procs": list }))?)]);
                }
                let res = mount
                    .procs
                    .proc(req, ctx.cancel())
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(vec![Part::text(serialize_json(&res)?)])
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
                    self.limits.max_blob_transfer_bytes,
                    ctx.cancel(),
                )
                .await
                .map_err(|err| map_handler_err(&err))?;
                Ok(vec![Part::text(serialize_json(&res)?)])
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
                    self.limits.max_blob_transfer_bytes,
                    ctx.cancel(),
                )
                .await
                .map_err(|err| map_handler_err(&err))?;
                let mut parts = vec![Part::text(serialize_json(&out.response)?)];
                if let Some(attachment) = out.attachment {
                    parts.push(attachment);
                }
                Ok(parts)
            }
            TOOL_INSTALL_SKILL | TOOL_DELETE_SKILL => {
                self.invoke_skill_capability(mount, name, args, &ctx).await
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown workspace capability '{group}.{other}'"
            ))),
        }
    }

    async fn on_observe(&self, event: ObserveEvent) {
        match event {
            ObserveEvent::BotStatusChanged {
                bot_id,
                status: BotStatus::Closed,
                ..
            } if self.reap_on_bot_close => {
                let killed = self.reap_bot_procs(&bot_id).await;
                if !killed.is_empty() {
                    info!(
                        bot_id = %bot_id,
                        killed = ?killed,
                        "reaped workspace processes owned by closed bot"
                    );
                }
            }
            ObserveEvent::SkillsChanged { root_sha256 } => {
                if let Some(syncer) = &self.skill_sync {
                    syncer.request_sync(Some(&root_sha256));
                }
            }
            _ => {}
        }
    }

    async fn on_observe_lagged(&self, channel: ObserveChannel, skipped: u64) {
        if channel == ObserveChannel::Fact
            && let Some(syncer) = &self.skill_sync
        {
            info!(
                skipped,
                "observe fact channel lagged; triggering OMS skill catalog reconcile"
            );
            syncer.request_sync(None);
        }
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if namespace != WORKSPACE_CONTROL_NAMESPACE {
            return Err(ExtensionHandlerError::not_found(format!(
                "unhandled control namespace '{namespace}'"
            )));
        }

        match action {
            CONTROL_STATUS => serde_json::to_value(self.workspace_status())
                .map_err(|err| ExtensionHandlerError::internal(err.to_string())),
            CONTROL_PROCS => {
                let req: WorkspaceProcsRequest =
                    serde_json::from_value(payload).unwrap_or_default();
                serde_json::to_value(self.workspace_procs(&req))
                    .map_err(|err| ExtensionHandlerError::internal(err.to_string()))
            }
            CONTROL_KILL => {
                let req: WorkspaceKillRequest = serde_json::from_value(payload).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid workspace.kill payload: {err}"
                    ))
                })?;
                let report = self
                    .workspace_kill(&req)
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                serde_json::to_value(report)
                    .map_err(|err| ExtensionHandlerError::internal(err.to_string()))
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown control action '{namespace}.{other}'"
            ))),
        }
    }
}

fn resolve_canonical_skills_dir(raw: Option<PathBuf>) -> Result<Option<PathBuf>> {
    let Some(dir) = raw else {
        return Ok(None);
    };
    std::fs::create_dir_all(&dir)?;
    let canonical = dir.canonicalize()?;
    if !canonical.is_dir() {
        return Err(WorkspaceError::InvalidArgument(format!(
            "skills_dir '{}' is not a directory",
            canonical.display()
        )));
    }
    Ok(Some(canonical))
}

fn build_capability_group(
    mount: &MountedWorkspace,
    sandbox: &SandboxReport,
    skills_dir: Option<&Path>,
    allow_skill_write: bool,
) -> CapabilityGroup {
    let mut instructions = format!(
        "Workspace root: {} ({}/{}).\n\
         - Use `{TOOL_EXEC}` for shell commands. Fast commands return immediately; long-running commands auto-transition to background after `yield_ms` returning `proc_id`. Pass `background: true` for servers/daemons or `interactive: true` if you plan to send stdin.\n\
         - Use `{TOOL_PROC}` without `id` to list processes (each showing `owner`), or with `id` to read incremental output (`wait_ms` returns immediately if unread output is buffered, otherwise waits cleanly for new output/exit), write `input` (+ optional `eof`), or stop with `kill: true`.\n\
         - Use `{TOOL_PULL_BLOB}` to materialize a `BlobId` onto disk before processing it with scripts, and `{TOOL_PUSH_BLOB}` to upload generated charts/files back into `BlobStore`.",
        mount.dir.canonical_root().display(),
        sandbox.os,
        sandbox.arch
    );
    if skills_dir.is_some() {
        instructions.push_str(
            "\n- Synced OMS skills are mounted read-only at `$OMACHINE_SKILLS_DIR/<skill-name>/`; execute bundled scripts directly via `$OMACHINE_SKILLS_DIR/<skill-name>/...`.",
        );
    }
    if allow_skill_write {
        let _ = write!(
            instructions,
            "\n- Use `{TOOL_INSTALL_SKILL}` to publish or update a cloud skill directly from a workspace directory (with `SKILL.md`) or single markdown file, and `{TOOL_DELETE_SKILL}` to delete a cloud skill by name."
        );
    }

    let mut entries = vec![
            CapabilitySpec {
                name: TOOL_EXEC.to_owned(),
                description: "Execute a shell command inside the workspace; returns immediately on exit or transitions to a managed background process after yield_ms.".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["cmd"],
                    "properties": {
                        "cmd": { "type": "string", "description": "Shell command to execute" },
                        "cwd": { "type": "string", "description": "Optional workspace-relative working directory" },
                        "yield_ms": { "type": "integer", "minimum": 0, "description": "Max milliseconds to wait synchronously before handing off to background (default 20000)" },
                        "background": { "type": "boolean", "description": "Start immediately in background and return proc_id" },
                        "interactive": { "type": "boolean", "description": "Keep stdin pipe open for subsequent proc(input=...) writes" }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            CapabilitySpec {
                name: TOOL_PROC.to_owned(),
                description: "List, read incremental output from, send stdin to, or kill managed workspace processes.".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Target proc_id (omit to list all processes)" },
                        "input": { "type": "string", "description": "Text written to stdin when interactive/background" },
                        "eof": { "type": "boolean", "description": "Close stdin after writing input" },
                        "wait_ms": { "type": "integer", "minimum": 0, "description": "Wait up to wait_ms for fresh output or process exit" },
                        "kill": { "type": "boolean", "description": "Terminate the entire process tree" }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            CapabilitySpec {
                name: TOOL_PULL_BLOB.to_owned(),
                description: "Download a BlobStore asset into a workspace-relative file path.".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["blob_id", "path"],
                    "properties": {
                        "blob_id": { "type": "string", "description": "Source BlobId in BlobStore" },
                        "path": { "type": "string", "description": "Workspace-relative destination path" },
                        "overwrite": { "type": "boolean", "description": "Replace destination if it already exists (default false)" }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            CapabilitySpec {
                name: TOOL_PUSH_BLOB.to_owned(),
                description: "Upload a regular file from the workspace into BlobStore (images attach as Part::Blob by default).".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative source file path" },
                        "mime": { "type": "string", "description": "Optional explicit MIME type" },
                        "name": { "type": "string", "description": "Optional filename metadata" },
                        "attach": { "type": "boolean", "description": "Attach multimodal Part::Blob in result (default true for image/*)" }
                    }
                }),
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
    ];
    if allow_skill_write {
        entries.extend(skill_write_capability_specs());
    }

    CapabilityGroup {
        name: mount.group.clone(),
        exposure: CapabilityExposure::Bot,
        claim: Some(mount.claim.clone()),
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
