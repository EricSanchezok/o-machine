// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone browser automation extension daemon (`oms-ext-browser`).
//!
//! Supports two launch modes over `ExtensionPlane` (`WS /v1/extension`):
//! 1. **Cloud Linux Sidecar / Standalone Node**: `oms-ext-browser serve --endpoint ... --token-file ... --source ext:browser --data-dir /var/lib/om-browser` (or `OMACHINE_BROWSER_*` env vars).
//! 2. **`oms` `ExtensionHost` Supervised Mode**: launched with no args and host-injected `OMACHINE_EXT_*` env vars (`extension.toml`).

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand, ValueEnum};
use om_ext_browser::env::{
    OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_BROWSER_ALLOW_EVAL,
    OMACHINE_BROWSER_ALLOW_INTERNAL_HOSTS, OMACHINE_BROWSER_ALLOW_SCREENCAST,
    OMACHINE_BROWSER_ATTACH_CDP, OMACHINE_BROWSER_CHROME_BIN, OMACHINE_BROWSER_CHROMIUM_NO_SANDBOX,
    OMACHINE_BROWSER_CLAIM, OMACHINE_BROWSER_CONTROL_NAMESPACE, OMACHINE_BROWSER_DATA_DIR,
    OMACHINE_BROWSER_ENDPOINT, OMACHINE_BROWSER_GROUP, OMACHINE_BROWSER_MASTER_KEY_FILE,
    OMACHINE_BROWSER_PINCHTAB_BIN, OMACHINE_BROWSER_POOL_IDLE_SECS,
    OMACHINE_BROWSER_PROFILE_IDLE_SECS, OMACHINE_BROWSER_SOURCE_ID, OMACHINE_BROWSER_STEALTH_LEVEL,
    OMACHINE_BROWSER_TOKEN, OMACHINE_BROWSER_TOKEN_FILE, default_data_dir, has_supervised_env,
    init_daemon_tracing, try_load_supervised_env,
};
use om_ext_browser::{
    BrowserConfig, BrowserError, BrowserLimits, BrowserManager, DEFAULT_BROWSER_CONTROL_NAMESPACE,
    DEFAULT_BROWSER_GROUP, Result, StealthLevel,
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
    name = "oms-ext-browser",
    version,
    about = "O-Machine browser automation extension & Cloud Linux Sidecar daemon"
)]
struct DaemonCli {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Connect to an O-Machine server over Extension Plane and serve browser automation tools.
    Serve(Box<ServeArgs>),
}

#[derive(Debug, Default, Clone, Copy, ValueEnum)]
enum StealthArg {
    #[default]
    Light,
    Full,
    None,
}

impl From<StealthArg> for StealthLevel {
    fn from(value: StealthArg) -> Self {
        match value {
            StealthArg::Light => Self::Light,
            StealthArg::Full => Self::Full,
            StealthArg::None => Self::None,
        }
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Args)]
struct ServeArgs {
    /// O-Machine HTTP(S) endpoint URL(s), repeatable or comma-separated for failover.
    #[arg(
        long = "endpoint",
        value_delimiter = ',',
        env = OMACHINE_BROWSER_ENDPOINT
    )]
    endpoints: Vec<String>,
    /// Authenticated bearer token with Extension Plane access (`planes.extension = true`).
    #[arg(
        long,
        env = OMACHINE_BROWSER_TOKEN,
        hide_env_values = true,
        conflicts_with = "token_file"
    )]
    token: Option<String>,
    /// Path to a non-world-readable bearer token file (e.g. Docker Secret `/run/secrets/browser_token`).
    #[arg(long, env = OMACHINE_BROWSER_TOKEN_FILE, conflicts_with = "token")]
    token_file: Option<PathBuf>,
    /// Permit plaintext `http://` or `ws://` connections to non-loopback endpoints (e.g. Docker bridge).
    #[arg(long, env = OMACHINE_ALLOW_INSECURE_HTTP, default_value_t = false)]
    allow_insecure_http: bool,
    /// Authoritative `SourceId` bound to the bearer token (e.g. `ext:browser`).
    #[arg(long, env = OMACHINE_BROWSER_SOURCE_ID)]
    source: Option<String>,
    /// Registered capability group name (default `browser`).
    #[arg(long, env = OMACHINE_BROWSER_GROUP, default_value = DEFAULT_BROWSER_GROUP)]
    group: String,
    /// Optional Foreground `Zone 0B` capability claim override.
    #[arg(long, env = OMACHINE_BROWSER_CLAIM)]
    claim: Option<String>,
    /// Root `0700` data directory for master key, credential vault, profiles, and `PinchTab` state.
    #[arg(long, env = OMACHINE_BROWSER_DATA_DIR)]
    data_dir: Option<PathBuf>,
    /// Optional explicit path to `0400`/`0600` 32-byte master key file (Docker Secret or host key).
    #[arg(long, env = OMACHINE_BROWSER_MASTER_KEY_FILE)]
    master_key_file: Option<PathBuf>,
    /// Path or executable name for pinned `pinchtab` server binary.
    #[arg(long, env = OMACHINE_BROWSER_PINCHTAB_BIN, default_value = "pinchtab")]
    pinchtab_bin: PathBuf,
    /// Optional explicit Chromium/Chrome binary path passed to `PinchTab`.
    #[arg(long, env = OMACHINE_BROWSER_CHROME_BIN)]
    chrome_bin: Option<PathBuf>,
    /// Optional external CDP WebSocket URL for local Chrome attach mode.
    #[arg(long, env = OMACHINE_BROWSER_ATTACH_CDP)]
    attach_cdp: Option<String>,
    /// Explicitly enable `inspect(kind="eval")` JavaScript evaluation.
    #[arg(long, env = OMACHINE_BROWSER_ALLOW_EVAL, default_value_t = false)]
    allow_eval: bool,
    /// Explicitly enable `PinchTab` `WS /screencast` streaming seam.
    #[arg(long, env = OMACHINE_BROWSER_ALLOW_SCREENCAST, default_value_t = false)]
    allow_screencast: bool,
    /// Internal preview host/port allowlist (repeatable or comma-separated; never permits `oms`).
    #[arg(
        long = "allow-internal-host",
        value_delimiter = ',',
        env = OMACHINE_BROWSER_ALLOW_INTERNAL_HOSTS
    )]
    allow_internal_hosts: Vec<String>,
    /// Chromium stealth posture (`light`, `full`, or `none`).
    #[arg(long, value_enum, env = OMACHINE_BROWSER_STEALTH_LEVEL, default_value_t = StealthArg::Light)]
    stealth_level: StealthArg,
    /// Pass `--no-sandbox` to Chromium inside unprivileged containers without user namespaces.
    #[arg(long, env = OMACHINE_BROWSER_CHROMIUM_NO_SANDBOX, default_value_t = false)]
    chromium_no_sandbox: bool,
    /// Idle timeout before stopping an empty shared ephemeral pool instance (seconds).
    #[arg(long, env = OMACHINE_BROWSER_POOL_IDLE_SECS)]
    pool_idle_secs: Option<u64>,
    /// Idle timeout before hibernating an idle persistent profile instance (seconds).
    #[arg(long, env = OMACHINE_BROWSER_PROFILE_IDLE_SECS)]
    profile_idle_secs: Option<u64>,
    /// Explicit Control Plane namespace override (must equal `<id>` or start with `<id>-` for
    /// `ext:<id>` tokens; when omitted, derives `<id>` from `ext:<id>` or `"browser"`).
    #[arg(long, env = OMACHINE_BROWSER_CONTROL_NAMESPACE)]
    control_namespace: Option<String>,
    /// Disable Control Plane registration (capability-only sidecar without `UpcallKind::Control`).
    #[arg(long, default_value_t = false, conflicts_with = "control_namespace")]
    no_control_namespace: bool,
    /// Maximum concurrent Extension Plane Upcall invocations.
    #[arg(long, default_value_t = 32)]
    max_upcall_concurrency: usize,
}

impl fmt::Debug for ServeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeArgs")
            .field("endpoints", &self.endpoints)
            .field("has_token", &self.token.is_some())
            .field("token_file", &self.token_file)
            .field("source", &self.source)
            .field("group", &self.group)
            .field("data_dir", &self.data_dir)
            .field("allow_eval", &self.allow_eval)
            .field("allow_screencast", &self.allow_screencast)
            .field("control_namespace", &self.control_namespace)
            .field("no_control_namespace", &self.no_control_namespace)
            .finish_non_exhaustive()
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    init_daemon_tracing();
    let cli = DaemonCli::parse();
    let args = match cli.command {
        Some(DaemonCommand::Serve(boxed)) => *boxed,
        None => cli.serve,
    };

    if let Err(err) = run(args).await {
        error!(error = %err, "oms-ext-browser exited with error");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: ServeArgs) -> Result<()> {
    let resolved = resolve_connection(&args)?;
    let mut limits = BrowserLimits::default();
    if let Some(secs) = args.pool_idle_secs {
        limits.pool_idle_secs = secs;
    }
    if let Some(secs) = args.profile_idle_secs {
        limits.profile_idle_secs = secs;
    }

    let config = BrowserConfig {
        group: args.group.clone(),
        control_namespace: resolved.control_namespace,
        claim: args.claim.clone(),
        data_dir: resolved.data_dir.clone(),
        master_key_file: args.master_key_file.clone(),
        pinchtab_bin: args.pinchtab_bin.clone(),
        chrome_bin: args.chrome_bin.clone(),
        attach_cdp_url: args.attach_cdp.clone(),
        allow_eval: args.allow_eval,
        allow_screencast: args.allow_screencast,
        allow_loopback_http_secrets: false,
        allow_internal_hosts: args.allow_internal_hosts.clone(),
        forbidden_oms_endpoints: resolved.endpoints.clone(),
        stealth_level: args.stealth_level.into(),
        chromium_no_sandbox: args.chromium_no_sandbox,
        startup_timeout: None,
        limits,
    };

    let manager = BrowserManager::start(config, Some(resolved.omachine.clone())).await?;

    let registration = ExtensionRegistration::new(resolved.source.clone())
        .with_name("Browser Automation")
        .with_description(env!("CARGO_PKG_DESCRIPTION"))
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_platform(proto::current_platform_target())
        .with_capability_groups(manager.capability_groups())
        .with_hooks(manager.hook_specs())
        .with_signal_filter(SignalFilter::topics(vec![SignalTopic::Bots]))
        .with_control_services(manager.control_services());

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
        group = %args.group,
        data_dir = %resolved.data_dir.display(),
        allow_eval = args.allow_eval,
        allow_screencast = args.allow_screencast,
        "oms-ext-browser initialized"
    );

    run_extension_daemon(ext_client, Arc::clone(&manager)).await;
    manager.shutdown().await;
    info!("oms-ext-browser stopped cleanly");
    Ok(())
}

struct ResolvedDaemonConfig {
    omachine: OMachineClient,
    source: Source,
    data_dir: PathBuf,
    endpoints: Vec<String>,
    control_namespace: Option<String>,
}

fn resolve_control_namespace(args: &ServeArgs, source_id: &SourceId) -> Result<Option<String>> {
    if args.no_control_namespace {
        return Ok(None);
    }
    proto::resolve_extension_control_namespace(
        source_id,
        args.control_namespace.as_deref(),
        DEFAULT_BROWSER_CONTROL_NAMESPACE,
    )
    .map(Some)
    .map_err(BrowserError::InvalidArgument)
}

fn resolve_connection(args: &ServeArgs) -> Result<ResolvedDaemonConfig> {
    let standalone_mode =
        !args.endpoints.is_empty() || args.token.is_some() || args.token_file.is_some();

    if !standalone_mode && has_supervised_env() {
        let supervised = try_load_supervised_env().ok_or_else(|| {
            BrowserError::InvalidArgument("failed to load supervised OMACHINE_EXT_* env".to_owned())
        })?;
        let omachine = supervised.build_client().map_err(|err| {
            BrowserError::Transport(format!("build OMachineClient failed: {err}"))
        })?;
        let data_dir = args
            .data_dir
            .clone()
            .unwrap_or_else(|| supervised.data_dir.clone());
        let endpoints = vec![supervised.endpoint.clone()];
        let source = supervised.source();
        let control_namespace = resolve_control_namespace(args, &source.id)?;
        return Ok(ResolvedDaemonConfig {
            omachine,
            source,
            data_dir,
            endpoints,
            control_namespace,
        });
    }

    if args.endpoints.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "missing --endpoint (or OMACHINE_BROWSER_ENDPOINT / OMACHINE_EXT_ENDPOINT)".to_owned(),
        ));
    }
    let token = load_standalone_token(args)?;

    let raw_source = args
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BrowserError::InvalidArgument(
                "missing --source (or OMACHINE_BROWSER_SOURCE_ID) matching the bound token"
                    .to_owned(),
            )
        })?;
    let source_id = SourceId::new(raw_source)
        .map_err(|err| BrowserError::InvalidArgument(format!("invalid --source: {err}")))?;

    let mut client_cfg = ClientConfig::with_endpoints(args.endpoints.clone(), token.as_str());
    client_cfg.allow_insecure_http = args.allow_insecure_http;
    let omachine = OMachineClient::new(client_cfg)
        .map_err(|err| BrowserError::Transport(format!("build OMachineClient failed: {err}")))?;
    let data_dir = args.data_dir.clone().unwrap_or_else(default_data_dir);
    let control_namespace = resolve_control_namespace(args, &source_id)?;

    Ok(ResolvedDaemonConfig {
        omachine,
        source: Source::new(source_id, "extension"),
        data_dir,
        endpoints: args.endpoints.clone(),
        control_namespace,
    })
}

const MAX_STANDALONE_TOKEN_FILE_BYTES: u64 = 4_096;

fn load_standalone_token(args: &ServeArgs) -> Result<Zeroizing<String>> {
    if let Some(path) = args.token_file.as_deref() {
        let (token, group_readable) =
            host::fs::read_secret_token_file(path, MAX_STANDALONE_TOKEN_FILE_BYTES).map_err(
                |err| {
                    BrowserError::InvalidArgument(format!(
                        "invalid --token-file '{}': {err}",
                        path.display()
                    ))
                },
            )?;
        if group_readable {
            info!(
                path = %path.display(),
                "loading group-readable browser token file (container/fsGroup mount)"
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
            BrowserError::InvalidArgument(
                "missing --token / --token-file (or OMACHINE_BROWSER_TOKEN / OMACHINE_BROWSER_TOKEN_FILE)"
                    .to_owned(),
            )
        })?;
    Ok(Zeroizing::new(raw_token.to_owned()))
}
