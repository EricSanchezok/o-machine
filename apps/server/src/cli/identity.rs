// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server identity { show | update | rotate-key }` cryptographic identity management
//! subcommands operating directly on the host [`Keystore`].

use std::path::PathBuf;

use clap::{Args, Subcommand};
use gateway::protocol::normalize_endpoint_url;
use kernel::SystemClock;
use kernel::identity::RecoveryKey;
use proto::identity::{FieldPatch, IdentityProfilePatch};

use crate::cli::default_data_dir;
use crate::cli::ui::print_recovery_key_banner;
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;

/// Subcommands under `o-machine-server identity`.
#[derive(Debug, Subcommand)]
pub enum IdentityCommand {
    /// Verify and print this server's `MachineId`, rotation sequence, and signed profile offline.
    Show(IdentityShowArgs),
    /// Update `display_name`, `handle`, or `endpoints` offline and re-sign `identity_profile.json`.
    Update(IdentityUpdateArgs),
    /// Rotate the `0600` Ed25519 hot signing key offline using your cold Recovery Key without changing `MachineId`.
    RotateKey(IdentityRotateKeyArgs),
}

/// CLI arguments for `o-machine-server identity show`.
#[derive(Debug, Args)]
pub struct IdentityShowArgs {
    /// Host data directory containing `identity_log.json` and `identity_profile.json`.
    #[arg(long, env = "OMACHINE_DATA_DIR", default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
}

/// CLI arguments for `o-machine-server identity update`.
#[derive(Debug, Args)]
pub struct IdentityUpdateArgs {
    /// Host data directory containing `0600 signing.key`, `identity_log.json`, and `identity_profile.json`.
    #[arg(long, env = "OMACHINE_DATA_DIR", default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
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
    /// Replace the advertised HTTP(S) endpoints list (repeatable flag).
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,
}

/// CLI arguments for `o-machine-server identity rotate-key`.
#[derive(Debug, Args)]
pub struct IdentityRotateKeyArgs {
    /// Host data directory containing `identity_log.json` and `signing.key`.
    #[arg(long, env = "OMACHINE_DATA_DIR", default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Environment variable holding your offline `om-rec-...` Recovery Key.
    #[arg(long, default_value = "OMACHINE_RECOVERY_KEY")]
    pub recovery_key_env: String,
}

pub(super) fn run_identity(cmd: IdentityCommand) -> Result<()> {
    match cmd {
        IdentityCommand::Show(args) => run_show(&args),
        IdentityCommand::Update(args) => run_update(&args),
        IdentityCommand::RotateKey(args) => run_rotate_key(&args),
    }
}

fn run_show(args: &IdentityShowArgs) -> Result<()> {
    let keystore = Keystore::new(&args.data_dir);
    let (log, signed) = keystore.load_public()?;
    let seq = log.events.last().map_or(0, |e| e.seq);
    println!("MachineId: {}", log.machine_id);
    println!("Key Rotation Seq: {seq}");
    println!("Profile Version: {}", signed.profile.version);
    println!(
        "Display Name: {}",
        signed.profile.display_name.as_deref().unwrap_or("<unset>")
    );
    println!(
        "Handle: {}",
        signed.profile.handle.as_deref().unwrap_or("<unset>")
    );
    println!("Endpoints: {:?}", signed.profile.endpoints);
    Ok(())
}

fn run_update(args: &IdentityUpdateArgs) -> Result<()> {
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
    let endpoints = if args.endpoints.is_empty() {
        None
    } else {
        let mut validated = Vec::with_capacity(args.endpoints.len());
        for raw in &args.endpoints {
            let normalized = normalize_endpoint_url(raw).map_err(|err| {
                ServerError::Validation(format!("invalid --endpoint '{raw}': {err}"))
            })?;
            validated.push(normalized);
        }
        Some(validated)
    };

    if matches!(display_name, FieldPatch::Unchanged)
        && matches!(handle, FieldPatch::Unchanged)
        && endpoints.is_none()
    {
        return Err(ServerError::InvalidArgument(
            "identity update requires at least one of --name, --clear-name, --handle, \
             --clear-handle, or --endpoint"
                .to_owned(),
        ));
    }

    let keystore = Keystore::new(&args.data_dir);
    let patch = IdentityProfilePatch {
        display_name,
        handle,
        endpoints,
    };
    let updated = keystore.update_profile_offline(&patch, SystemClock::new().now_ms())?;
    println!(
        "Updated signed identity_profile.json (version={}).",
        updated.profile.version
    );
    println!(
        "Display Name: {}",
        updated.profile.display_name.as_deref().unwrap_or("<unset>")
    );
    println!(
        "Handle: {}",
        updated.profile.handle.as_deref().unwrap_or("<unset>")
    );
    println!("Endpoints: {:?}", updated.profile.endpoints);
    Ok(())
}

fn run_rotate_key(args: &IdentityRotateKeyArgs) -> Result<()> {
    let raw = std::env::var(&args.recovery_key_env).map_err(|_| {
        ServerError::InvalidArgument(format!(
            "environment variable '{}' must hold your offline om-rec-... Recovery Key",
            args.recovery_key_env
        ))
    })?;
    let recovery = RecoveryKey::from_recovery_string(&raw)?;
    let keystore = Keystore::new(&args.data_dir);
    let rotated = keystore.rotate_offline(&recovery, SystemClock::new().now_ms())?;

    println!("Rotated signing.key cleanly while preserving MachineId.");
    println!("MachineId: {}", rotated.log.machine_id);
    println!("Active Key Seq: {}", rotated.log.events.len() - 1);
    print_recovery_key_banner(&rotated.recovery_key);
    Ok(())
}
