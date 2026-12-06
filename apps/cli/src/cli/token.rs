// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bearer token lifecycle subcommands: `om token { list | create | rotate | revoke }`.

use clap::{Args, Subcommand};
use host::theme::{success_badge, warning_badge};
use proto::{PlaneAccess, SourceId};
use sdk::{CreateTokenRequest, RotateTokenRequest};
use serde_json::json;

use crate::cli::pair::PlanePreset;
use crate::cli::ui::{
    print_created_token_card, print_json, print_rotated_token_card, print_tokens_table,
};
use crate::env::detect_color_mode;
use crate::error::Result;
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om token`.
#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// List active bearer tokens, granted planes, and lifecycle timestamps.
    List,
    /// Mint a new scoped bearer token directly for scripts, CI, or headless clients.
    Create(TokenCreateArgs),
    /// Rotate a persisted bearer token (defaults to the caller's own active token).
    Rotate(TokenRotateArgs),
    /// Revoke a persisted bearer token by its `token_id`.
    Revoke(TokenRevokeArgs),
}

/// CLI arguments for `om token create`.
#[derive(Debug, Args)]
pub struct TokenCreateArgs {
    /// Authoritative `SourceId` bound to the new bearer token (e.g. `"cli:ci-bot"`).
    #[arg(long)]
    pub source: String,
    /// Plane permission preset (`full`, `data`, `control`, or `extension`; defaults to `full`).
    #[arg(long, value_enum, default_value_t = PlanePreset::Full)]
    pub planes: PlanePreset,
    /// Optional human-readable label recorded on the token.
    #[arg(long)]
    pub label: Option<String>,
    /// Optional token lifetime in seconds (`>= 1`; omit for non-expiring token).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
}

/// CLI arguments for `om token rotate`.
#[derive(Debug, Args)]
pub struct TokenRotateArgs {
    /// Optional target `token_id` to rotate (defaults to the caller's own active token).
    #[arg(long)]
    pub id: Option<String>,
    /// Optional lifetime in seconds for the replacement token (`>= 1`; omit for non-expiring).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
    /// Optional overlap grace window in seconds (`0..=3600`; default `0` immediately revokes old token).
    #[arg(long)]
    pub grace_secs: Option<u64>,
}

/// CLI arguments for `om token revoke`.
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
            let tokens = target.client.tokens().list().await?;
            if json_out {
                print_json(&json!({ "tokens": tokens }))?;
            } else {
                print_tokens_table(&tokens);
            }
        }
        TokenCommand::Create(args) => {
            let source_id = SourceId::new(args.source.trim())?;
            let planes = match args.planes {
                PlanePreset::Full => PlaneAccess::FULL,
                PlanePreset::Data => PlaneAccess::DATA_ONLY,
                PlanePreset::Control => PlaneAccess::CONTROL_ONLY,
                PlanePreset::Extension => PlaneAccess::EXTENSION_ONLY,
            };
            let created = target
                .client
                .tokens()
                .create(&CreateTokenRequest {
                    source_id,
                    planes,
                    label: args.label,
                    ttl_secs: args.ttl_secs,
                    extension: None,
                })
                .await?;
            if json_out {
                print_json(&created)?;
            } else {
                print_created_token_card(&created);
            }
        }
        TokenCommand::Rotate(args) => {
            let rotated = target
                .client
                .tokens()
                .rotate(&RotateTokenRequest {
                    id: args.id.clone(),
                    ttl_secs: args.ttl_secs,
                    grace_secs: args.grace_secs,
                })
                .await?;
            let rotated_own_profile = target.machine_name.as_deref().filter(|_| {
                args.id.is_none()
                    || target.token_id.as_deref() == Some(rotated.previous_id.as_str())
            });
            let local_updated = if let Some(alias) = rotated_own_profile {
                let store = ConnectionTarget::store_for(target_opts);
                store.replace_machine_token(alias, &rotated.summary.id, &rotated.token)?;
                Some(alias.to_owned())
            } else {
                None
            };
            if json_out {
                print_json(&json!({
                    "summary": rotated.summary,
                    "token": rotated.token,
                    "previous_id": rotated.previous_id,
                    "previous_expires_at": rotated.previous_expires_at,
                    "local_profile_updated": local_updated,
                }))?;
            } else {
                print_rotated_token_card(&rotated, local_updated.as_deref());
            }
        }
        TokenCommand::Revoke(args) => {
            let revoked = target.client.tokens().revoke(&args.id).await?;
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
