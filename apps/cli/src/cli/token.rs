// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bearer token auditing and revocation subcommands: `o-machine token { list | revoke }`.

use clap::{Args, Subcommand};
use host::theme::{success_badge, warning_badge};
use serde_json::json;

use crate::cli::ui::{print_json, print_tokens_table};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `o-machine token`.
#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// List active bearer tokens and their granted planes.
    List,
    /// Revoke a persisted bearer token by its `token_id`.
    Revoke(TokenRevokeArgs),
}

/// CLI arguments for `o-machine token revoke`.
#[derive(Debug, Args)]
pub struct TokenRevokeArgs {
    /// Server-assigned token identifier to revoke.
    pub id: String,
}

/// Executes a `token` subcommand.
pub async fn run_token(
    target_opts: &TargetOptions,
    cmd: TokenCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        TokenCommand::List => {
            let tokens = target.client.list_tokens().await?;
            if json_out {
                print_json(&json!({ "tokens": tokens }))?;
            } else {
                print_tokens_table(&tokens);
            }
        }
        TokenCommand::Revoke(args) => {
            let revoked = target.client.revoke_token(&args.id).await?;
            if json_out {
                print_json(&json!({ "id": args.id, "revoked": revoked }))?;
            } else {
                let mode = detect_color_mode();
                if revoked {
                    println!(
                        "{}",
                        success_badge(&format!("Revoked bearer token '{}'.", args.id), mode)
                    );
                } else {
                    println!(
                        "{}",
                        warning_badge(&format!("Token '{}' was not found.", args.id), mode)
                    );
                }
            }
        }
    }
    Ok(())
}
