// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `om ext` hot-pluggable extension lifecycle console (`list`, `search`, `inspect`, `install`,
//! `config`, `remove`, `enable`, `disable`, `reload`, `call`).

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
use proto::extension::{
    ExtensionInstallRequest, ExtensionInstallSource, ExtensionRegistryIndex,
    RegistryExtensionEntry, is_valid_sha256_hex,
};
use proto::{
    ExtensionId, ExtensionInstallResult, ExtensionManagement, ExtensionManifest,
    ExtensionRuntimeState, ExtensionSummary, MachineId, current_platform_target,
};
use sdk::{DEFAULT_REGISTRY_URL, RegistryClient};
use serde_json::{Value, json};

use crate::cli::ext_cache::{ExtensionCliCache, binding_scope_key};
use crate::cli::ext_config::{ExtConfigArgs, run_config_wizard, run_ext_config};
use crate::cli::ui::{
    print_extension_detail, print_extension_permissions_card, print_extensions_table, print_json,
    print_registry_permissions_card, print_registry_search_table,
};
use crate::env::{OMACHINE_EXT_REGISTRY, detect_color_mode};
use crate::error::{CliError, Result};
use crate::layout::ClientLayout;
use crate::target::{ConnectionTarget, TargetOptions};

const MAX_COMPANION_CLI_BYTES: u64 = 128 * 1024 * 1024;

/// Arguments for `om ext search`.
#[derive(Debug, Clone, Args)]
pub struct ExtSearchArgs {
    /// Optional case-insensitive substring matching extension ID, name, or description.
    pub query: Option<String>,
    /// Static `registry.json` URL or local file path (defaults to official release registry).
    #[arg(long, env = OMACHINE_EXT_REGISTRY, default_value = DEFAULT_REGISTRY_URL)]
    pub registry: String,
}

/// Arguments for `om ext install`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Args)]
pub struct ExtInstallArgs {
    /// Extension registry ID (`mcp`, `workspace@0.1.0`), direct HTTPS `.tar.gz` URL, or local bundle path.
    pub target: String,
    /// Static `registry.json` URL or local file path used when installing by registry ID.
    #[arg(long, env = OMACHINE_EXT_REGISTRY, default_value = DEFAULT_REGISTRY_URL)]
    pub registry: String,
    /// Expected 64-char hex SHA-256 of the `.tar.gz` archive (required for direct URL installs).
    #[arg(long)]
    pub sha256: Option<String>,
    /// Optional 64-char hex SHA-256 of `extension.toml` verified on the server before activation.
    #[arg(long)]
    pub manifest_sha256: Option<String>,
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
    /// List all supervised and external/remote extensions with live connectivity and interfaces.
    List {
        /// Optional declared Control Plane interface family filter (e.g. `workspace`, `browser`).
        #[arg(long)]
        interface: Option<String>,
        /// Filter to only currently connected (`--connected true`) or offline (`--connected false`) extensions.
        #[arg(long)]
        connected: Option<bool>,
    },
    /// Search published extensions in a static `registry.json` catalog.
    Search(ExtSearchArgs),
    /// Inspect an extension's manifest, permission boundary, PID, and recent `stderr` tail.
    Inspect {
        /// Extension identifier (e.g. `mcp`).
        id: String,
    },
    /// Audit permissions and hot-install an extension from a registry ID, HTTPS URL, or local bundle.
    Install(ExtInstallArgs),
    /// Inspect, interactively configure, update, or test an extension's declarative `[config]` settings.
    Config(ExtConfigArgs),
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
        ExtCommand::List {
            interface,
            connected,
        } => run_list(target_opts, interface.as_deref(), connected, json_out).await,
        ExtCommand::Search(args) => run_search(target_opts, &args, json_out).await,
        ExtCommand::Inspect { id } => run_inspect(target_opts, &id, json_out).await,
        ExtCommand::Install(args) => run_install(target_opts, &args, json_out).await,
        ExtCommand::Config(args) => run_ext_config(target_opts, args, json_out).await,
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

enum InstallTargetKind {
    LocalPath(PathBuf),
    DirectUrl(String),
    RegistrySpec(String),
}

fn classify_install_target(raw: &str) -> InstallTargetKind {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return InstallTargetKind::DirectUrl(trimmed.to_owned());
    }
    let path = Path::new(trimmed);
    let looks_like_path = path.exists()
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gz") || ext.eq_ignore_ascii_case("tgz"));
    if looks_like_path {
        InstallTargetKind::LocalPath(path.to_path_buf())
    } else {
        InstallTargetKind::RegistrySpec(trimmed.to_owned())
    }
}

async fn run_list(
    target_opts: &TargetOptions,
    interface: Option<&str>,
    connected: Option<bool>,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let extensions = target
        .client
        .extensions()
        .list_filtered(interface, connected)
        .await?;
    if json_out {
        print_json(&json!({ "extensions": extensions }))
    } else {
        print_extensions_table(&extensions);
        Ok(())
    }
}

async fn run_search(
    target_opts: &TargetOptions,
    args: &ExtSearchArgs,
    json_out: bool,
) -> Result<()> {
    let client = RegistryClient::with_insecure_http(target_opts.allow_insecure_http);
    let index = client.fetch_index(&args.registry).await?;
    let matches = RegistryClient::search(&index, args.query.as_deref());
    if json_out {
        print_json(&json!({
            "registry": args.registry,
            "extensions": matches,
        }))
    } else {
        print_registry_search_table(&matches);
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
    match classify_install_target(&args.target) {
        InstallTargetKind::LocalPath(path) => {
            install_from_local_path(target_opts, args, &path, json_out).await
        }
        InstallTargetKind::DirectUrl(url) => {
            install_from_direct_url(target_opts, args, &url, json_out).await
        }
        InstallTargetKind::RegistrySpec(spec) => {
            install_from_registry(target_opts, args, &spec, json_out).await
        }
    }
}

async fn install_from_local_path(
    target_opts: &TargetOptions,
    args: &ExtInstallArgs,
    path: &Path,
    json_out: bool,
) -> Result<()> {
    let pinned_archive_sha = parse_optional_sha256(args.sha256.as_deref(), "--sha256")?;
    let pinned_manifest_sha =
        parse_optional_sha256(args.manifest_sha256.as_deref(), "--manifest-sha256")?;
    let (manifest, manifest_sha256, archive_bytes) = load_bundle_archive(path).await?;
    if let Some(expected_sha) = pinned_archive_sha.as_deref() {
        let actual_sha = host::extension::sha256_hex(&archive_bytes);
        if actual_sha != expected_sha {
            return Err(CliError::InvalidArgument(format!(
                "local bundle '{}' SHA-256 mismatch (expected '{expected_sha}', got '{actual_sha}')",
                path.display()
            )));
        }
    }
    if let Some(expected_manifest) = pinned_manifest_sha.as_deref()
        && manifest_sha256 != expected_manifest
    {
        return Err(CliError::InvalidArgument(format!(
            "local bundle '{}' manifest SHA-256 mismatch (expected '{expected_manifest}', got '{manifest_sha256}')",
            path.display()
        )));
    }
    if !args.yes {
        confirm_install_permissions(&manifest, json_out)?;
    }

    let target = ConnectionTarget::resolve(target_opts)?;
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
            source: ExtensionInstallSource::Blob {
                blob_id: receipt.id,
            },
            expected_manifest_sha256: Some(manifest_sha256),
            enable: !args.disabled,
            replace: args.replace,
        })
        .await?;

    let cli_installed_path = if args.no_cli {
        None
    } else {
        maybe_install_companion_cli_from_archive(
            target_opts,
            target.machine_id.as_ref(),
            &manifest,
            archive_bytes,
        )
        .await?
    };

    finalize_install_outcome(
        &target,
        args,
        &outcome,
        cli_installed_path.as_deref(),
        json_out,
    )
    .await
}

async fn install_from_direct_url(
    target_opts: &TargetOptions,
    args: &ExtInstallArgs,
    url: &str,
    json_out: bool,
) -> Result<()> {
    let expected_sha = parse_optional_sha256(args.sha256.as_deref(), "--sha256")?.ok_or_else(
        || {
            CliError::InvalidArgument(
                "direct URL installation requires --sha256 <64-char-hex-sha256> to verify archive integrity"
                    .to_owned(),
            )
        },
    )?;
    let expected_manifest_sha256 =
        parse_optional_sha256(args.manifest_sha256.as_deref(), "--manifest-sha256")?;
    if !args.yes {
        confirm_prompt(
            &format!(
                "Download and install extension bundle from '{url}' (sha256={expected_sha})? [y/N]: "
            ),
            json_out,
        )?;
    }

    let target = ConnectionTarget::resolve(target_opts)?;
    let outcome = target
        .client
        .extensions()
        .install(&ExtensionInstallRequest {
            source: ExtensionInstallSource::Url {
                url: url.to_owned(),
                expected_archive_sha256: expected_sha,
            },
            expected_manifest_sha256,
            enable: !args.disabled,
            replace: args.replace,
        })
        .await?;
    finalize_install_outcome(&target, args, &outcome, None, json_out).await
}

async fn install_from_registry(
    target_opts: &TargetOptions,
    args: &ExtInstallArgs,
    spec: &str,
    json_out: bool,
) -> Result<()> {
    let pinned_archive_sha = parse_optional_sha256(args.sha256.as_deref(), "--sha256")?;
    let pinned_manifest_sha =
        parse_optional_sha256(args.manifest_sha256.as_deref(), "--manifest-sha256")?;

    let target = ConnectionTarget::resolve(target_opts)?;
    let status = target.client.status().await?;
    let server_platform = status.platform.ok_or_else(|| {
        CliError::InvalidArgument(
            "target server did not advertise its platform target in status(); use a direct URL or local bundle"
                .to_owned(),
        )
    })?;

    let registry_client = RegistryClient::with_insecure_http(target_opts.allow_insecure_http);
    let index: ExtensionRegistryIndex = registry_client.fetch_index(&args.registry).await?;
    let entry: &RegistryExtensionEntry = RegistryClient::resolve_entry(&index, spec)?;
    let bundle = entry.bundles.get(&server_platform).ok_or_else(|| {
        let available: Vec<&str> = entry.bundles.keys().map(String::as_str).collect();
        CliError::InvalidArgument(format!(
            "extension '{}@{}' has no bundle for server platform '{server_platform}' (available: [{}])",
            entry.id,
            entry.version,
            available.join(", ")
        ))
    })?;
    if let Some(expected_sha) = pinned_archive_sha.as_deref()
        && bundle.sha256.to_ascii_lowercase() != expected_sha
    {
        return Err(CliError::InvalidArgument(format!(
            "registry bundle for '{}@{}' ({server_platform}) SHA-256 '{}' does not match pinned --sha256 '{expected_sha}'",
            entry.id, entry.version, bundle.sha256
        )));
    }
    let expected_manifest_sha256 = match (pinned_manifest_sha, bundle.manifest_sha256.as_deref()) {
        (Some(pinned), Some(reg_sha)) if reg_sha.to_ascii_lowercase() != pinned => {
            return Err(CliError::InvalidArgument(format!(
                "registry bundle for '{}@{}' manifest SHA-256 '{reg_sha}' does not match pinned --manifest-sha256 '{pinned}'",
                entry.id, entry.version
            )));
        }
        (Some(pinned), _) => Some(pinned),
        (None, reg) => reg.map(str::to_ascii_lowercase),
    };

    if !args.yes {
        if json_out || !is_interactive_tty() {
            return Err(CliError::InvalidArgument(
                "refusing to install extension without --yes in non-interactive or --json mode; inspect permissions and pass --yes to confirm"
                    .to_owned(),
            ));
        }
        print_registry_permissions_card(entry, &server_platform, &bundle.url);
        confirm_prompt(
            &format!(
                "Install extension '{}' v{} with these permissions? [y/N]: ",
                entry.id, entry.version
            ),
            json_out,
        )?;
    }

    let source = resolve_registry_install_source(&registry_client, &target, entry, bundle).await?;

    let outcome = target
        .client
        .extensions()
        .install(&ExtensionInstallRequest {
            source,
            expected_manifest_sha256,
            enable: !args.disabled,
            replace: args.replace,
        })
        .await?;

    let cli_installed_path = if args.no_cli {
        None
    } else {
        maybe_install_companion_cli_from_registry(
            &registry_client,
            target_opts,
            target.machine_id.as_ref(),
            entry,
        )
        .await?
    };

    finalize_install_outcome(
        &target,
        args,
        &outcome,
        cli_installed_path.as_deref(),
        json_out,
    )
    .await
}

async fn resolve_registry_install_source(
    registry_client: &RegistryClient,
    target: &ConnectionTarget,
    entry: &RegistryExtensionEntry,
    bundle: &proto::RegistryArtifact,
) -> Result<ExtensionInstallSource> {
    let lower = bundle.url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        // Remote HTTP(S) registry: instruct `oms` to download and verify directly (zero client upload).
        return Ok(ExtensionInstallSource::Url {
            url: bundle.url.clone(),
            expected_archive_sha256: bundle.sha256.clone(),
        });
    }
    // Local/offline mirror (`file://` or filesystem `registry.json`): verify SHA-256 locally
    // and upload to `oms` via the Blob Plane so air-gapped installs work end-to-end.
    let bytes = registry_client
        .download_verified_artifact(bundle, 256 * 1024 * 1024)
        .await?;
    let receipt = target
        .client
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some(format!("{}.tar.gz", entry.id)),
            Bytes::from(bytes),
        ))
        .await?;
    Ok(ExtensionInstallSource::Blob {
        blob_id: receipt.id,
    })
}

fn parse_optional_sha256(raw: Option<&str>, flag: &str) -> Result<Option<String>> {
    let Some(val) = raw.map(str::trim) else {
        return Ok(None);
    };
    if !is_valid_sha256_hex(val) {
        return Err(CliError::InvalidArgument(format!(
            "invalid {flag} '{val}' (expected 64 hexadecimal characters)"
        )));
    }
    Ok(Some(val.to_ascii_lowercase()))
}

fn supervised_lifecycle(
    summary: &ExtensionSummary,
) -> (Option<ExtensionRuntimeState>, &[String], Option<&str>) {
    match &summary.management {
        ExtensionManagement::Supervised {
            state,
            missing_config,
            last_error,
            ..
        } => (
            Some(*state),
            missing_config.as_slice(),
            last_error.as_deref(),
        ),
        ExtensionManagement::External { .. } => (None, &[], None),
    }
}

async fn finalize_install_outcome(
    target: &ConnectionTarget,
    args: &ExtInstallArgs,
    outcome: &ExtensionInstallResult,
    cli_installed_path: Option<&Path>,
    json_out: bool,
) -> Result<()> {
    let (state, _, _) = supervised_lifecycle(&outcome.extension);
    if state == Some(ExtensionRuntimeState::NeedsConfig)
        && !json_out
        && !args.yes
        && !args.disabled
        && is_interactive_tty()
    {
        let mode = detect_color_mode();
        let verb = if outcome.replaced {
            "Replaced"
        } else {
            "Installed"
        };
        let version = outcome.extension.version.as_deref().unwrap_or("unknown");
        println!(
            "{}",
            success_badge(
                &format!(
                    "{verb} extension '{}' v{version} — configuration required before startup.",
                    outcome.extension.id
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
                        outcome.extension.id,
                        cli_path.display()
                    ),
                    mode
                )
            );
        }
        if run_config_wizard(&target.client, outcome.extension.id.as_str())
            .await?
            .is_none()
        {
            println!(
                "{}",
                warning_badge(
                    &format!(
                        "Extension '{}' remains in needs_config. Run `om ext config {}` to finish setup.",
                        outcome.extension.id, outcome.extension.id
                    ),
                    mode
                )
            );
        }
        return Ok(());
    }
    render_install_outcome(outcome, cli_installed_path, json_out)
}

fn render_install_outcome(
    outcome: &ExtensionInstallResult,
    cli_installed_path: Option<&Path>,
    json_out: bool,
) -> Result<()> {
    if json_out {
        return print_json(&json!({
            "extension": outcome.extension,
            "replaced": outcome.replaced,
            "cli_installed_path": cli_installed_path,
        }));
    }
    let mode = detect_color_mode();
    let verb = if outcome.replaced {
        "Replaced"
    } else {
        "Installed"
    };
    let (state, missing_config, last_error) = supervised_lifecycle(&outcome.extension);
    let version = outcome.extension.version.as_deref().unwrap_or("unknown");
    let state_str = state.map_or("external", ExtensionRuntimeState::as_str);
    println!(
        "{}",
        success_badge(
            &format!(
                "{verb} extension '{}' v{version} (state: {state_str}, connected: {})",
                outcome.extension.id, outcome.extension.connected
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
                    outcome.extension.id,
                    cli_path.display()
                ),
                mode
            )
        );
    }
    if state == Some(ExtensionRuntimeState::NeedsConfig) {
        let missing = if missing_config.is_empty() {
            "required fields".to_owned()
        } else {
            missing_config.join(", ")
        };
        println!(
            "{}",
            warning_badge(
                &format!(
                    "Extension '{}' requires configuration ({missing}) before starting. Run `om ext config {}`.",
                    outcome.extension.id, outcome.extension.id
                ),
                mode
            )
        );
    }
    if let Some(err) = last_error {
        println!("{}", warning_badge(err, mode));
    }
    Ok(())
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
        let (state, missing_config, last_error) = supervised_lifecycle(&summary);
        let state_str = state.map_or("external", ExtensionRuntimeState::as_str);
        println!(
            "{}",
            success_badge(
                &format!(
                    "{verb} extension '{}' (state: {state_str}, connected: {})",
                    summary.id, summary.connected
                ),
                mode
            )
        );
        if state == Some(ExtensionRuntimeState::NeedsConfig) {
            let missing = if missing_config.is_empty() {
                "required fields".to_owned()
            } else {
                missing_config.join(", ")
            };
            println!(
                "{}",
                warning_badge(
                    &format!(
                        "Extension '{}' requires configuration ({missing}) before starting. Run `om ext config {}`.",
                        summary.id, summary.id
                    ),
                    mode
                )
            );
        }
        if let Some(err) = last_error {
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
        let (manifest, manifest_sha256, bytes) = tokio::task::spawn_blocking(move || {
            let (manifest, manifest_sha256) = read_manifest_with_sha256_from_tar_gz(&bytes)?;
            host::Result::Ok((manifest, manifest_sha256, bytes))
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
    confirm_prompt(
        &format!(
            "Install extension '{}' v{} with these permissions? [y/N]: ",
            manifest.extension.id, manifest.extension.version
        ),
        json_out,
    )
}

fn confirm_prompt(prompt: &str, json_out: bool) -> Result<()> {
    if json_out || !is_interactive_tty() {
        return Err(CliError::InvalidArgument(
            "refusing to install extension without --yes in non-interactive or --json mode; pass --yes to confirm"
                .to_owned(),
        ));
    }
    print!("{prompt}");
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

async fn maybe_install_companion_cli_from_archive(
    target_opts: &TargetOptions,
    machine_id: Option<&MachineId>,
    manifest: &ExtensionManifest,
    archive_bytes: Bytes,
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
    let now_ms = current_unix_ms();
    let dest = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        let cli_bytes = extract_file_from_tar_gz(&archive_bytes, &cli_rel, MAX_COMPANION_CLI_BYTES)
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

async fn maybe_install_companion_cli_from_registry(
    registry_client: &RegistryClient,
    target_opts: &TargetOptions,
    machine_id: Option<&MachineId>,
    entry: &RegistryExtensionEntry,
) -> Result<Option<PathBuf>> {
    let client_platform = current_platform_target();
    let Some(artifact) = entry.cli.get(&client_platform) else {
        return Ok(None);
    };
    let cli_bytes = registry_client
        .download_verified_artifact(artifact, MAX_COMPANION_CLI_BYTES)
        .await?;
    let layout = ClientLayout::new(&target_opts.cli_dir);
    let cache = ExtensionCliCache::from_layout(&layout);
    let scope = binding_scope_key(machine_id);
    let ext_id = entry.id.clone();
    let version = entry.version.clone();
    let now_ms = current_unix_ms();
    let dest = tokio::task::spawn_blocking(move || {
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
