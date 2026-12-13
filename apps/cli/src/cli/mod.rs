// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular CLI frontend for `om`: multi-machine pairing, streaming terminal REPL (`chat`),
//! scriptable `ask`, and complete Control Plane console.

pub mod agent_skills;
pub mod ask;
pub mod attach;
pub mod blob;
pub mod bot;
pub mod capability;
pub mod chat;
pub mod config;
pub mod control;
pub mod events;
pub mod ext;
pub mod ext_cache;
pub mod ext_config;
pub mod external;
pub mod hook;
pub mod host;
pub mod identity;
pub mod machine;
pub mod model;
pub mod pair;
pub mod signal;
pub mod skill;
pub mod slot;
pub mod state;
pub mod status;
pub mod timeline;
pub mod token;
pub mod trace;
pub mod ui;
pub mod update;
pub mod usage;

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use proto::ReasoningEffort;

/// CLI reasoning-effort selector mapping 1:1 to [`ReasoningEffort`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReasoningEffortArg {
    /// Explicitly disable extended thinking / reasoning tokens.
    Off,
    /// Light reasoning effort.
    Low,
    /// Balanced reasoning effort.
    Medium,
    /// Deep reasoning effort.
    High,
    /// Maximum reasoning budget supported by the target model.
    Max,
}

impl From<ReasoningEffortArg> for ReasoningEffort {
    fn from(value: ReasoningEffortArg) -> Self {
        match value {
            ReasoningEffortArg::Off => Self::Off,
            ReasoningEffortArg::Low => Self::Low,
            ReasoningEffortArg::Medium => Self::Medium,
            ReasoningEffortArg::High => Self::High,
            ReasoningEffortArg::Max => Self::Max,
        }
    }
}

use crate::cli::agent_skills::{AgentSkillsCommand, run_agent_skills};
use crate::cli::ask::{AskArgs, run_ask};
use crate::cli::blob::{BlobCommand, run_blob};
use crate::cli::bot::{BotCommand, run_bot};
use crate::cli::capability::{CapabilityCommand, run_capability};
use crate::cli::chat::{ChatArgs, run_chat};
use crate::cli::config::{ConfigCommand, run_config};
use crate::cli::control::{ControlCommand, run_control};
use crate::cli::events::{EventsCommand, run_events};
use crate::cli::ext::{ExtCommand, run_ext};
use crate::cli::external::run_external_subcommand;
use crate::cli::hook::{HookCommand, run_hook};
use crate::cli::host::{HostCommand, run_host};
use crate::cli::identity::{IdentityCommand, run_identity};
use crate::cli::machine::{MachineCommand, run_machine};
use crate::cli::model::{ModelCommand, run_model};
use crate::cli::pair::{PairCommand, run_pair};
use crate::cli::signal::{SignalCommand, run_signal};
use crate::cli::skill::{SkillCommand, run_skill};
use crate::cli::slot::{SlotCommand, run_slot};
use crate::cli::state::{StateCommand, run_state};
use crate::cli::status::run_status;
use crate::cli::timeline::{TimelineCommand, run_timeline};
use crate::cli::token::{TokenCommand, run_token};
use crate::cli::trace::{TraceCommand, run_trace};
use crate::cli::update::{
    UpdateArgs, emit_cached_drift_notices, maybe_spawn_update_cache_refresh, run_update,
};
use crate::cli::usage::{UsageArgs, run_usage};
use crate::env::{
    OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_CLI_DIR, OMACHINE_ENDPOINT, OMACHINE_MACHINE,
    OMACHINE_TOKEN, default_cli_dir,
};
use crate::error::Result;
use crate::layout::ClientLayout;
use crate::target::TargetOptions;

const AGENT_QUICKSTART_HELP: &str = "\
AGENT QUICKSTART:
  Structured reads:  pass global `--json` on any command (stdout stays pure JSON; drift notices go to stderr)
  Live discovery:    `om <cmd> --help`, `om control list --json`, `om control inspect <ns> --json`
  Bundled skills:    `om agent-skills read omachine-shared` · `om agent-skills sync`
  Updates & drift:   `om update --check --json` · disable notices via `OMACHINE_NO_UPDATE_CHECK=1`
  Safety boundary:   confirm with the user before destructive, trust-change, or upgrade actions";

/// Top-level `om` command-line arguments.
#[derive(Parser)]
#[command(
    name = "om",
    version,
    about = "Cross-platform terminal client and operator console for O-Machine",
    long_about = None,
    after_help = AGENT_QUICKSTART_HELP
)]
pub struct Cli {
    /// Local client home directory storing `machines.toml`, `0600 tokens/`, and `history.txt`.
    #[arg(
        long,
        global = true,
        env = OMACHINE_CLI_DIR,
        default_value_os_t = default_cli_dir()
    )]
    pub cli_dir: PathBuf,
    /// Target a specific paired machine profile alias from `machines.toml`.
    #[arg(short = 'm', long, global = true, env = OMACHINE_MACHINE)]
    pub machine: Option<String>,
    /// Stateless ad-hoc server HTTP(S) endpoint URL (requires `--token` / `OMACHINE_TOKEN`).
    #[arg(long, global = true, env = OMACHINE_ENDPOINT)]
    pub endpoint: Option<String>,
    /// Stateless ad-hoc bearer token (requires `--endpoint` / `OMACHINE_ENDPOINT`).
    #[arg(long, global = true, env = OMACHINE_TOKEN, hide_env_values = true)]
    pub token: Option<String>,
    /// Emit machine-readable JSON output for scripting and automation.
    #[arg(long, global = true)]
    pub json: bool,
    /// Explicitly permit transmitting bearer tokens over non-loopback plaintext `http://`/`ws://`.
    #[arg(long, global = true, env = OMACHINE_ALLOW_INSECURE_HTTP)]
    pub allow_insecure_http: bool,
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

impl fmt::Debug for Cli {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cli")
            .field("cli_dir", &self.cli_dir)
            .field("machine", &self.machine)
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("json", &self.json)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("command", &self.command)
            .finish()
    }
}

impl Cli {
    /// Builds [`TargetOptions`] from top-level connection selector flags.
    #[must_use]
    pub fn target_options(&self) -> TargetOptions {
        TargetOptions {
            cli_dir: self.cli_dir.clone(),
            machine: self.machine.clone(),
            endpoint: self.endpoint.clone(),
            token: self.token.clone(),
            allow_insecure_http: self.allow_insecure_http,
        }
    }
}

/// Top-level subcommands grouped symmetrically by operational domain.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open an interactive full-duplex streaming chat session with Foreground.
    Chat(ChatArgs),
    /// Send a one-shot prompt (supports piped `stdin`, `--attach`, and `--json`).
    Ask(AskArgs),
    /// Show live server status, sessions, bots, capabilities, and inference metrics.
    Status,
    /// Pair with an O-Machine server or manage single-use pairing tickets (`join`, `create`, `list`, `revoke`).
    Pair {
        /// Pairing action to execute.
        #[command(subcommand)]
        command: PairCommand,
    },
    /// Manage locally paired O-Machine profiles (`list`, `use`, `remove`).
    #[command(visible_alias = "machines")]
    Machine {
        /// Machine profile action to execute.
        #[command(subcommand)]
        command: MachineCommand,
    },
    /// Inspect and control specialist Bots (`list`, `inspect`, `spawn`, `patch`, `talk`, `watch`, `stop`, `close`).
    Bot {
        /// Bot action to execute.
        #[command(subcommand)]
        command: BotCommand,
    },
    /// Inspect online capability groups and mounted tools (`list`).
    #[command(visible_alias = "cap")]
    Capability {
        /// Capability action to execute.
        #[command(subcommand)]
        command: CapabilityCommand,
    },
    /// Inspect Control Plane services, schemas, or invoke any RPC (`list`, `inspect`, `call`).
    Control {
        /// Control Plane action to execute.
        #[command(subcommand)]
        command: ControlCommand,
    },
    /// Inspect mounted synchronous boundary hooks (`list`).
    Hook {
        /// Hook action to execute.
        #[command(subcommand)]
        command: HookCommand,
    },
    /// Inspect or run diagnostics on the connected host daemon (`doctor`).
    Host {
        /// Host action to execute.
        #[command(subcommand)]
        command: HostCommand,
    },
    /// Inspect, emit, or watch live signals on the unified `SignalBus` (`list`, `emit`, `watch`).
    Signal {
        /// Signal action to execute.
        #[command(subcommand)]
        command: SignalCommand,
    },
    /// Manage live `Zone 0C` / `Zone B0D` static prompt slots (`list`, `set`, `delete`).
    Slot {
        /// Slot action to execute.
        #[command(subcommand)]
        command: SlotCommand,
    },
    /// Read, write, delete, or scan `StateStore` entries (`get`, `set`, `delete`, `scan`).
    State {
        /// State action to execute.
        #[command(subcommand)]
        command: StateCommand,
    },
    /// Manage cloud-authoritative skills (`list`, `inspect`, `install`, `delete`).
    Skill {
        /// Skill action to execute.
        #[command(subcommand)]
        command: SkillCommand,
    },
    /// Manage models, LLM providers, failover routes, catalog, and probes (`list`, `probe`, `provider`, `route`, `catalog`).
    Model {
        /// Model action to execute.
        #[command(subcommand)]
        command: ModelCommand,
    },
    /// Inspect or hot-patch live runtime configuration, or show local CLI env vars (`show`, `patch`, `env`).
    Config {
        /// Config action to execute.
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Verify or update the connected server's signed cryptographic identity (`show`, `update`).
    Identity {
        /// Identity action to execute.
        #[command(subcommand)]
        command: IdentityCommand,
    },
    /// Inspect caller identity or manage server bearer tokens (`whoami`, `list`, `create`, `rotate`, `revoke`).
    Token {
        /// Token action to execute.
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Inspect timeline context, compact history, inspect `TurnSurface`, or list channels (`context`, `compact`, `surface`, `channels`).
    Timeline {
        /// Timeline action to execute.
        #[command(subcommand)]
        command: TimelineCommand,
    },
    /// Query structured diagnostic traces (`list`).
    Trace {
        /// Trace action to execute.
        #[command(subcommand)]
        command: TraceCommand,
    },
    /// Query token consumption and estimated USD usage (`--list` for per-call records).
    Usage(UsageArgs),
    /// List, fetch, or search immutable timeline events (`list`, `get`, `search`).
    Events {
        /// Events action to execute.
        #[command(subcommand)]
        command: EventsCommand,
    },
    /// Manage hot-pluggable out-of-process extensions (`list`, `search`, `inspect`, `install`, `config`, `remove`, `enable`, `disable`, `reload`).
    #[command(visible_aliases = ["extension", "extensions"])]
    Ext {
        /// Extension lifecycle action to execute.
        #[command(subcommand)]
        command: ExtCommand,
    },
    /// Inspect, upload, download, presign, or sweep binary blobs (`head`, `upload`, `download`, `presign`, `sweep`).
    Blob {
        /// Blob action to execute.
        #[command(subcommand)]
        command: BlobCommand,
    },
    /// Manage bundled local AI coding-agent skills (`list`, `read`, `status`, `sync`, `remove`).
    AgentSkills {
        /// Local external coding-agent skill action to execute.
        #[command(subcommand)]
        command: AgentSkillsCommand,
    },
    /// Check for newer `om` releases, self-update with SHA-256 verification, and refresh local agent skills.
    Update(UpdateArgs),
    /// Dispatch any unknown `<name>` subcommand to a companion `om-<name>` extension binary.
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

const fn should_emit_drift_notices(command: &Command) -> bool {
    !matches!(
        command,
        Command::Chat(_) | Command::Ask(_) | Command::AgentSkills { .. } | Command::Update(_)
    )
}

/// Parses process arguments and executes the selected CLI subcommand.
pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    if !should_emit_drift_notices(&cli.command) {
        return dispatch(cli).await;
    }
    let layout = ClientLayout::new(&cli.cli_dir);
    let json_out = cli.json;
    let refresh_handle = maybe_spawn_update_cache_refresh(&layout, cli.allow_insecure_http);
    let result = dispatch(cli).await;
    if let Some(handle) = refresh_handle {
        let _ = tokio::time::timeout(Duration::from_millis(150), handle).await;
    }
    emit_cached_drift_notices(&layout, json_out);
    result
}

/// Dispatches a parsed [`Cli`] command tree (shared by [`run`] and integration tests).
pub async fn dispatch(cli: Cli) -> Result<()> {
    let target_opts = cli.target_options();
    let json_out = cli.json;
    match cli.command {
        Command::Chat(args) => Box::pin(run_chat(&target_opts, &args)).await,
        Command::Ask(args) => Box::pin(run_ask(&target_opts, &args, json_out)).await,
        Command::Status => Box::pin(run_status(&target_opts, json_out)).await,
        Command::Pair { command } => Box::pin(run_pair(&target_opts, command, json_out)).await,
        Command::Machine { command } => run_machine(&target_opts, command, json_out),
        Command::Bot { command } => Box::pin(run_bot(&target_opts, command, json_out)).await,
        Command::Capability { command } => {
            Box::pin(run_capability(&target_opts, command, json_out)).await
        }
        Command::Control { command } => {
            Box::pin(run_control(&target_opts, command, json_out)).await
        }
        Command::Hook { command } => Box::pin(run_hook(&target_opts, command, json_out)).await,
        Command::Host { command } => Box::pin(run_host(&target_opts, command, json_out)).await,
        Command::Signal { command } => Box::pin(run_signal(&target_opts, command, json_out)).await,
        Command::Slot { command } => Box::pin(run_slot(&target_opts, command, json_out)).await,
        Command::State { command } => Box::pin(run_state(&target_opts, command, json_out)).await,
        Command::Skill { command } => Box::pin(run_skill(&target_opts, command, json_out)).await,
        Command::Model { command } => Box::pin(run_model(&target_opts, command, json_out)).await,
        Command::Config { command } => Box::pin(run_config(&target_opts, command, json_out)).await,
        Command::Identity { command } => {
            Box::pin(run_identity(&target_opts, command, json_out)).await
        }
        Command::Token { command } => Box::pin(run_token(&target_opts, command, json_out)).await,
        Command::Timeline { command } => {
            Box::pin(run_timeline(&target_opts, command, json_out)).await
        }
        Command::Trace { command } => Box::pin(run_trace(&target_opts, command, json_out)).await,
        Command::Usage(args) => Box::pin(run_usage(&target_opts, &args, json_out)).await,
        Command::Events { command } => Box::pin(run_events(&target_opts, command, json_out)).await,
        Command::Ext { command } => Box::pin(run_ext(&target_opts, command, json_out)).await,
        Command::Blob { command } => Box::pin(run_blob(&target_opts, command, json_out)).await,
        Command::AgentSkills { command } => {
            run_agent_skills(&target_opts.cli_dir, command, json_out)
        }
        Command::Update(args) => Box::pin(run_update(&target_opts, &args, json_out)).await,
        Command::External(args) => {
            Box::pin(run_external_subcommand(&target_opts, json_out, &args)).await
        }
    }
}
