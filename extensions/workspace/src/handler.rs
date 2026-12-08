// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-mount [`WorkspaceManager`] implementing [`sdk::ExtensionHandler`] across Capability
//! Upcalls (`exec`, `proc`, `pull_blob`, `push_blob`), Signal Upcalls (`BotStatus::Closed`
//! process reaping & `SkillsChanged` sync), and Control Upcalls (`workspace.*`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use proto::capability::{AgentExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy};
use proto::event::Part;
use proto::permissions::is_valid_control_namespace;
use proto::signal::{Signal, SignalChannel};
use proto::store::BotStatus;
use proto::{Actor, BotId, CapabilityOutput, ControlActionSpec, ControlServiceSpec, Value};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError, ExtensionSignalContext};
use serde_json::json;
use tracing::info;

use crate::blob_bridge::{PullBlobRequest, PushBlobRequest, pull_blob, push_blob};
use crate::contract::{
    CONTROL_KILL, CONTROL_PROCS, CONTROL_STATUS, DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
    MirrorProfile, ProcessState, ProcessSummary, Result, SandboxLevel, SandboxReport,
    TOOL_DELETE_SKILL, TOOL_EXEC, TOOL_INSTALL_SKILL, TOOL_PROC, TOOL_PULL_BLOB, TOOL_PUSH_BLOB,
    WorkspaceConfig, WorkspaceError, WorkspaceKillReport, WorkspaceKillRequest, WorkspaceLimits,
    WorkspaceMountStatus, WorkspaceProcsReport, WorkspaceProcsRequest, WorkspaceStatusReport,
};
use crate::env::OMACHINE_SKILLS_DIR;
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
    claim: String,
    dir: Arc<WorkspaceDir>,
    probe: WorkspaceProbe,
    procs: ProcessManager,
}

/// Top-level workspace extension runtime managing one or more confined mounts and implementing
/// [`sdk::ExtensionHandler`] for `WS /v1/extension`.
pub struct WorkspaceManager {
    mounts: BTreeMap<String, Arc<MountedWorkspace>>,
    sandbox: SandboxReport,
    mirror_profile: MirrorProfile,
    spool_dir: PathBuf,
    skills_dir: Option<PathBuf>,
    skill_sync: Option<Arc<SkillSyncer>>,
    allow_skill_write: bool,
    reap_on_bot_close: bool,
    control_namespace: Option<String>,
    limits: WorkspaceLimits,
}

impl std::fmt::Debug for WorkspaceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mount_names: Vec<&str> = self.mounts.keys().map(String::as_str).collect();
        f.debug_struct("WorkspaceManager")
            .field("mounts", &mount_names)
            .field("sandbox", &self.sandbox)
            .field("mirror_profile", &self.mirror_profile)
            .field("spool_dir", &self.spool_dir)
            .field("skills_dir", &self.skills_dir)
            .field("allow_skill_write", &self.allow_skill_write)
            .field("reap_on_bot_close", &self.reap_on_bot_close)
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
        let control_namespace = config
            .control_namespace
            .map(|raw| {
                let trimmed = raw.trim();
                if !is_valid_control_namespace(trimmed) {
                    return Err(WorkspaceError::InvalidArgument(format!(
                        "invalid control namespace '{raw}' (must be valid kebab-case and not reserved by the kernel)"
                    )));
                }
                Ok(trimmed.to_owned())
            })
            .transpose()?;

        let sandbox = probe_sandbox(config.sandbox_mode, config.self_exe.is_some())?;
        let spool_dir = resolve_canonical_dir(&config.spool_dir, "spool_dir")?;
        let skills_dir = config
            .skills_dir
            .as_deref()
            .map(|dir| resolve_canonical_dir(dir, "skills_dir"))
            .transpose()?;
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
            let probe = probe_workspace(dir.canonical_root(), &config.child_env);
            let claim = mount.claim.unwrap_or_else(|| {
                render_default_claim(&probe, &sandbox, config.allow_skill_write)
            });
            let procs = ProcessManager::new(ProcessManagerConfig {
                group: mount.group.clone(),
                workspace_dir: Arc::clone(&dir),
                spool_dir: spool_dir.clone(),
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
                    probe,
                    procs,
                }),
            );
        }

        Ok(Self {
            mounts,
            sandbox,
            mirror_profile: config.mirror_profile,
            spool_dir,
            skills_dir,
            skill_sync,
            allow_skill_write: config.allow_skill_write,
            reap_on_bot_close: config.reap_on_bot_close,
            control_namespace,
            limits: config.limits,
        })
    }

    /// Returns the startup OS sandbox probe report.
    #[inline]
    #[must_use]
    pub const fn sandbox_report(&self) -> &SandboxReport {
        &self.sandbox
    }

    /// Returns the configured Control Plane namespace (`None` for capability-only nodes).
    #[inline]
    #[must_use]
    pub fn control_namespace(&self) -> Option<&str> {
        self.control_namespace.as_deref()
    }

    /// Builds the self-described [`ControlServiceSpec`]s registered on `WS /v1/extension`.
    #[must_use]
    pub fn control_services(&self) -> Vec<ControlServiceSpec> {
        let Some(ns) = self.control_namespace.as_deref() else {
            return Vec::new();
        };
        vec![
            ControlServiceSpec::new(ns)
                .with_interface("workspace")
                .with_description("Workspace execution sandbox, mounts, and background processes")
                .with_actions(vec![
                    ControlActionSpec::new(
                        CONTROL_STATUS,
                        "Inspect mounted workspaces and sandbox status",
                    ),
                    ControlActionSpec::new(
                        CONTROL_PROCS,
                        "List active and recently exited workspace processes",
                    ),
                    ControlActionSpec::new(
                        CONTROL_KILL,
                        "Terminate one or more background workspace processes",
                    ),
                ]),
        ]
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
                    self.mirror_profile,
                    self.skills_dir.as_deref(),
                    self.allow_skill_write,
                    &self.limits,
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
            mirror_profile: self.mirror_profile,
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

    async fn invoke_skill_capability(
        &self,
        mount: &MountedWorkspace,
        name: &str,
        args: Value,
        ctx: &ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        if !self.allow_skill_write {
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
                    self.limits.max_blob_transfer_bytes,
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
                    self.limits.max_blob_transfer_bytes,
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
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if self.control_namespace.as_deref() != Some(namespace) {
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
                        "invalid {namespace}.{CONTROL_KILL} payload: {err}"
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

    CapabilityGroup {
        name: mount.group.clone(),
        exposure: AgentExposure::Bot,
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
