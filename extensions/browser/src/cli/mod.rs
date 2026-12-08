// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin companion CLI (`om-browser`) automatically dispatched by `om browser ...`.

use std::io::{self, BufRead as _, Write as _};

use clap::{Args, Parser, Subcommand};
use host::theme::{
    ColorMode, print_json, render_header, render_kv_borderless, render_table, success_badge,
    terminal_width, warning_badge,
};
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;

use crate::client::BrowserControlClient as _;
use crate::contract::{
    ActStep, BrowserError, BrowserHandoffControlRequest, BrowserProfileRequest,
    BrowserStateDeleteRequest, BrowserStateRequest, BrowserTabCloseRequest, BrowserTabInputRequest,
    BrowserTabListRequest, CredentialDeleteRequest, CredentialSetRequest, Result, TabStatus,
};
use crate::env::{detect_cli_color_mode, is_json_env_set};

/// Top-level `om-browser` companion CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "om-browser",
    version,
    about = "Inspect and manage O-Machine browser profiles, tabs, handoffs, encrypted states, and credentials"
)]
pub struct BrowserCli {
    /// Server connection & output flags injected by `om browser ...`.
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// Browser management command to execute.
    #[command(subcommand)]
    pub command: BrowserCommand,
}

/// Supported top-level subcommands under `om browser`.
#[derive(Debug, Subcommand)]
pub enum BrowserCommand {
    /// Display browser backend health, running instances, tabs, profiles, and vault count.
    Status,
    /// Manage named persistent Chromium profiles (`list`, `create`, `delete`).
    Profile {
        #[command(subcommand)]
        action: ProfileCommand,
    },
    /// Inspect, close, or send direct input to browser tabs (`list`, `close`, `input`).
    Tab {
        #[command(subcommand)]
        action: TabCommand,
    },
    /// Pause or resume human-in-the-loop tab handoff (`pause`, `resume`).
    Handoff {
        #[command(subcommand)]
        action: HandoffCommand,
    },
    /// Manage AEAD-encrypted saved browser session states (`list`, `save`, `load`, `delete`).
    State {
        #[command(subcommand)]
        action: StateCommand,
    },
    /// Manage domain-locked web credentials in the encrypted vault (`list`, `set`, `delete`).
    Credential {
        #[command(subcommand)]
        action: CredentialCommand,
    },
}

/// Subcommands for `om browser profile`.
#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// List known persistent profiles.
    List,
    /// Create a named persistent profile.
    Create(NameArg),
    /// Delete a named persistent profile.
    Delete(NameArg),
}

/// Subcommands for `om browser tab`.
#[derive(Debug, Subcommand)]
pub enum TabCommand {
    /// List open tabs across active browser instances.
    List(TabListArgs),
    /// Close a specific tab, all tabs for an owner, or all tabs.
    Close(TabCloseArgs),
    /// Send direct operator input steps (JSON array of `ActStep`) to a tab.
    Input(TabInputArgs),
}

/// Subcommands for `om browser handoff`.
#[derive(Debug, Subcommand)]
pub enum HandoffCommand {
    /// Pause a tab for human takeover (`409 tab_paused_handoff` on agent actions).
    Pause(HandoffPauseArgs),
    /// Resume agent automation on a paused tab.
    Resume(TabIdArg),
}

/// Subcommands for `om browser state`.
#[derive(Debug, Subcommand)]
pub enum StateCommand {
    /// List AEAD-encrypted saved browser states.
    List,
    /// Save encrypted cookies and storage from a tab under a logical name.
    Save(StateTabArgs),
    /// Restore an encrypted saved state into a tab.
    Load(StateTabArgs),
    /// Delete a saved encrypted state file.
    Delete(NameArg),
}

/// Subcommands for `om browser credential`.
#[derive(Debug, Subcommand)]
pub enum CredentialCommand {
    /// List redacted credential summaries (`id`, `domains`, `has_totp`).
    List,
    /// Upsert a domain-locked credential (reads password/TOTP safely via stdin).
    Set(CredentialSetArgs),
    /// Delete a credential from the encrypted vault.
    Delete(CredentialIdArg),
}

/// Single positional name argument.
#[derive(Debug, Args)]
pub struct NameArg {
    /// Identifier (`[a-z0-9][a-z0-9_-]{0,47}`).
    pub name: String,
}

/// Single positional tab ID argument.
#[derive(Debug, Args)]
pub struct TabIdArg {
    /// Target browser tab ID.
    pub tab_id: String,
}

/// Single positional credential handle argument.
#[derive(Debug, Args)]
pub struct CredentialIdArg {
    /// Credential handle ID (e.g. `github_work`).
    pub id: String,
}

/// Arguments for `om browser tab list`.
#[derive(Debug, Args)]
pub struct TabListArgs {
    /// Optional owning actor label filter (e.g. `bot:b_123`).
    #[arg(long)]
    pub owner: Option<String>,
    /// Optional profile name filter.
    #[arg(long)]
    pub profile: Option<String>,
}

/// Arguments for `om browser tab close`.
#[derive(Debug, Args)]
pub struct TabCloseArgs {
    /// Close a specific tab ID.
    pub tab_id: Option<String>,
    /// Close all tabs owned by this actor label.
    #[arg(long)]
    pub owner: Option<String>,
    /// Close every open tab across all owners.
    #[arg(long)]
    pub all: bool,
}

/// Arguments for `om browser tab input`.
#[derive(Debug, Args)]
pub struct TabInputArgs {
    /// Target tab ID.
    pub tab_id: String,
    /// JSON array of `ActStep` payloads (e.g. `[{"op":"press","key":"Enter"}]`).
    #[arg(long)]
    pub steps_json: String,
}

/// Arguments for `om browser handoff pause`.
#[derive(Debug, Args)]
pub struct HandoffPauseArgs {
    /// Target tab ID.
    pub tab_id: String,
    /// Optional pause reason label (e.g. `login`, `2fa`, `captcha`).
    #[arg(long)]
    pub reason: Option<String>,
}

/// Arguments for `om browser state save` / `load`.
#[derive(Debug, Args)]
pub struct StateTabArgs {
    /// Logical state name (`[a-z0-9][a-z0-9_-]{0,47}`).
    pub name: String,
    /// Target tab ID.
    #[arg(long)]
    pub tab: String,
}

/// Arguments for `om browser credential set`.
#[derive(Debug, Args)]
pub struct CredentialSetArgs {
    /// Stable credential handle (e.g. `github_work`).
    pub id: String,
    /// Allowed HTTPS domain pattern(s), repeatable or comma-separated (e.g. `github.com,*.github.com`).
    #[arg(long = "domain", required = true, value_delimiter = ',')]
    pub domains: Vec<String>,
    /// Login username / email.
    #[arg(long)]
    pub username: String,
    /// Read password from the first line of stdin (and optional TOTP Base32 secret from line 2).
    #[arg(long)]
    pub password_stdin: bool,
    /// Prompt or expect a second line on stdin for an RFC 6238 Base32 TOTP secret.
    #[arg(long)]
    pub with_totp: bool,
}

/// Executes a parsed [`BrowserCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: BrowserCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_cli_color_mode();
    let client = cli.target.build_client().map_err(BrowserError::Transport)?;

    match cli.command {
        BrowserCommand::Status => run_status(&client, json_mode, color).await,
        BrowserCommand::Profile { action } => run_profile(&client, action, json_mode, color).await,
        BrowserCommand::Tab { action } => run_tab(&client, action, json_mode, color).await,
        BrowserCommand::Handoff { action } => run_handoff(&client, action, json_mode, color).await,
        BrowserCommand::State { action } => run_state(&client, action, json_mode, color).await,
        BrowserCommand::Credential { action } => {
            run_credential(&client, action, json_mode, color).await
        }
    }
}

async fn run_status(client: &OMachineClient, json_mode: bool, color: ColorMode) -> Result<()> {
    let report = client
        .browser_status()
        .await
        .map_err(|err| BrowserError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
        return Ok(());
    }

    println!("{}", render_header("Browser Status", color));
    let health_badge = if report.backend_healthy {
        success_badge("healthy", color)
    } else {
        warning_badge("unhealthy", color)
    };
    let rows = vec![
        ("Group", report.group.clone()),
        ("Backend", format!("{} ({health_badge})", report.backend)),
        (
            "Version",
            report
                .backend_version
                .clone()
                .unwrap_or_else(|| "-".to_owned()),
        ),
        ("Stealth", report.stealth_level.as_str().to_owned()),
        (
            "Eval / Screencast",
            format!("{} / {}", report.allow_eval, report.allow_screencast),
        ),
        (
            "Instances",
            format!(
                "pool={}, isolated={}, profiles={}",
                if report.ephemeral_pool_running {
                    "running"
                } else {
                    "idle"
                },
                report.isolated_instances_running,
                report.profile_instances_running
            ),
        ),
        (
            "Tabs",
            format!(
                "{} open ({} paused_handoff)",
                report.open_tabs, report.paused_handoff_tabs
            ),
        ),
        ("Credentials", report.credentials_count.to_string()),
    ];
    println!("{}", render_kv_borderless(&rows, color, terminal_width()));
    if !report.profiles.is_empty() {
        let headers = ["Profile", "Running", "Open Tabs"];
        let table_rows: Vec<Vec<String>> = report
            .profiles
            .iter()
            .map(|p| {
                vec![
                    p.name.clone(),
                    if p.running { "yes" } else { "no" }.to_owned(),
                    p.open_tabs.to_string(),
                ]
            })
            .collect();
        println!("\n{}", render_table(&headers, &table_rows, &[0, 2], color));
    }
    Ok(())
}

async fn run_profile(
    client: &OMachineClient,
    action: ProfileCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        ProfileCommand::List => {
            let report = client
                .browser_profile_list()
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            let headers = ["Name", "Backend ID", "Running", "Tabs"];
            let rows: Vec<Vec<String>> = report
                .profiles
                .iter()
                .map(|p| {
                    vec![
                        p.name.clone(),
                        p.backend_id.clone().unwrap_or_else(|| "-".to_owned()),
                        if p.running { "yes" } else { "no" }.to_owned(),
                        p.open_tabs.to_string(),
                    ]
                })
                .collect();
            println!("{}", render_table(&headers, &rows, &[0, 3], color));
        }
        ProfileCommand::Create(arg) => {
            let created = client
                .browser_profile_create(&BrowserProfileRequest { name: arg.name })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&created).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} created profile '{}'",
                success_badge("ok", color),
                created.name
            );
        }
        ProfileCommand::Delete(arg) => {
            let res = client
                .browser_profile_delete(&BrowserProfileRequest {
                    name: arg.name.clone(),
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} deleted profile '{}'",
                success_badge("ok", color),
                arg.name
            );
        }
    }
    Ok(())
}

async fn run_tab(
    client: &OMachineClient,
    action: TabCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        TabCommand::List(args) => {
            let report = client
                .browser_tab_list(&BrowserTabListRequest {
                    owner: args.owner,
                    profile: args.profile,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            let headers = ["Tab ID", "Owner", "Profile", "Status", "URL"];
            let rows: Vec<Vec<String>> = report
                .tabs
                .iter()
                .map(|t| {
                    let st = match &t.status {
                        TabStatus::Active => if t.active { "active*" } else { "active" }.to_owned(),
                        TabStatus::PausedHandoff { reason, .. } => {
                            format!("paused_handoff:{reason}")
                        }
                    };
                    vec![
                        t.tab_id.clone(),
                        t.owner.clone(),
                        t.profile.clone().unwrap_or_else(|| {
                            if t.isolated { "isolated" } else { "pool" }.to_owned()
                        }),
                        st,
                        t.url.clone(),
                    ]
                })
                .collect();
            println!("{}", render_table(&headers, &rows, &[0, 1, 2], color));
        }
        TabCommand::Close(args) => {
            let report = client
                .browser_tab_close(&BrowserTabCloseRequest {
                    tab_id: args.tab_id,
                    owner: args.owner,
                    all: args.all,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} closed {} tab(s)",
                success_badge("ok", color),
                report.closed.len()
            );
        }
        TabCommand::Input(args) => {
            let steps: Vec<ActStep> = serde_json::from_str(&args.steps_json).map_err(|err| {
                BrowserError::InvalidArgument(format!("invalid --steps-json: {err}"))
            })?;
            let res = client
                .browser_tab_input(&BrowserTabInputRequest {
                    tab_id: args.tab_id,
                    steps,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!("{} input delivered", success_badge("ok", color));
        }
    }
    Ok(())
}

async fn run_handoff(
    client: &OMachineClient,
    action: HandoffCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        HandoffCommand::Pause(args) => {
            let res = client
                .browser_handoff_pause(&BrowserHandoffControlRequest {
                    tab_id: args.tab_id.clone(),
                    reason: args.reason,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} paused tab '{}' for manual takeover",
                warning_badge("paused", color),
                args.tab_id
            );
        }
        HandoffCommand::Resume(arg) => {
            let res = client
                .browser_handoff_resume(&BrowserHandoffControlRequest {
                    tab_id: arg.tab_id.clone(),
                    reason: None,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} resumed tab '{}'",
                success_badge("active", color),
                arg.tab_id
            );
        }
    }
    Ok(())
}

async fn run_state(
    client: &OMachineClient,
    action: StateCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        StateCommand::List => {
            let report = client
                .browser_state_list()
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            let headers = ["Name", "Encrypted", "Bytes"];
            let rows: Vec<Vec<String>> = report
                .states
                .iter()
                .map(|s| {
                    vec![
                        s.name.clone(),
                        if s.encrypted { "yes" } else { "no" }.to_owned(),
                        s.size_bytes
                            .map_or_else(|| "-".to_owned(), |b| b.to_string()),
                    ]
                })
                .collect();
            println!("{}", render_table(&headers, &rows, &[0, 2], color));
        }
        StateCommand::Save(args) => {
            let res = client
                .browser_state_save(&BrowserStateRequest {
                    name: args.name.clone(),
                    tab_id: args.tab,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} saved encrypted state '{}'",
                success_badge("ok", color),
                args.name
            );
        }
        StateCommand::Load(args) => {
            let res = client
                .browser_state_load(&BrowserStateRequest {
                    name: args.name.clone(),
                    tab_id: args.tab,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} restored encrypted state '{}'",
                success_badge("ok", color),
                args.name
            );
        }
        StateCommand::Delete(arg) => {
            let res = client
                .browser_state_delete(&BrowserStateDeleteRequest {
                    name: arg.name.clone(),
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} deleted saved state '{}'",
                success_badge("ok", color),
                arg.name
            );
        }
    }
    Ok(())
}

async fn run_credential(
    client: &OMachineClient,
    action: CredentialCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        CredentialCommand::List => {
            let report = client
                .browser_credential_list()
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            let headers = ["ID", "Domains", "TOTP"];
            let rows: Vec<Vec<String>> = report
                .credentials
                .iter()
                .map(|c| {
                    vec![
                        c.id.clone(),
                        c.domains.join(", "),
                        if c.has_totp { "yes" } else { "no" }.to_owned(),
                    ]
                })
                .collect();
            println!("{}", render_table(&headers, &rows, &[0], color));
        }
        CredentialCommand::Set(args) => {
            let (password, totp_secret) =
                read_credential_secrets(args.password_stdin, args.with_totp)?;
            let summary = client
                .browser_credential_set(&CredentialSetRequest {
                    id: args.id,
                    domains: args.domains,
                    username: args.username,
                    password,
                    totp_secret,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&summary).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} stored credential '{}' (domains: {}, totp: {})",
                success_badge("ok", color),
                summary.id,
                summary.domains.join(", "),
                if summary.has_totp { "yes" } else { "no" }
            );
        }
        CredentialCommand::Delete(arg) => {
            let res = client
                .browser_credential_delete(&CredentialDeleteRequest { id: arg.id.clone() })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{} deleted credential '{}'",
                success_badge("ok", color),
                arg.id
            );
        }
    }
    Ok(())
}

fn read_credential_secrets(
    password_stdin: bool,
    with_totp: bool,
) -> Result<(String, Option<String>)> {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    if !password_stdin {
        eprint!("Password: ");
        let _ = io::stderr().flush();
    }
    let mut password = String::new();
    reader.read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']).to_owned();
    if password.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "password read from stdin must not be empty".to_owned(),
        ));
    }

    let totp_secret = if with_totp {
        if !password_stdin {
            eprint!("TOTP Base32 secret (optional, blank to skip): ");
            let _ = io::stderr().flush();
        }
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let trimmed = line.trim().to_owned();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    } else {
        None
    };

    Ok((password, totp_secret))
}
