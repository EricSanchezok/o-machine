// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `oms identity { show | update | rotate-key }` cryptographic identity management
//! subcommands operating directly on the isolated `<data-dir>/identity/` [`Keystore`].

use std::path::PathBuf;

use clap::{Args, Subcommand};
use gateway::protocol::normalize_direct_endpoint_url;
use host::theme::success_badge;
use kernel::SystemClock;
use kernel::identity::RecoveryKey;
use proto::identity::{FieldPatch, IdentityProfilePatch};
use zeroize::Zeroize as _;

use crate::cli::ui::{print_identity_card, print_recovery_key_banner};
use crate::env::{
    OMACHINE_DATA_DIR, OMACHINE_RECOVERY_KEY, default_data_dir, detect_color_mode, process_var,
};
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;
use crate::layout::{InstanceLock, ServerLayout};

/// Subcommands under `oms identity`.
#[derive(Debug, Subcommand)]
pub enum IdentityCommand {
    /// Verify and print this server's `MachineId`, rotation sequence, and signed profile offline.
    Show(IdentityShowArgs),
    /// Update `display_name`, `handle`, or `endpoints` offline and re-sign `identity/identity_profile.json`.
    Update(IdentityUpdateArgs),
    /// Rotate the `0600` Ed25519 hot signing key offline using your cold Recovery Key without changing `MachineId`.
    RotateKey(IdentityRotateKeyArgs),
}

/// CLI arguments for `oms identity show`.
#[derive(Debug, Args)]
pub struct IdentityShowArgs {
    /// Host data directory containing `identity/identity_log.json` and `identity/identity_profile.json`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
}

/// CLI arguments for `oms identity update`.
#[derive(Debug, Args)]
pub struct IdentityUpdateArgs {
    /// Host data directory containing `identity/signing.key` (`0600`).
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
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

/// CLI arguments for `oms identity rotate-key`.
#[derive(Debug, Args)]
pub struct IdentityRotateKeyArgs {
    /// Host data directory containing `identity/identity_log.json` and `identity/signing.key`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Environment variable holding your offline `om-rec-...` Recovery Key.
    #[arg(long, default_value = OMACHINE_RECOVERY_KEY)]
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
    let keystore = Keystore::from_layout(&ServerLayout::new(&args.data_dir));
    let (log, signed) = keystore.load_public()?;
    print_identity_card(&log, &signed);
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
            let normalized = normalize_direct_endpoint_url(raw).map_err(|err| {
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

    let layout = ServerLayout::new(&args.data_dir);
    let _instance_lock = InstanceLock::acquire(&layout.instance_lock_path())?;
    let keystore = Keystore::from_layout(&layout);
    let patch = IdentityProfilePatch {
        display_name,
        handle,
        endpoints,
    };
    let updated = keystore.update_profile_offline(&patch, SystemClock::new().now_ms())?;
    let (log, _) = keystore.load_public()?;
    println!(
        "{}",
        success_badge(
            &format!(
                "Identity profile updated (version {}).",
                updated.profile.version
            ),
            detect_color_mode()
        )
    );
    print_identity_card(&log, &updated);
    Ok(())
}

fn run_rotate_key(args: &IdentityRotateKeyArgs) -> Result<()> {
    let layout = ServerLayout::new(&args.data_dir);
    let _instance_lock = InstanceLock::acquire(&layout.instance_lock_path())?;
    let mut raw = process_var(&args.recovery_key_env).ok_or_else(|| {
        ServerError::InvalidArgument(format!(
            "environment variable '{}' must hold your offline om-rec-... Recovery Key",
            args.recovery_key_env
        ))
    })?;
    let parsed_recovery = RecoveryKey::from_recovery_string(&raw);
    raw.zeroize();
    let recovery = parsed_recovery?;
    let keystore = Keystore::from_layout(&layout);
    let rotated = keystore.rotate_offline(&recovery, SystemClock::new().now_ms())?;

    println!(
        "{}",
        success_badge(
            &format!(
                "Signing key rotated (MachineId unchanged, rotation #{}).",
                rotated.log.events.len() - 1
            ),
            detect_color_mode()
        )
    );
    print_identity_card(&rotated.log, &rotated.profile);
    print_recovery_key_banner(&rotated.recovery_key);
    Ok(())
}
