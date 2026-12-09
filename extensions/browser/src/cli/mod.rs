// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin companion CLI (`om-browser`) automatically dispatched by `om browser ...`.

pub mod ui;
pub mod wizard;

use clap::{Args, Parser, Subcommand};
use host::theme::{ColorMode, print_json, success_badge};
use sdk::cli::ExtensionCliTarget;
use zeroize::Zeroize as _;

use crate::cli::ui::{
    print_credentials_view, print_profiles_view, print_states_view, print_status_view,
    print_tabs_view, render_credential_saved_line, render_handoff_paused,
};
use crate::cli::wizard::{
    CredentialCollectOutcome, collect_credential_request, fail_credential_wizard,
    finish_credential_wizard,
};
use crate::client::BrowserControlClient;
use crate::contract::{
    ActStep, BrowserError, BrowserHandoffControlRequest, BrowserProfileRequest,
    BrowserStateDeleteRequest, BrowserStateRequest, BrowserTabCloseRequest, BrowserTabInputRequest,
    BrowserTabListRequest, CredentialDeleteRequest, DEFAULT_BROWSER_CONTROL_NAMESPACE, Result,
};
use crate::env::{OMACHINE_BROWSER_CONTROL_NAMESPACE, detect_cli_color_mode, is_json_env_set};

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
    /// Target browser Control Plane namespace (defaults to injected `OMACHINE_EXT_ID` or `"browser"`).
    #[arg(long, global = true, env = OMACHINE_BROWSER_CONTROL_NAMESPACE)]
    pub namespace: Option<String>,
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
    /// Upsert a domain-locked credential (launches an interactive masked wizard on TTY when fields are omitted, or reads safely via `--password-stdin`).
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
    /// Stable credential handle (e.g. `github_work`). Prompted interactively on TTY if omitted.
    pub id: Option<String>,
    /// Allowed HTTPS domain pattern(s), repeatable or comma-separated (e.g. `github.com,*.github.com`).
    #[arg(long = "domain", value_delimiter = ',')]
    pub domains: Vec<String>,
    /// Login username / email. Prompted interactively on TTY if omitted.
    #[arg(long)]
    pub username: Option<String>,
    /// Read password non-interactively from line 1 of stdin (and optional Base32 TOTP from line 2).
    #[arg(long)]
    pub password_stdin: bool,
    /// Prompt or expect a second stdin line for an RFC 6238 Base32 TOTP secret.
    #[arg(long)]
    pub with_totp: bool,
}

/// Executes a parsed [`BrowserCli`] command against the connected O-Machine server.
pub async fn dispatch(cli: BrowserCli) -> Result<()> {
    let json_mode = cli.target.is_json(is_json_env_set());
    let color = detect_cli_color_mode();
    let client = cli.target.build_client().map_err(BrowserError::Transport)?;
    let namespace = cli
        .target
        .resolve_control_namespace(cli.namespace.as_deref(), DEFAULT_BROWSER_CONTROL_NAMESPACE);
    let browser = BrowserControlClient::new(&client, namespace)
        .map_err(|err| BrowserError::InvalidArgument(err.to_string()))?;

    match cli.command {
        BrowserCommand::Status => run_status(&browser, json_mode, color).await,
        BrowserCommand::Profile { action } => run_profile(&browser, action, json_mode, color).await,
        BrowserCommand::Tab { action } => run_tab(&browser, action, json_mode, color).await,
        BrowserCommand::Handoff { action } => run_handoff(&browser, action, json_mode, color).await,
        BrowserCommand::State { action } => run_state(&browser, action, json_mode, color).await,
        BrowserCommand::Credential { action } => {
            run_credential(&browser, action, json_mode, color).await
        }
    }
}

async fn run_status(
    browser: &BrowserControlClient<'_>,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    let report = browser
        .status()
        .await
        .map_err(|err| BrowserError::Transport(err.to_string()))?;
    if json_mode {
        print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
        return Ok(());
    }
    print_status_view(&report, color);
    Ok(())
}

async fn run_profile(
    browser: &BrowserControlClient<'_>,
    action: ProfileCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        ProfileCommand::List => {
            let report = browser
                .profile_list()
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            print_profiles_view(&report, browser.namespace(), color);
        }
        ProfileCommand::Create(arg) => {
            let created = browser
                .profile_create(&BrowserProfileRequest { name: arg.name })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&created).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{}",
                success_badge(&format!("Created profile '{}'.", created.name), color)
            );
        }
        ProfileCommand::Delete(arg) => {
            let res = browser
                .profile_delete(&BrowserProfileRequest {
                    name: arg.name.clone(),
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{}",
                success_badge(&format!("Deleted profile '{}'.", arg.name), color)
            );
        }
    }
    Ok(())
}

async fn run_tab(
    browser: &BrowserControlClient<'_>,
    action: TabCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        TabCommand::List(args) => {
            let report = browser
                .tab_list(&BrowserTabListRequest {
                    owner: args.owner,
                    profile: args.profile,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            print_tabs_view(&report, color);
        }
        TabCommand::Close(args) => {
            let report = browser
                .tab_close(&BrowserTabCloseRequest {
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
            let count = report.closed.len();
            let noun = if count == 1 { "tab" } else { "tabs" };
            println!(
                "{}",
                success_badge(&format!("Closed {count} {noun}."), color)
            );
        }
        TabCommand::Input(args) => {
            let steps: Vec<ActStep> = serde_json::from_str(&args.steps_json).map_err(|err| {
                BrowserError::InvalidArgument(format!("invalid --steps-json: {err}"))
            })?;
            let step_count = steps.len();
            let res = browser
                .tab_input(&BrowserTabInputRequest {
                    tab_id: args.tab_id.clone(),
                    steps,
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            let noun = if step_count == 1 { "step" } else { "steps" };
            println!(
                "{}",
                success_badge(
                    &format!(
                        "Delivered {step_count} input {noun} to tab '{}'.",
                        args.tab_id
                    ),
                    color,
                )
            );
        }
    }
    Ok(())
}

async fn run_handoff(
    browser: &BrowserControlClient<'_>,
    action: HandoffCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        HandoffCommand::Pause(args) => {
            let res = browser
                .handoff_pause(&BrowserHandoffControlRequest {
                    tab_id: args.tab_id.clone(),
                    reason: args.reason.clone(),
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{}",
                render_handoff_paused(
                    &args.tab_id,
                    args.reason.as_deref(),
                    browser.namespace(),
                    color
                )
            );
        }
        HandoffCommand::Resume(arg) => {
            let res = browser
                .handoff_resume(&BrowserHandoffControlRequest {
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
                "{}",
                success_badge(
                    &format!("Resumed agent automation on tab '{}'.", arg.tab_id),
                    color,
                )
            );
        }
    }
    Ok(())
}

async fn run_state(
    browser: &BrowserControlClient<'_>,
    action: StateCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        StateCommand::List => {
            let report = browser
                .state_list()
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            print_states_view(&report, browser.namespace(), color);
        }
        StateCommand::Save(args) => {
            let res = browser
                .state_save(&BrowserStateRequest {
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
                "{}",
                success_badge(&format!("Saved encrypted state '{}'.", args.name), color)
            );
        }
        StateCommand::Load(args) => {
            let res = browser
                .state_load(&BrowserStateRequest {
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
                "{}",
                success_badge(&format!("Restored encrypted state '{}'.", args.name), color,)
            );
        }
        StateCommand::Delete(arg) => {
            let res = browser
                .state_delete(&BrowserStateDeleteRequest {
                    name: arg.name.clone(),
                })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{}",
                success_badge(&format!("Deleted saved state '{}'.", arg.name), color)
            );
        }
    }
    Ok(())
}

async fn run_credential(
    browser: &BrowserControlClient<'_>,
    action: CredentialCommand,
    json_mode: bool,
    color: ColorMode,
) -> Result<()> {
    match action {
        CredentialCommand::List => {
            let report = browser
                .credential_list()
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&report).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            print_credentials_view(&report, browser.namespace(), color);
        }
        CredentialCommand::Set(args) => {
            let (mut req, used_wizard) = match collect_credential_request(args, color)? {
                CredentialCollectOutcome::Ready {
                    request,
                    used_wizard,
                } => (request, used_wizard),
                CredentialCollectOutcome::Cancelled => return Ok(()),
            };
            let result = browser
                .credential_set(&req)
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()));
            req.password.zeroize();
            if let Some(totp) = req.totp_secret.as_mut() {
                totp.zeroize();
            }
            let summary = match result {
                Ok(summary) => summary,
                Err(err) => {
                    if used_wizard {
                        fail_credential_wizard(&err);
                    }
                    return Err(err);
                }
            };
            if json_mode {
                print_json(&summary).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            if used_wizard {
                finish_credential_wizard(&summary);
            } else {
                println!("{}", render_credential_saved_line(&summary, color));
            }
        }
        CredentialCommand::Delete(arg) => {
            let res = browser
                .credential_delete(&CredentialDeleteRequest { id: arg.id.clone() })
                .await
                .map_err(|err| BrowserError::Transport(err.to_string()))?;
            if json_mode {
                print_json(&res).map_err(|err| BrowserError::Transport(err.to_string()))?;
                return Ok(());
            }
            println!(
                "{}",
                success_badge(&format!("Deleted credential '{}'.", arg.id), color)
            );
        }
    }
    Ok(())
}
