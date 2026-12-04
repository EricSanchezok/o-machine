// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modular CLI frontend for `o-machine-server` (`init`, `serve`, `config`, `identity`).

pub mod config;
pub mod identity;
pub mod init;
mod model_wizard;
pub mod serve;
pub mod theme;
pub mod ui;
mod wizard;

use clap::{Parser, Subcommand};

use crate::cli::config::{ConfigCommand, run_config};
use crate::cli::identity::{IdentityCommand, run_identity};
use crate::cli::init::{InitArgs, run_init};
use crate::cli::serve::{ServeArgs, run_serve};
use crate::error::Result;
use crate::logging::init_cli_logging;

/// Top-level `o-machine-server` command-line parser.
#[derive(Debug, Parser)]
#[command(
    name = "o-machine-server",
    version,
    about = "Cloud-authoritative headless O-Machine daemon"
)]
pub struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level subcommands grouped symmetrically by operational domain.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize partitioned layout, `0600 identity/signing.key`, starter `config.toml`, and Recovery Key.
    Init(InitArgs),
    /// Run the headless O-Machine HTTP/WebSocket daemon until `SIGINT` or `SIGTERM`.
    Serve(ServeArgs),
    /// Validate, inspect effective layered `config.toml`, list env vars, or probe model connectivity (`validate`, `show`, `env`, `probe`).
    Config {
        /// Configuration action to execute.
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Inspect, update, or rotate this server's cryptographic identity (`show`, `update`, `rotate-key`).
    Identity {
        /// Identity action to execute.
        #[command(subcommand)]
        command: IdentityCommand,
    },
}

/// Parses process arguments and executes the selected CLI subcommand.
pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    dispatch(cli.command).await
}

/// Dispatches a parsed [`Command`] (shared by [`run`] and CLI tests).
pub async fn dispatch(cmd: Command) -> Result<()> {
    match cmd {
        Command::Serve(args) => run_serve(args).await,
        Command::Init(args) => {
            init_cli_logging();
            run_init(args).await
        }
        Command::Config { command } => {
            init_cli_logging();
            run_config(command).await
        }
        Command::Identity { command } => {
            init_cli_logging();
            run_identity(command)
        }
    }
}
