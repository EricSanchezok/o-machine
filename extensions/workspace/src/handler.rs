// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-mount [`WorkspaceManager`] implementing [`sdk::ExtensionHandler`] across Capability
//! Upcalls (`exec`, `proc`, `pull_blob`, `push_blob`) and Control Upcalls (`workspace.*`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use proto::Value;
use proto::capability::{CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::Part;
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError};
use serde::Deserialize;
use serde_json::json;

use crate::blob_bridge::{PullBlobRequest, PushBlobRequest, pull_blob, push_blob};
use crate::contract::{
    CTRL_KILL, CTRL_PROCS, CTRL_STATUS, Result, SandboxReport, TOOL_EXEC, TOOL_PROC,
    TOOL_PULL_BLOB, TOOL_PUSH_BLOB, WORKSPACE_CONTROL_NAMESPACE, WorkspaceConfig, WorkspaceError,
    WorkspaceKillReport, WorkspaceLimits, WorkspaceMountStatus, WorkspaceProcsReport,
    WorkspaceStatusReport,
};
use crate::path::WorkspaceDir;
use crate::platform::probe_sandbox;
use crate::proc_manager::{ExecRequest, ProcRequest, ProcessManager};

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
    limits: WorkspaceLimits,
}

impl std::fmt::Debug for WorkspaceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mount_names: Vec<&str> = self.mounts.keys().map(String::as_str).collect();
        f.debug_struct("WorkspaceManager")
            .field("mounts", &mount_names)
            .field("sandbox", &self.sandbox)
            .field("spool_dir", &self.spool_dir)
            .finish_non_exhaustive()
    }
}

impl WorkspaceManager {
    /// Initializes every configured workspace mount, probes the OS sandbox posture (failing fast
    /// if `SandboxMode::Strict` cannot be satisfied), and constructs a [`WorkspaceManager`].
    pub fn new(config: WorkspaceConfig) -> Result<Self> {
        if config.mounts.is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "WorkspaceConfig requires at least one mounted workspace".to_owned(),
            ));
        }

        let sandbox = probe_sandbox(config.sandbox_mode, config.self_exe.is_some())?;
        std::fs::create_dir_all(&config.spool_dir)?;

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
                format!(
                    "Workspace '{}' ({}/{}): exec/proc shell execution & pull_blob/push_blob file transfer",
                    mount.group, sandbox.os, sandbox.arch
                )
            });
            let procs = ProcessManager::new(
                mount.group.clone(),
                Arc::clone(&dir),
                config.spool_dir.clone(),
                config.child_env.clone(),
                config.sandbox_mode,
                config.self_exe.clone(),
                config.limits.clone(),
            );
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
            limits: config.limits,
        })
    }

    /// Returns the startup OS sandbox probe report.
    #[inline]
    #[must_use]
    pub const fn sandbox_report(&self) -> &SandboxReport {
        &self.sandbox
    }

    /// Builds the [`CapabilityGroup`] definitions registered on `WS /v1/extension`.
    #[must_use]
    pub fn capability_groups(&self) -> Vec<CapabilityGroup> {
        self.mounts
            .values()
            .map(|mount| build_capability_group(mount, &self.sandbox))
            .collect()
    }

    /// Returns live status across all mounted workspaces (backs Control Plane `"workspace.status"`).
    #[must_use]
    pub fn status_report(&self) -> WorkspaceStatusReport {
        let mut mount_statuses = Vec::with_capacity(self.mounts.len());
        let mut total_running = 0_usize;
        let mut total_exited = 0_usize;

        for mount in self.mounts.values() {
            let (running, exited) = mount.procs.counts();
            total_running += running;
            total_exited += exited;
            mount_statuses.push(WorkspaceMountStatus {
                group: mount.group.clone(),
                root: mount.dir.canonical_root().display().to_string(),
                running_procs: running,
                exited_procs: exited,
            });
        }

        WorkspaceStatusReport {
            sandbox: self.sandbox.clone(),
            spool_dir: self.spool_dir.display().to_string(),
            mounts: mount_statuses,
            running_procs: total_running,
            exited_procs: total_exited,
        }
    }

    /// Lists active and retained processes across all mounts or one specific `group`.
    #[must_use]
    pub fn procs_report(&self, group_filter: Option<&str>) -> WorkspaceProcsReport {
        let mut procs = Vec::new();
        for (group, mount) in &self.mounts {
            if group_filter.is_some_and(|want| want != group) {
                continue;
            }
            procs.extend(mount.procs.list_procs());
        }
        WorkspaceProcsReport { procs }
    }

    /// Kills a single process or all running processes across mounts (`"workspace.kill"`).
    pub async fn kill_control(
        &self,
        group_filter: Option<&str>,
        proc_id: Option<&str>,
        all: bool,
    ) -> Result<WorkspaceKillReport> {
        if !all && proc_id.is_none() {
            return Err(WorkspaceError::InvalidArgument(
                "workspace.kill requires either 'proc_id' or 'all: true'".to_owned(),
            ));
        }

        let mut killed = Vec::new();
        for (group, mount) in &self.mounts {
            if group_filter.is_some_and(|want| want != group) {
                continue;
            }
            if all {
                killed.extend(mount.procs.kill_all_running().await);
            } else if let Some(id) = proc_id
                && mount.procs.kill_proc(id).await
            {
                killed.push(id.to_owned());
            }
        }
        Ok(WorkspaceKillReport { killed })
    }

    /// Gracefully terminates all running processes and cleans up private spool files.
    pub async fn shutdown(&self) {
        for mount in self.mounts.values() {
            mount.procs.shutdown().await;
        }
    }

    fn resolve_mount(&self, group: &str) -> Result<&Arc<MountedWorkspace>> {
        self.mounts
            .get(group)
            .ok_or_else(|| WorkspaceError::NotFound(format!("unknown workspace group '{group}'")))
    }
}

#[async_trait]
impl ExtensionHandler for WorkspaceManager {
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
                let res = mount
                    .procs
                    .exec(req, ctx.cancel(), Some(&ctx))
                    .await
                    .map_err(|err| map_handler_err(&err))?;
                Ok(vec![Part::text(serialize_json(&res)?)])
            }
            TOOL_PROC => {
                let req: ProcRequest = serde_json::from_value(args).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!("invalid proc args: {err}"))
                })?;
                if req.id.as_deref().map(str::trim).is_none_or(str::is_empty) {
                    let list = mount.procs.list_procs();
                    return Ok(vec![Part::text(serialize_json(&json!({ "procs": list }))?)]);
                }
                let res = mount
                    .procs
                    .inspect_or_control(req, ctx.cancel())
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
                push_blob(
                    Arc::clone(&mount.dir),
                    ctx.omachine(),
                    req,
                    self.limits.max_blob_transfer_bytes,
                )
                .await
                .map_err(|err| map_handler_err(&err))
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown workspace capability '{group}.{other}'"
            ))),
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
            CTRL_STATUS => serde_json::to_value(self.status_report())
                .map_err(|err| ExtensionHandlerError::internal(err.to_string())),
            CTRL_PROCS => {
                #[derive(Default, Deserialize)]
                struct ProcsFilter {
                    #[serde(default)]
                    group: Option<String>,
                }
                let filter: ProcsFilter = serde_json::from_value(payload).unwrap_or_default();
                serde_json::to_value(self.procs_report(filter.group.as_deref()))
                    .map_err(|err| ExtensionHandlerError::internal(err.to_string()))
            }
            CTRL_KILL => {
                #[derive(Default, Deserialize)]
                struct KillReq {
                    #[serde(default)]
                    group: Option<String>,
                    #[serde(default)]
                    proc_id: Option<String>,
                    #[serde(default)]
                    all: bool,
                }
                let req: KillReq = serde_json::from_value(payload).map_err(|err| {
                    ExtensionHandlerError::invalid_argument(format!(
                        "invalid workspace.kill payload: {err}"
                    ))
                })?;
                let report = self
                    .kill_control(req.group.as_deref(), req.proc_id.as_deref(), req.all)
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

fn build_capability_group(mount: &MountedWorkspace, sandbox: &SandboxReport) -> CapabilityGroup {
    let instructions = format!(
        "Workspace root: {} ({}/{}).\n\
         - Use `{TOOL_EXEC}` for shell commands. Fast commands return immediately; long-running commands auto-transition to background after `yield_ms` returning `proc_id`. Pass `background: true` for servers/daemons or `interactive: true` if you plan to send stdin.\n\
         - Use `{TOOL_PROC}` without `id` to list processes, or with `id` to read incremental output (`wait_ms` waits cleanly for new output/exit), write `input` (+ optional `eof`), or stop with `kill: true`.\n\
         - Use `{TOOL_PULL_BLOB}` to materialize a `BlobId` onto disk before processing it with scripts, and `{TOOL_PUSH_BLOB}` to upload generated charts/files back into `BlobStore`.",
        mount.dir.canonical_root().display(),
        sandbox.os,
        sandbox.arch
    );

    CapabilityGroup {
        name: mount.group.clone(),
        exposure: CapabilityExposure::Bot,
        claim: Some(mount.claim.clone()),
        instructions: Some(instructions),
        entries: vec![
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
        ],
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
