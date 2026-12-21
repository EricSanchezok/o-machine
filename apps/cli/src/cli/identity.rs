// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Remote verified cryptographic identity subcommands: `om identity { show | update }`
//! (flag- and verb-symmetrical with `oms identity`).

use clap::{Args, Subcommand};
use host::theme::success_badge;
use proto::identity::{FieldPatch, IdentityProfilePatch};
use sdk::normalize_direct_endpoint_url;

use crate::cli::ui::{print_identity_card, print_json};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om identity`.
#[derive(Debug, Subcommand)]
pub enum IdentityCommand {
    /// Fetch and cryptographically verify the connected server's identity (with live nonce challenge).
    Show,
    /// Update `display_name`, `handle`, or `endpoints` via Control Plane and sync local metadata.
    Update(IdentityUpdateArgs),
}

/// CLI arguments for `om identity update`.
#[derive(Debug, Args)]
pub struct IdentityUpdateArgs {
    /// Set a new human-readable display name.
    #[arg(long, conflicts_with = "clear_name")]
    pub name: Option<String>,
    /// Clear the display name back to unset.
    #[arg(long, conflicts_with = "name")]
    pub clear_name: bool,
    /// Set a new human-readable handle or domain alias (e.g. `"eric.dev"`).
    #[arg(long, conflicts_with = "clear_handle")]
    pub handle: Option<String>,
    /// Clear the handle back to unset.
    #[arg(long, conflicts_with = "handle")]
    pub clear_handle: bool,
    /// Replace the server's advertised HTTP(S) endpoints list (repeatable flag).
    #[arg(long = "advertise-endpoint")]
    pub advertised_endpoints: Vec<String>,
}

/// Executes an `identity` subcommand.
pub async fn run_identity(
    target_opts: &TargetOptions,
    cmd: IdentityCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        IdentityCommand::Show => {
            let snapshot = target.client.identity().fetch(true).await?;
            if let Some(alias) = target.machine_name.as_deref() {
                let store = ConnectionTarget::store_for(target_opts);
                let effective_endpoints = target.client.endpoints();
                let _ = store.refresh_identity_metadata(
                    alias,
                    snapshot.profile.profile.display_name.clone(),
                    snapshot.profile.profile.handle.clone(),
                    &effective_endpoints,
                    Some(snapshot.profile.profile.version),
                );
            }
            if json_out {
                print_json(&snapshot)?;
            } else {
                print_identity_card(&snapshot.log, &snapshot.profile);
            }
        }
        IdentityCommand::Update(args) => {
            let patch = build_identity_patch(&args)?;
            let updated = target.client.identity().update_profile(&patch).await?;
            if let Some(alias) = target.machine_name.as_deref() {
                let store = ConnectionTarget::store_for(target_opts);
                let effective_endpoints = target.client.endpoints();
                let _ = store.refresh_identity_metadata(
                    alias,
                    updated.profile.display_name.clone(),
                    updated.profile.handle.clone(),
                    &effective_endpoints,
                    Some(updated.profile.version),
                );
            }
            if json_out {
                print_json(&updated)?;
            } else {
                let snapshot = target.client.identity().fetch(false).await?;
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge(
                        &format!(
                            "Updated remote identity profile (version {}).",
                            updated.profile.version
                        ),
                        mode
                    )
                );
                print_identity_card(&snapshot.log, &updated);
            }
        }
    }
    Ok(())
}

fn build_identity_patch(args: &IdentityUpdateArgs) -> Result<IdentityProfilePatch> {
    let display_name = if args.clear_name {
        FieldPatch::Clear
    } else if let Some(name) = &args.name {
        FieldPatch::Set(name.clone())
    } else {
        FieldPatch::Unchanged
    };
    let handle = if args.clear_handle {
        FieldPatch::Clear
    } else if let Some(handle) = &args.handle {
        FieldPatch::Set(handle.clone())
    } else {
        FieldPatch::Unchanged
    };
    let endpoints = if args.advertised_endpoints.is_empty() {
        None
    } else {
        let mut validated = Vec::with_capacity(args.advertised_endpoints.len());
        for raw in &args.advertised_endpoints {
            let normalized = normalize_direct_endpoint_url(raw).map_err(|err| {
                CliError::InvalidArgument(format!("invalid --advertise-endpoint '{raw}': {err}"))
            })?;
            validated.push(normalized);
        }
        Some(validated)
    };

    if matches!(display_name, FieldPatch::Unchanged)
        && matches!(handle, FieldPatch::Unchanged)
        && endpoints.is_none()
    {
        return Err(CliError::InvalidArgument(
            "identity update requires at least one of --name, --clear-name, --handle, \
             --clear-handle, or --advertise-endpoint"
                .to_owned(),
        ));
    }

    Ok(IdentityProfilePatch {
        display_name,
        handle,
        endpoints,
    })
}
