// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `om ext` hot-pluggable extension lifecycle console (`list`, `inspect`, `install`, `remove`,
//! `enable`, `disable`, `reload`, `call`).

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use clap::{Args, Subcommand};
use host::extension::{
    extract_file_from_tar_gz, pack_extension_bundle_tar_gz, read_manifest_with_sha256_from_tar_gz,
};
use host::theme::{is_interactive_tty, success_badge, warning_badge};
use proto::event::BlobData;
use proto::extension::ExtensionInstallRequest;
use proto::{ExtensionId, ExtensionManifest, MachineId, current_platform_target};
use serde_json::{Value, json};

use crate::cli::ext_cache::{ExtensionCliCache, binding_scope_key};
use crate::cli::ui::{
    print_extension_detail, print_extension_permissions_card, print_extensions_table, print_json,
};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::layout::ClientLayout;
use crate::target::{ConnectionTarget, TargetOptions};

const MAX_COMPANION_CLI_BYTES: u64 = 128 * 1024 * 1024;

/// Arguments for `om ext install`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Args)]
pub struct ExtInstallArgs {
    /// Local extension bundle directory (with `extension.toml`) or `.tar.gz` archive.
    pub path: PathBuf,
    /// Skip interactive permission confirmation prompt (required in non-TTY scripts).
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Replace an existing installed extension with the same ID.
    #[arg(long)]
    pub replace: bool,
    /// Install without enabling/starting the extension process.
    #[arg(long)]
    pub disabled: bool,
    /// Do not install the optional companion `om-<id>` CLI helper locally.
    #[arg(long)]
    pub no_cli: bool,
}

/// Subcommands under `om ext`.
#[derive(Debug, Subcommand)]
pub enum ExtCommand {
    /// List installed host-supervised extensions and their live runtime status.
    List,
    /// Inspect an extension's manifest, permission boundary, PID, and recent `stderr` tail.
    Inspect {
        /// Extension identifier (e.g. `mcp`).
        id: String,
    },
    /// Audit permissions, upload, and hot-install an extension bundle without restarting `oms`.
    Install(ExtInstallArgs),
    /// Stop, uninstall, and wipe an extension's server bundle, state, slots, secrets, and local CLI.
    Remove {
        /// Extension identifier to remove.
        id: String,
        /// Keep any locally installed `<cli-dir>/extensions/om-<id>` companion binary.
        #[arg(long)]
        keep_cli: bool,
    },
    /// Enable an installed extension and start its supervised process.
    Enable {
        /// Extension identifier.
        id: String,
    },
    /// Disable an installed extension and stop its process (preserving config and secrets).
    Disable {
        /// Extension identifier.
        id: String,
    },
    /// Restart an enabled extension, resetting crash backoff and rotating its ephemeral token.
    Reload {
        /// Extension identifier.
        id: String,
    },
    /// Invoke any raw Control Plane extension operation (`<namespace>.<action> [payload_json]`).
    Call {
        /// Qualified Control Plane operation (e.g. `mcp.list`).
        op: String,
        /// Optional JSON request payload (defaults to `{}`).
        payload: Option<String>,
    },
}

/// Executes `om ext <subcommand>`.
pub async fn run_ext(
    target_opts: &TargetOptions,
    command: ExtCommand,
    json_out: bool,
) -> Result<()> {
    match command {
        ExtCommand::List => run_list(target_opts, json_out).await,
        ExtCommand::Inspect { id } => run_inspect(target_opts, &id, json_out).await,
        ExtCommand::Install(args) => run_install(target_opts, &args, json_out).await,
        ExtCommand::Remove { id, keep_cli } => {
            run_remove(target_opts, &id, keep_cli, json_out).await
        }
        ExtCommand::Enable { id } => run_toggle(target_opts, &id, ToggleOp::Enable, json_out).await,
        ExtCommand::Disable { id } => {
            run_toggle(target_opts, &id, ToggleOp::Disable, json_out).await
        }
        ExtCommand::Reload { id } => run_toggle(target_opts, &id, ToggleOp::Reload, json_out).await,
        ExtCommand::Call { op, payload } => run_call(target_opts, &op, payload.as_deref()).await,
    }
}

#[derive(Clone, Copy)]
enum ToggleOp {
    Enable,
    Disable,
    Reload,
}

async fn run_list(target_opts: &TargetOptions, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let extensions = target.client.extensions().list().await?;
    if json_out {
        print_json(&json!({ "extensions": extensions }))
    } else {
        print_extensions_table(&extensions);
        Ok(())
    }
}

async fn run_inspect(target_opts: &TargetOptions, id: &str, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let detail = target.client.extensions().get(id).await?;
    if json_out {
        print_json(&detail)
    } else {
        print_extension_detail(&detail);
        Ok(())
    }
}

async fn run_install(
    target_opts: &TargetOptions,
    args: &ExtInstallArgs,
    json_out: bool,
) -> Result<()> {
    let (manifest, manifest_sha256, archive_bytes) = load_bundle_archive(&args.path).await?;
    if !args.yes {
        confirm_install_permissions(&manifest, json_out)?;
    }

    let target = ConnectionTarget::resolve(target_opts)?;
    // Fail fast before uploading potentially large bundle bytes if the remote server's platform
    // target has no matching `runtime.command` declared in `extension.toml`. Only ignore `Codec`
    // errors (e.g. older servers omitting newer status fields); propagate auth/MITM/network errors.
    match target.client.status().await {
        Ok(status) => {
            if let Some(server_platform) = status.platform.as_deref()
                && let Err(reason) = manifest.runtime.resolve_server_command(server_platform)
            {
                return Err(CliError::InvalidArgument(format!(
                    "extension '{}' bundle does not support target server platform '{server_platform}': {reason}",
                    manifest.extension.id
                )));
            }
        }
        Err(sdk::GatewayError::Codec(_)) => {}
        Err(err) => return Err(err.into()),
    }
    let archive_bytes = Bytes::from(archive_bytes);
    let archive_name = format!("{}.tar.gz", manifest.extension.id);
    let receipt = target
        .client
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some(archive_name),
            archive_bytes.clone(),
        ))
        .await?;
    let outcome = target
        .client
        .extensions()
        .install(&ExtensionInstallRequest {
            blob_id: receipt.id,
            expected_manifest_sha256: Some(manifest_sha256),
            enable: !args.disabled,
            replace: args.replace,
        })
        .await?;

    let cli_installed_path = if args.no_cli {
        None
    } else {
        maybe_install_companion_cli(
            target_opts,
            target.machine_id.as_ref(),
            &manifest,
            &archive_bytes,
        )
        .await?
    };

    if json_out {
        print_json(&json!({
            "extension": outcome.extension,
            "replaced": outcome.replaced,
            "cli_installed_path": cli_installed_path,
        }))
    } else {
        let mode = detect_color_mode();
        let verb = if outcome.replaced {
            "Replaced"
        } else {
            "Installed"
        };
        println!(
            "{}",
            success_badge(
                &format!(
                    "{verb} extension '{}' v{} (state: {}, connected: {})",
                    outcome.extension.id,
                    outcome.extension.version,
                    outcome.extension.state.as_str(),
                    outcome.extension.connected
                ),
                mode
            )
        );
        if let Some(cli_path) = cli_installed_path {
            println!(
                "{}",
                success_badge(
                    &format!(
                        "Installed companion CLI 'om-{}' -> {}",
                        manifest.extension.id,
                        cli_path.display()
                    ),
                    mode
                )
            );
        }
        if let Some(err) = &outcome.extension.last_error {
            println!("{}", warning_badge(err, mode));
        }
        Ok(())
    }
}

async fn run_remove(
    target_opts: &TargetOptions,
    id: &str,
    keep_cli: bool,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let outcome = target.client.extensions().remove(id).await?;

    let mut cli_removed = false;
    if !keep_cli {
        let ext_id = ExtensionId::new(id.trim())?;
        let layout = ClientLayout::new(&target_opts.cli_dir);
        let cache = ExtensionCliCache::from_layout(&layout);
        let scope = binding_scope_key(target.machine_id.as_ref());
        cli_removed = cache.unbind_and_gc(&scope, &ext_id)?;
    }

    if json_out {
        print_json(&json!({
            "id": outcome.id,
            "removed": outcome.removed,
            "wiped_state_keys": outcome.wiped_state_keys,
            "wiped_slots": outcome.wiped_slots,
            "wiped_secrets": outcome.wiped_secrets,
            "cli_removed": cli_removed,
        }))
    } else {
        let mode = detect_color_mode();
        if outcome.removed {
            println!(
                "{}",
                success_badge(
                    &format!(
                        "Removed extension '{}' (wiped {} state key(s), {} slot(s), {} secret(s){})",
                        outcome.id,
                        outcome.wiped_state_keys,
                        outcome.wiped_slots,
                        outcome.wiped_secrets,
                        if cli_removed { ", local CLI" } else { "" }
                    ),
                    mode
                )
            );
        } else {
            println!(
                "{}",
                warning_badge(
                    &format!("Extension '{}' is not installed.", outcome.id),
                    mode
                )
            );
        }
        Ok(())
    }
}

async fn run_toggle(
    target_opts: &TargetOptions,
    id: &str,
    op: ToggleOp,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let (verb, summary) = match op {
        ToggleOp::Enable => ("Enabled", target.client.extensions().enable(id).await?),
        ToggleOp::Disable => ("Disabled", target.client.extensions().disable(id).await?),
        ToggleOp::Reload => ("Reloaded", target.client.extensions().reload(id).await?),
    };
    if json_out {
        print_json(&json!({ "extension": summary }))
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(
                &format!(
                    "{verb} extension '{}' (state: {}, connected: {})",
                    summary.id,
                    summary.state.as_str(),
                    summary.connected
                ),
                mode
            )
        );
        if let Some(err) = &summary.last_error {
            println!("{}", warning_badge(err, mode));
        }
        Ok(())
    }
}

async fn run_call(target_opts: &TargetOptions, op: &str, raw_payload: Option<&str>) -> Result<()> {
    let trimmed = op.trim();
    let Some((ns, action)) = trimmed.split_once('.') else {
        return Err(CliError::InvalidArgument(format!(
            "operation '{op}' must be formatted as '<namespace>.<action>'"
        )));
    };
    if ns.is_empty() || action.is_empty() {
        return Err(CliError::InvalidArgument(format!(
            "operation '{op}' must have non-empty namespace and action"
        )));
    }
    let payload: Value = match raw_payload {
        Some(raw) => serde_json::from_str(raw)
            .map_err(|err| CliError::InvalidArgument(format!("invalid JSON payload: {err}")))?,
        None => json!({}),
    };
    let target = ConnectionTarget::resolve(target_opts)?;
    let response = target.client.control_ok(trimmed, payload).await?;
    print_json(&response)
}

async fn load_bundle_archive(path: &Path) -> Result<(ExtensionManifest, String, Vec<u8>)> {
    let meta = tokio::fs::metadata(path).await.map_err(|err| {
        CliError::InvalidArgument(format!(
            "cannot read extension bundle '{}': {err}",
            path.display()
        ))
    })?;
    let owned = path.to_path_buf();
    if meta.is_dir() {
        tokio::task::spawn_blocking(move || -> host::Result<_> {
            let (_, archive) = pack_extension_bundle_tar_gz(&owned)?;
            let (manifest, manifest_sha256) = read_manifest_with_sha256_from_tar_gz(&archive)?;
            Ok((manifest, manifest_sha256, archive))
        })
        .await
        .map_err(|err| CliError::Config(format!("bundle packing task failed: {err}")))?
        .map_err(CliError::Host)
    } else if meta.is_file() {
        let bytes = tokio::fs::read(&owned).await?;
        let bytes_for_manifest = bytes.clone();
        let (manifest, manifest_sha256) = tokio::task::spawn_blocking(move || {
            read_manifest_with_sha256_from_tar_gz(&bytes_for_manifest)
        })
        .await
        .map_err(|err| CliError::Config(format!("manifest parse task failed: {err}")))?
        .map_err(CliError::Host)?;
        Ok((manifest, manifest_sha256, bytes))
    } else {
        Err(CliError::InvalidArgument(format!(
            "extension path '{}' must be a bundle directory or .tar.gz file",
            path.display()
        )))
    }
}

fn confirm_install_permissions(manifest: &ExtensionManifest, json_out: bool) -> Result<()> {
    if json_out || !is_interactive_tty() {
        return Err(CliError::InvalidArgument(
            "refusing to install extension without --yes in non-interactive or --json mode; inspect permissions and pass --yes to confirm"
                .to_owned(),
        ));
    }
    print_extension_permissions_card(manifest);
    print!(
        "Install extension '{}' v{} with these permissions? [y/N]: ",
        manifest.extension.id, manifest.extension.version
    );
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let normalized = answer.trim().to_ascii_lowercase();
    if normalized == "y" || normalized == "yes" {
        Ok(())
    } else {
        Err(CliError::Interrupted)
    }
}

async fn maybe_install_companion_cli(
    target_opts: &TargetOptions,
    machine_id: Option<&MachineId>,
    manifest: &ExtensionManifest,
    archive_bytes: &[u8],
) -> Result<Option<PathBuf>> {
    let client_platform = current_platform_target();
    let Some(cli_rel) = manifest
        .runtime
        .resolve_cli_command(&client_platform)
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    let layout = ClientLayout::new(&target_opts.cli_dir);
    let cache = ExtensionCliCache::from_layout(&layout);
    let scope = binding_scope_key(machine_id);
    let ext_id = manifest.extension.id.clone();
    let version = manifest.extension.version.clone();
    let archive = archive_bytes.to_vec();
    let now_ms = current_unix_ms();
    let dest = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        let cli_bytes = extract_file_from_tar_gz(&archive, &cli_rel, MAX_COMPANION_CLI_BYTES)
            .map_err(CliError::Host)?;
        cache.install(
            &scope,
            &ext_id,
            &version,
            &client_platform,
            &cli_bytes,
            now_ms,
        )
    })
    .await
    .map_err(|err| CliError::Config(format!("companion CLI install task failed: {err}")))??;
    Ok(Some(dest))
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
