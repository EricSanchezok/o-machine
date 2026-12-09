// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone workspace execution extension daemon (`oms-ext-workspace`).
//!
//! Supports two seamless launch modes over the single-track `ExtensionPlane` (`WS /v1/extension`):
//! 1. **Cloud Linux Sidecar / Standalone Node**: `oms-ext-workspace serve --endpoint ... --token ... --source cloud --workdir /workspace` (or `OMACHINE_WORKSPACE_*` env vars, plus multi-mount `--mount <group>=<dir>`).
//! 2. **`oms` `ExtensionHost` Supervised Mode**: launched with no args and host-injected `OMACHINE_EXT_*` env vars (`extension.toml`).
//!
//! Also hosts the hidden zero-`unsafe` Linux self-reexec helper (`_exec-child`).

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::parser::ValueSource;
use clap::{Args, CommandFactory as _, FromArgMatches as _, Parser, Subcommand, ValueEnum};
use om_ext_workspace::env::{
    OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_WORKSPACE_ALLOW_SKILL_WRITE, OMACHINE_WORKSPACE_CLAIM,
    OMACHINE_WORKSPACE_CONTROL_NAMESPACE, OMACHINE_WORKSPACE_DIR, OMACHINE_WORKSPACE_ENDPOINT,
    OMACHINE_WORKSPACE_GROUP, OMACHINE_WORKSPACE_MIRROR, OMACHINE_WORKSPACE_MOUNTS,
    OMACHINE_WORKSPACE_PASS_ENV, OMACHINE_WORKSPACE_SANDBOX, OMACHINE_WORKSPACE_SKILLS_DIR,
    OMACHINE_WORKSPACE_SOURCE_ID, OMACHINE_WORKSPACE_SPOOL_DIR, OMACHINE_WORKSPACE_TOKEN,
    OMACHINE_WORKSPACE_TOKEN_FILE, capture_sanitized_child_env, current_exe_path,
    default_skills_dir, default_spool_dir, has_supervised_env, init_daemon_tracing,
    try_load_supervised_env,
};
use om_ext_workspace::{
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, DEFAULT_WORKSPACE_GROUP, MirrorMode, Result, SandboxMode,
    WorkspaceConfig, WorkspaceError, WorkspaceLimits, WorkspaceManager, WorkspaceMount,
    apply_mirror_defaults, resolve_mirror_profile,
};
use proto::SourceId;
use proto::event::Source;
use proto::signal::{SignalFilter, SignalTopic};
use proto::wire::ExtensionRegistration;
use sdk::daemon::run_extension_daemon;
use sdk::{ClientConfig, ExtensionClient, ExtensionClientConfig, OMachineClient};
use tracing::{error, info};
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(
    name = "oms-ext-workspace",
    version,
    about = "O-Machine workspace execution extension & Cloud Linux Sidecar daemon"
)]
struct DaemonCli {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Connect to an O-Machine server over Extension Plane and serve workspace tools.
    Serve(Box<ServeArgs>),
    /// Internal zero-unsafe Linux confinement entrypoint invoked via self-reexec.
    #[command(name = "_exec-child", hide = true)]
    ExecChild(ExecChildArgs),
}

#[derive(Debug, Args)]
struct ExecChildArgs {
    #[arg(long)]
    plan_json: String,
}

#[derive(Debug, Default, Clone, Copy, ValueEnum)]
enum SandboxArg {
    #[default]
    Auto,
    Strict,
    None,
}

impl From<SandboxArg> for SandboxMode {
    fn from(value: SandboxArg) -> Self {
        match value {
            SandboxArg::Auto => Self::Auto,
            SandboxArg::Strict => Self::Strict,
            SandboxArg::None => Self::None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, ValueEnum)]
enum MirrorArg {
    #[default]
    Auto,
    Global,
    Cn,
}

impl From<MirrorArg> for MirrorMode {
    fn from(value: MirrorArg) -> Self {
        match value {
            MirrorArg::Auto => Self::Auto,
            MirrorArg::Global => Self::Global,
            MirrorArg::Cn => Self::Cn,
        }
    }
}

#[derive(Args)]
struct ServeArgs {
    /// O-Machine HTTP(S) endpoint URL(s), repeatable or comma-separated for failover.
    #[arg(
        long = "endpoint",
        value_delimiter = ',',
        env = OMACHINE_WORKSPACE_ENDPOINT
    )]
    endpoints: Vec<String>,
    /// Authenticated bearer token with Extension Plane access (`planes.extension = true`).
    #[arg(
        long,
        env = OMACHINE_WORKSPACE_TOKEN,
        hide_env_values = true,
        conflicts_with = "token_file"
    )]
    token: Option<String>,
    /// Path to a non-world-readable file containing the bearer token (Docker/K8s/systemd secrets).
    #[arg(
        long,
        env = OMACHINE_WORKSPACE_TOKEN_FILE,
        conflicts_with = "token"
    )]
    token_file: Option<PathBuf>,
    /// Explicitly allow non-loopback plaintext `http://`/`ws://` (e.g. internal Docker bridge `http://oms:8080`).
    #[arg(long, env = OMACHINE_ALLOW_INSECURE_HTTP)]
    allow_insecure_http: bool,
    /// Authoritative `SourceId` bound to `--token` (canonical `<kind>:<slug>`, e.g. `node:cloud` or `node:py`).
    #[arg(long, env = OMACHINE_WORKSPACE_SOURCE_ID)]
    source: Option<String>,
    /// Primary confined workspace directory (registered under `--group`).
    #[arg(long, env = OMACHINE_WORKSPACE_DIR)]
    workdir: Option<PathBuf>,
    /// Additional or explicit `<group>=<dir>` workspace mounts (repeatable or comma-separated).
    #[arg(long = "mount", value_delimiter = ',', env = OMACHINE_WORKSPACE_MOUNTS)]
    mounts: Vec<String>,
    /// Capability group name for `--workdir` (default `ws`).
    #[arg(long, env = OMACHINE_WORKSPACE_GROUP, default_value = DEFAULT_WORKSPACE_GROUP)]
    group: String,
    /// Optional Foreground Zone 0B capability claim for `--workdir`.
    #[arg(long, env = OMACHINE_WORKSPACE_CLAIM)]
    claim: Option<String>,
    /// Private temporary directory for process log spools (never inside user workdirs).
    #[arg(long, env = OMACHINE_WORKSPACE_SPOOL_DIR)]
    spool_dir: Option<PathBuf>,
    /// Read-only directory where OMS cloud skills are synced and exposed as `$OMACHINE_SKILLS_DIR`.
    #[arg(long, env = OMACHINE_WORKSPACE_SKILLS_DIR)]
    skills_dir: Option<PathBuf>,
    /// Expose `install_skill` and `delete_skill` workspace tools (default `true`; pass
    /// `--allow-skill-write=false` on read-only workspace sidecars whose permissions omit `skills`).
    #[arg(
        long,
        env = OMACHINE_WORKSPACE_ALLOW_SKILL_WRITE,
        num_args = 0..=1,
        default_missing_value = "true"
    )]
    allow_skill_write: Option<bool>,
    /// OS sandbox mode (`auto`, `strict`, `none`).
    #[arg(long, value_enum, env = OMACHINE_WORKSPACE_SANDBOX, default_value_t = SandboxArg::Auto)]
    sandbox: SandboxArg,
    /// Package-registry mirror selection policy (`auto`, `global`, `cn`).
    #[arg(long, value_enum, env = OMACHINE_WORKSPACE_MIRROR, default_value_t = MirrorArg::Auto)]
    mirror_mode: MirrorArg,
    /// Additional non-secret env var names forwarded to child commands (repeatable or comma-separated).
    #[arg(long = "pass-env", value_delimiter = ',', env = OMACHINE_WORKSPACE_PASS_ENV)]
    pass_env: Vec<String>,
    /// Explicit Control Plane namespace override (must equal `<id>` or start with `<id>-` for
    /// `ext:<id>` tokens; when omitted, derives `<id>` from `ext:<id>` or `"workspace"`).
    #[arg(long, env = OMACHINE_WORKSPACE_CONTROL_NAMESPACE)]
    control_namespace: Option<String>,
    /// Disable Control Plane registration (capability-only sidecar without `UpcallKind::Control`).
    #[arg(long, default_value_t = false, conflicts_with = "control_namespace")]
    no_control_namespace: bool,
    /// Automatically reap running processes owned by a `Bot` when it is archived via `close`
    /// (`BotStatus::Closed`; never kills processes when a `Bot` merely finishes and becomes `Idle`).
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    reap_on_bot_close: bool,
    /// Maximum concurrent in-flight Upcalls handled by `ExtensionClient` (default `128`).
    #[arg(long, default_value_t = 128)]
    max_upcall_concurrency: usize,
    /// Optional cap on concurrent running processes per workspace (`0` = unlimited).
    #[arg(long, default_value_t = 0)]
    max_concurrent_procs: usize,
    /// Optional maximum process lifetime in seconds (`None` = unlimited).
    #[arg(long)]
    max_proc_lifetime_secs: Option<u64>,
    /// Default synchronous `exec` wait window in milliseconds (`20_000` default).
    #[arg(long, default_value_t = om_ext_workspace::DEFAULT_YIELD_MS)]
    default_yield_ms: u64,
}

impl fmt::Debug for ServeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeArgs")
            .field("endpoints", &self.endpoints)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("token_file", &self.token_file)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("source", &self.source)
            .field("workdir", &self.workdir)
            .field("mounts", &self.mounts)
            .field("group", &self.group)
            .field("sandbox", &self.sandbox)
            .field("mirror_mode", &self.mirror_mode)
            .field("control_namespace", &self.control_namespace)
            .field("no_control_namespace", &self.no_control_namespace)
            .finish_non_exhaustive()
    }
}

fn main() -> ExitCode {
    let matches = DaemonCli::command().get_matches();
    let workdir_explicit_cli = matches
        .subcommand_matches("serve")
        .unwrap_or(&matches)
        .value_source("workdir")
        == Some(ValueSource::CommandLine);
    let cli = match DaemonCli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => err.exit(),
    };
    if let Some(DaemonCommand::ExecChild(args)) = cli.command {
        return run_exec_child_dispatch(&args.plan_json);
    }

    let serve_args = match cli.command {
        Some(DaemonCommand::Serve(args)) => *args,
        None => cli.serve,
        Some(DaemonCommand::ExecChild(_)) => return ExitCode::FAILURE,
    };

    init_daemon_tracing();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("oms-ext-workspace: failed to build tokio runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = rt.block_on(run_serve(serve_args, workdir_explicit_cli)) {
        error!(error = %err, "oms-ext-workspace exited with error");
        eprintln!("oms-ext-workspace: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run_exec_child_dispatch(plan_json: &str) -> ExitCode {
    #[cfg(target_os = "linux")]
    {
        om_ext_workspace::platform::unix::linux::run_exec_child(plan_json)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = plan_json;
        eprintln!("oms-ext-workspace _exec-child is only supported on Linux");
        ExitCode::from(126)
    }
}

async fn run_serve(args: ServeArgs, workdir_explicit_cli: bool) -> Result<()> {
    let non_dumpable = om_ext_workspace::platform::harden_daemon_process();
    let resolved = resolve_connection_and_mounts(&args, workdir_explicit_cli)?;

    let mirror_mode: MirrorMode = args.mirror_mode.into();
    let mirror_profile = resolve_mirror_profile(mirror_mode).await;
    let mut child_env = capture_sanitized_child_env(&args.pass_env);
    apply_mirror_defaults(&mut child_env, mirror_profile);

    let config = WorkspaceConfig {
        mounts: resolved.mounts,
        spool_dir: resolved.spool_dir,
        skills_dir: Some(resolved.skills_dir.clone()),
        omachine: Some(resolved.omachine.clone()),
        allow_skill_write: resolved.allow_skill_write,
        child_env,
        mirror_profile,
        sandbox_mode: args.sandbox.into(),
        self_exe: current_exe_path(),
        reap_on_bot_close: args.reap_on_bot_close,
        control_namespace: resolved.control_namespace,
        limits: WorkspaceLimits {
            default_yield_ms: args.default_yield_ms,
            max_concurrent_procs: args.max_concurrent_procs,
            max_proc_lifetime_secs: args.max_proc_lifetime_secs,
            ..WorkspaceLimits::default()
        },
    };

    let manager = Arc::new(WorkspaceManager::new(config)?);
    let sandbox = manager.sandbox_report().clone();
    let control_services = manager.control_services();
    let mut signal_topics = vec![SignalTopic::Skills];
    if args.reap_on_bot_close {
        signal_topics.push(SignalTopic::Bots);
    }
    let signal_filter = Some(SignalFilter::topics(signal_topics));

    let registration = ExtensionRegistration::new(resolved.source.clone())
        .with_name("Workspace Sandbox")
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_platform(proto::current_platform_target())
        .with_capability_groups(manager.capability_groups())
        .with_control_services(control_services);
    let registration = if let Some(filter) = signal_filter {
        registration.with_signal_filter(filter)
    } else {
        registration
    };

    let ext_client = ExtensionClient::connect_with_config(
        resolved.omachine,
        registration,
        ExtensionClientConfig {
            max_concurrency: args.max_upcall_concurrency.max(1),
            ..ExtensionClientConfig::default()
        },
    );

    info!(
        source_id = %resolved.source.id,
        control_namespace = manager.control_namespace().unwrap_or("<disabled>"),
        skills_dir = %resolved.skills_dir.display(),
        allow_skill_write = resolved.allow_skill_write,
        sandbox_level = ?sandbox.effective_level,
        landlock_active = sandbox.landlock_active,
        oom_score_adj_active = sandbox.oom_score_adj_active,
        mirror_mode = ?mirror_mode,
        mirror_profile = %mirror_profile,
        non_dumpable,
        sandbox_note = %sandbox.note,
        "oms-ext-workspace initialized"
    );

    run_extension_daemon(ext_client, Arc::clone(&manager)).await;
    manager.shutdown().await;
    info!("oms-ext-workspace stopped cleanly");
    Ok(())
}

struct ResolvedDaemonConfig {
    omachine: OMachineClient,
    source: Source,
    mounts: Vec<WorkspaceMount>,
    spool_dir: PathBuf,
    skills_dir: PathBuf,
    allow_skill_write: bool,
    control_namespace: Option<String>,
}

fn resolve_control_namespace(args: &ServeArgs, source_id: &SourceId) -> Result<Option<String>> {
    if args.no_control_namespace {
        return Ok(None);
    }
    proto::resolve_extension_control_namespace(
        source_id,
        args.control_namespace.as_deref(),
        DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
    )
    .map(Some)
    .map_err(WorkspaceError::InvalidArgument)
}

fn resolve_connection_and_mounts(
    args: &ServeArgs,
    workdir_explicit_cli: bool,
) -> Result<ResolvedDaemonConfig> {
    let standalone_mode =
        !args.endpoints.is_empty() || args.token.is_some() || args.token_file.is_some();

    if !standalone_mode && has_supervised_env() {
        let supervised = try_load_supervised_env().map_err(WorkspaceError::InvalidArgument)?;
        let omachine = supervised.build_client().map_err(|err| {
            WorkspaceError::Transport(format!("build OMachineClient failed: {err}"))
        })?;
        let mounts = resolve_mounts(
            args,
            workdir_explicit_cli,
            Some(supervised.workspace_dir.clone()),
        )?;
        let spool_dir = args
            .spool_dir
            .clone()
            .unwrap_or_else(|| supervised.data_dir.join("spools"));
        let skills_dir = args
            .skills_dir
            .clone()
            .unwrap_or_else(|| supervised.data_dir.join("skills"));
        let source = supervised.source();
        let control_namespace = resolve_control_namespace(args, &source.id)?;
        return Ok(ResolvedDaemonConfig {
            omachine,
            source,
            mounts,
            spool_dir,
            skills_dir,
            allow_skill_write: args.allow_skill_write.unwrap_or(true),
            control_namespace,
        });
    }

    if args.endpoints.is_empty() {
        return Err(WorkspaceError::InvalidArgument(
            "missing --endpoint (or OMACHINE_WORKSPACE_ENDPOINT / OMACHINE_EXT_ENDPOINT)"
                .to_owned(),
        ));
    }
    let token = load_standalone_token(args)?;

    let raw_source = args
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            WorkspaceError::InvalidArgument(
                "missing --source (or OMACHINE_WORKSPACE_SOURCE_ID) matching the bound token"
                    .to_owned(),
            )
        })?;
    let source_id = SourceId::new(raw_source)
        .map_err(|err| WorkspaceError::InvalidArgument(format!("invalid --source: {err}")))?;

    let mut client_cfg = ClientConfig::with_endpoints(args.endpoints.clone(), token.as_str());
    client_cfg.allow_insecure_http = args.allow_insecure_http;
    let omachine = OMachineClient::new(client_cfg)
        .map_err(|err| WorkspaceError::Transport(format!("build OMachineClient failed: {err}")))?;

    let mounts = resolve_mounts(args, workdir_explicit_cli, None)?;
    let spool_dir = args.spool_dir.clone().unwrap_or_else(default_spool_dir);
    let skills_dir = args.skills_dir.clone().unwrap_or_else(default_skills_dir);

    let control_namespace = resolve_control_namespace(args, &source_id)?;
    Ok(ResolvedDaemonConfig {
        omachine,
        source: Source::new(source_id, "extension"),
        mounts,
        spool_dir,
        skills_dir,
        allow_skill_write: args.allow_skill_write.unwrap_or(true),
        control_namespace,
    })
}

fn resolve_mounts(
    args: &ServeArgs,
    workdir_explicit_cli: bool,
    fallback_dir: Option<PathBuf>,
) -> Result<Vec<WorkspaceMount>> {
    let mut mounts = Vec::new();
    for spec in &args.mounts {
        let trimmed = spec.trim();
        if !trimmed.is_empty() {
            mounts.push(WorkspaceMount::parse_spec(trimmed)?);
        }
    }

    if let Some(workdir) = args.workdir.clone().or(fallback_dir)
        && (mounts.is_empty() || workdir_explicit_cli)
    {
        mounts.push(WorkspaceMount::new(
            args.group.clone(),
            workdir,
            args.claim.clone(),
        )?);
    }

    if mounts.is_empty() {
        return Err(WorkspaceError::InvalidArgument(
            "specify --workdir <dir> (or OMACHINE_WORKSPACE_DIR) or at least one --mount <group>=<dir>"
                .to_owned(),
        ));
    }
    Ok(mounts)
}

const MAX_STANDALONE_TOKEN_FILE_BYTES: u64 = 4_096;

fn load_standalone_token(args: &ServeArgs) -> Result<Zeroizing<String>> {
    if let Some(path) = args.token_file.as_deref() {
        let (token, group_readable) =
            host::fs::read_secret_token_file(path, MAX_STANDALONE_TOKEN_FILE_BYTES).map_err(
                |err| {
                    WorkspaceError::InvalidArgument(format!(
                        "invalid --token-file '{}': {err}",
                        path.display()
                    ))
                },
            )?;
        if group_readable {
            info!(
                path = %path.display(),
                "loading group-readable workspace token file (container/fsGroup mount)"
            );
        }
        return Ok(token);
    }

    let raw_token = args
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            WorkspaceError::InvalidArgument(
                "missing --token / --token-file (or OMACHINE_WORKSPACE_TOKEN / OMACHINE_WORKSPACE_TOKEN_FILE)"
                    .to_owned(),
            )
        })?;
    Ok(Zeroizing::new(raw_token.to_owned()))
}
