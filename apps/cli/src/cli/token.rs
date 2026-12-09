// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bearer token lifecycle subcommands: `om token { whoami | list | create | rotate | revoke }`.

use clap::{Args, Subcommand};
use host::theme::{success_badge, warning_badge};
use proto::{PlaneAccess, SourceId};
use sdk::{CreateTokenRequest, RotateTokenRequest};
use serde_json::json;

use crate::cli::pair::{ExtensionPermissionArgs, PlanePreset};
use crate::cli::ui::{
    print_created_token_card, print_json, print_rotated_token_card, print_token_whoami_card,
    print_tokens_table,
};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om token`.
#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// Inspect the calling bearer token's redacted identity, planes, permissions, and `machine_id`.
    Whoami,
    /// List active bearer tokens, granted planes, and lifecycle timestamps.
    List,
    /// Mint a new scoped bearer token directly for scripts, CI, or headless clients.
    Create(Box<TokenCreateArgs>),
    /// Rotate a persisted bearer token (defaults to the caller's own active token).
    Rotate(TokenRotateArgs),
    /// Revoke a persisted bearer token by its `token_id`.
    Revoke(TokenRevokeArgs),
}

/// CLI arguments for `om token create`.
#[derive(Debug, Args)]
pub struct TokenCreateArgs {
    /// Authoritative `SourceId` bound to the new bearer token (e.g. `"cli:ci-bot"`; required for
    /// `full`/`data`/`control` tokens, auto-derived as `ext:<id>` in extension mode).
    #[arg(long)]
    pub source: Option<String>,
    /// Plane permission preset (`full`, `data`, `control`, or `extension`; defaults to `full`, or `extension` when extension flags are supplied).
    #[arg(long, value_enum)]
    pub planes: Option<PlanePreset>,
    /// Optional human-readable label recorded on the token.
    #[arg(long)]
    pub label: Option<String>,
    /// Optional token lifetime in seconds (`>= 1`; omit for non-expiring token).
    #[arg(long)]
    pub ttl_secs: Option<u64>,
    /// Scoped extension permissions when minting a least-privilege extension, sidecar, or node token.
    #[command(flatten)]
    pub extension: ExtensionPermissionArgs,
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
        TokenCommand::Whoami => {
            let whoami = target.client.tokens().whoami().await?;
            if json_out {
                print_json(&whoami)?;
            } else {
                print_token_whoami_card(&whoami);
            }
        }
        TokenCommand::List => {
            let tokens = target.client.tokens().list().await?;
            if json_out {
                print_json(&json!({ "tokens": tokens }))?;
            } else {
                print_tokens_table(&tokens);
            }
        }
        TokenCommand::Create(args) => {
            let explicit_source = args
                .source
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(SourceId::new)
                .transpose()?;
            let (preset, ext_perms) = args
                .extension
                .resolve_preset_and_permissions(args.planes, explicit_source.as_ref())?;
            let mut req = match preset {
                PlanePreset::Extension => {
                    CreateTokenRequest::extension(ext_perms.ok_or_else(|| {
                        CliError::InvalidArgument("missing extension permissions".to_owned())
                    })?)
                }
                PlanePreset::Full | PlanePreset::Data | PlanePreset::Control => {
                    let source_id = explicit_source.ok_or_else(|| {
                        CliError::InvalidArgument(
                            "'--source <source_id>' is required unless minting an extension token ('--extension-manifest' or '--extension-id')".to_owned(),
                        )
                    })?;
                    let planes = match preset {
                        PlanePreset::Full => PlaneAccess::FULL,
                        PlanePreset::Data => PlaneAccess::DATA_ONLY,
                        PlanePreset::Control => PlaneAccess::CONTROL_ONLY,
                        PlanePreset::Extension => unreachable!(),
                    };
                    CreateTokenRequest {
                        source_id,
                        planes,
                        label: None,
                        ttl_secs: None,
                        extension: None,
                    }
                }
            };
            req.label = args.label;
            req.ttl_secs = args.ttl_secs;
            let created = target.client.tokens().create(&req).await?;
            if json_out {
                print_json(&created)?;
            } else {
                print_created_token_card(&created);
            }
        }
        TokenCommand::Rotate(args) => {
            run_token_rotate(target_opts, &target, &args, json_out).await?;
        }
        TokenCommand::Revoke(args) => {
            let id = args.id.trim();
            let revoked = target.client.tokens().revoke(id).await?;
            if json_out {
                print_json(&json!({ "id": id, "revoked": revoked }))?;
            } else {
                let mode = detect_color_mode();
                if revoked {
                    println!(
                        "{}",
                        success_badge(&format!("Revoked bearer token '{id}'."), mode)
                    );
                } else {
                    println!(
                        "{}",
                        warning_badge(&format!("Token '{id}' was not found."), mode)
                    );
                }
            }
        }
    }
    Ok(())
}

async fn run_token_rotate(
    target_opts: &TargetOptions,
    target: &ConnectionTarget,
    args: &TokenRotateArgs,
    json_out: bool,
) -> Result<()> {
    const SELF_ROTATE_SAFETY_GRACE_SECS: u64 = 60;

    let target_id = args
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let rotating_own_profile = target.machine_name.is_some()
        && (target_id.is_none() || target.token_id.as_deref() == target_id.as_deref());
    let use_two_phase_cutover = rotating_own_profile && args.grace_secs.is_none();
    let request_grace_secs = if use_two_phase_cutover {
        Some(SELF_ROTATE_SAFETY_GRACE_SECS)
    } else {
        args.grace_secs
    };

    let mut rotated = target
        .client
        .tokens()
        .rotate(&RotateTokenRequest {
            id: target_id,
            ttl_secs: args.ttl_secs,
            grace_secs: request_grace_secs,
        })
        .await?;
    let rotated_own_profile = target.machine_name.as_deref().filter(|_| {
        rotating_own_profile || target.token_id.as_deref() == Some(rotated.previous_id.as_str())
    });
    let local_updated = if let Some(alias) = rotated_own_profile {
        let store = ConnectionTarget::store_for(target_opts);
        if let Err(err) = store.replace_machine_token(alias, &rotated.summary.id, &rotated.token) {
            eprintln!(
                "CRITICAL: server rotated token '{}' -> '{}', but persisting locally for machine '{alias}' failed: {err}\n\
                 Save the replacement secret below manually (previous token expires at {:?}):\n\
                 {}\n",
                rotated.previous_id, rotated.summary.id, rotated.previous_expires_at, rotated.token
            );
            return Err(err);
        }
        if use_two_phase_cutover {
            // Local credential is safely persisted on disk; best-effort revoke the old
            // safety-grace token immediately so default rotation remains immediate.
            if target
                .client
                .tokens()
                .revoke(&rotated.previous_id)
                .await
                .is_ok()
            {
                rotated.previous_expires_at = None;
            }
        }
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
    Ok(())
}
