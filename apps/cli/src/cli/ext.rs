// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `om ext` hot-pluggable extension lifecycle console (`list`, `search`, `inspect`, `tree`,
//! `install`, `config`, `rollback`, `lock`, `trust`, `remove`, `enable`, `disable`, `reload`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use clap::{Args, Subcommand, ValueEnum};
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
    ContractId, ExtensionDependencyGraph, ExtensionDependencyNode, ExtensionId,
    ExtensionInstallResult, ExtensionLockfile, ExtensionManagement, ExtensionManifest,
    ExtensionPermissions, ExtensionRuntimeState, ExtensionSummary, ExtensionTrustAddRequest,
    ExtensionTrustStore, MachineId, OFFICIAL_PUBLISHER, PackageId, PermissionDiff, TrustedKeyRole,
    current_platform_target,
};
use sdk::{DEFAULT_REGISTRY_URL, RegistryClient};
use serde_json::json;

use crate::cli::ext_cache::{ExtensionCliCache, binding_scope_key};
use crate::cli::ext_config::{ExtConfigArgs, run_config_wizard, run_ext_config};
use crate::cli::ui::{
    print_extension_detail, print_extension_graph, print_extension_permissions_card,
    print_extensions_table, print_json, print_permission_diff_card,
    print_registry_permissions_card, print_registry_search_table, print_trust_store,
};
use crate::env::{OMACHINE_EXT_REGISTRY, detect_color_mode};
use crate::error::{CliError, Result};
use crate::layout::ClientLayout;
use crate::target::{ConnectionTarget, TargetOptions};

const MAX_COMPANION_CLI_BYTES: u64 = 128 * 1024 * 1024;

/// Arguments for `om ext search`.
#[derive(Debug, Clone, Args)]
pub struct ExtSearchArgs {
    /// Optional case-insensitive substring matching package, name, description, or provided contracts.
    pub query: Option<String>,
    /// Static `registry.json` URL or local file path (defaults to official release registry).
    #[arg(long, env = OMACHINE_EXT_REGISTRY, default_value = DEFAULT_REGISTRY_URL)]
    pub registry: String,
    /// Explicitly allow unsigned local dev registries when connected to a paired server.
    #[arg(long)]
    pub allow_unsigned: bool,
}

/// Arguments for `om ext install`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Args)]
pub struct ExtInstallArgs {
    /// Extension package (`omachine/mcp`, `mcp`, `acme/foo@0.1.0`), HTTPS `.tar.gz` URL, or local bundle path.
    pub target: String,
    /// Optional explicit local mount `ExtensionId` (`--as workspace-gpu`) enabling multi-instance installs.
    #[arg(long = "as")]
    pub as_id: Option<String>,
    /// Static `registry.json` URL or local file path used when installing by registry package.
    #[arg(long, env = OMACHINE_EXT_REGISTRY, default_value = DEFAULT_REGISTRY_URL)]
    pub registry: String,
    /// Expected 64-char hex SHA-256 of the `.tar.gz` archive (required for direct URL installs).
    #[arg(long)]
    pub sha256: Option<String>,
    /// Optional 64-char hex SHA-256 of `extension.toml` verified on the server before activation.
    #[arg(long)]
    pub manifest_sha256: Option<String>,
    /// Optional trusted Ed25519 key identifier verifying a direct URL or detached bundle signature.
    #[arg(long)]
    pub key_id: Option<String>,
    /// Optional Base64URL-no-pad Ed25519 detached signature accompanying `--key-id`.
    #[arg(long)]
    pub signature: Option<String>,
    /// Skip interactive confirmation prompt (required in non-TTY scripts; does NOT auto-approve permission escalations).
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Explicitly approve elevated permissions during `--replace` upgrades (bound to `manifest_sha256`).
    #[arg(long)]
    pub approve_permissions: bool,
    /// Explicitly allow unsigned local dev bundles/registries under `Strict` trust policy.
    #[arg(long)]
    pub allow_unsigned: bool,
    /// Replace an existing installed extension mounted at the same instance ID.
    #[arg(long)]
    pub replace: bool,
    /// Explicitly permit replacing an existing mount ID with a different `PackageId`.
    #[arg(long)]
    pub replace_package: bool,
    /// Explicitly permit downgrading to a lower `SemVer` version during `--replace`.
    #[arg(long)]
    pub allow_downgrade: bool,
    /// Permit installing even when declared `[contracts].requires` are not yet satisfied.
    #[arg(long)]
    pub allow_missing_deps: bool,
    /// Do not auto-install unsatisfied `[contracts].requires` providers from the registry.
    #[arg(long)]
    pub no_deps: bool,
    /// Skip copying private `data/` into the pre-upgrade rollback snapshot (for huge datasets).
    #[arg(long)]
    pub skip_data_snapshot: bool,
    /// Bypass reverse-dependency breaking-contract warnings during `--replace`.
    #[arg(long)]
    pub force: bool,
    /// Install without enabling/starting the extension process.
    #[arg(long)]
    pub disabled: bool,
    /// Do not install the optional companion `om-<id>` CLI helper locally.
    #[arg(long)]
    pub no_cli: bool,
}

/// Subcommands under `om ext lock`.
#[derive(Debug, Subcommand)]
pub enum ExtLockCommand {
    /// Export the server's authoritative `extensions.lock` JSON to stdout or `--output <path>`.
    Export {
        /// Optional destination path (prints to stdout when omitted).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Synchronize a target server's installed extensions to match a saved `extensions.lock` file.
    Sync(ExtLockSyncArgs),
}

/// CLI arguments for `om ext lock sync`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Args)]
pub struct ExtLockSyncArgs {
    /// Path to the `extensions.lock` file to apply.
    #[arg(default_value = "extensions.lock")]
    pub file: PathBuf,
    /// Optional fallback static `registry.json` URL/path for entries without `source_url` or companion CLIs.
    #[arg(long, env = OMACHINE_EXT_REGISTRY, default_value = DEFAULT_REGISTRY_URL)]
    pub registry: String,
    /// Remove supervised extensions on the target server that are absent from `extensions.lock`.
    #[arg(long)]
    pub prune: bool,
    /// Explicitly allow unsigned registries/entries during local dev sync.
    #[arg(long)]
    pub allow_unsigned: bool,
    /// Skip interactive confirmation prompt.
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Do not install companion `om-<id>` CLIs locally.
    #[arg(long)]
    pub no_cli: bool,
}

/// CLI role enum mirroring [`TrustedKeyRole`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TrustKeyRoleArg {
    /// Allowed to sign publisher bundles and companion CLIs for authorized `publishers`.
    Publisher,
    /// Allowed to sign `registry.json` catalogs (and bundles for authorized `publishers`).
    Registry,
}

impl From<TrustKeyRoleArg> for TrustedKeyRole {
    fn from(arg: TrustKeyRoleArg) -> Self {
        match arg {
            TrustKeyRoleArg::Publisher => Self::Publisher,
            TrustKeyRoleArg::Registry => Self::Registry,
        }
    }
}

/// Subcommands under `om ext trust`.
#[derive(Debug, Subcommand)]
pub enum ExtTrustCommand {
    /// List trusted Ed25519 verifying keys and persisted registry sequence watermarks.
    List,
    /// Add or update a trusted Ed25519 verifying key on the server.
    Add {
        /// Unique key identifier (e.g. `omachine-release-2026`).
        #[arg(long)]
        key_id: String,
        /// Base64URL-no-pad 32-byte Ed25519 verifying public key.
        #[arg(long, allow_hyphen_values = true)]
        public_key: String,
        /// Authorized publisher scope(s) (`*` or publisher slug like `omachine`, `acme`; repeatable).
        #[arg(long = "publisher", required = true)]
        publishers: Vec<String>,
        /// Authorized signing role (`publisher` or `registry`).
        #[arg(long, value_enum, default_value = "publisher")]
        role: TrustKeyRoleArg,
        /// Optional human-readable operator label.
        #[arg(long)]
        label: Option<String>,
    },
    /// Remove a trusted Ed25519 key by `key_id`.
    Remove {
        /// Key identifier to remove.
        key_id: String,
    },
}

/// Subcommands under `om ext`.
#[derive(Debug, Subcommand)]
pub enum ExtCommand {
    /// List all supervised and external/remote extensions with live connectivity and versioned interfaces.
    List {
        /// Optional interface filter (`workspace`, `workspace@1`, or `workspace@1.0`).
        #[arg(long)]
        interface: Option<String>,
        /// Filter to only currently connected (`--connected true`) or offline (`--connected false`) extensions.
        #[arg(long)]
        connected: Option<bool>,
    },
    /// Search published extensions in a static `registry.json` catalog.
    Search(ExtSearchArgs),
    /// Inspect an extension's manifest, contracts, permissions, rollback availability, and `stderr` tail.
    Inspect {
        /// Extension identifier (e.g. `mcp`).
        id: String,
    },
    /// Display the live extension dependency graph and deterministic topological boot order.
    Tree,
    /// Audit permissions and hot-install an extension from a registry package, HTTPS URL, or local bundle.
    Install(Box<ExtInstallArgs>),
    /// Inspect, interactively configure, update, or test an extension's declarative `[config]` settings.
    Config(ExtConfigArgs),
    /// Atomically roll back a supervised extension to its committed `.last-good/` 4-in-1 snapshot.
    Rollback {
        /// Extension identifier to roll back.
        id: String,
        /// Bypass reverse-dependency breaking-contract checks.
        #[arg(long)]
        force: bool,
    },
    /// Export or apply reproducible `extensions.lock` snapshots across hosts.
    Lock {
        #[command(subcommand)]
        command: ExtLockCommand,
    },
    /// Manage the server's Ed25519 supply-chain trust ring (`<data-dir>/extensions/trust.json`).
    Trust {
        #[command(subcommand)]
        command: ExtTrustCommand,
    },
    /// Stop, uninstall, and wipe an extension's server bundle, state, slots, secrets, and local CLI.
    Remove {
        /// Extension identifier to remove.
        id: String,
        /// Keep any locally installed `<cli-dir>/extensions/om-<id>` companion binary.
        #[arg(long)]
        keep_cli: bool,
        /// Bypass reverse-dependency protection when other enabled extensions depend on this extension.
        #[arg(long)]
        force: bool,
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
        /// Bypass reverse-dependency protection when other enabled extensions depend on this extension.
        #[arg(long)]
        force: bool,
    },
    /// Restart an enabled extension, resetting crash backoff and rotating its ephemeral token.
    Reload {
        /// Extension identifier.
        id: String,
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
        ExtCommand::Tree => run_tree(target_opts, json_out).await,
        ExtCommand::Install(args) => run_install(target_opts, &args, json_out).await,
        ExtCommand::Config(args) => run_ext_config(target_opts, args, json_out).await,
        ExtCommand::Rollback { id, force } => run_rollback(target_opts, &id, force, json_out).await,
        ExtCommand::Lock { command } => run_lock(target_opts, command, json_out).await,
        ExtCommand::Trust { command } => run_trust(target_opts, command, json_out).await,
        ExtCommand::Remove {
            id,
            keep_cli,
            force,
        } => run_remove(target_opts, &id, keep_cli, force, json_out).await,
        ExtCommand::Enable { id } => {
            run_toggle(target_opts, &id, ToggleOp::Enable, false, json_out).await
        }
        ExtCommand::Disable { id, force } => {
            run_toggle(target_opts, &id, ToggleOp::Disable, force, json_out).await
        }
        ExtCommand::Reload { id } => {
            run_toggle(target_opts, &id, ToggleOp::Reload, false, json_out).await
        }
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
        || trimmed.starts_with('/')
        || trimmed.starts_with("~/")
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
    let index = if let Ok(target) = ConnectionTarget::resolve(target_opts)
        && let Ok(trust) = target.client.extensions().trust_list().await
    {
        fetch_and_record_verified_registry_index(
            &client,
            &target,
            &args.registry,
            &trust,
            args.allow_unsigned,
        )
        .await?
    } else {
        client.fetch_index(&args.registry).await?
    };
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

async fn run_tree(target_opts: &TargetOptions, json_out: bool) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let view = target.client.extensions().graph().await?;
    if json_out {
        print_json(&view)
    } else {
        print_extension_graph(&view);
        Ok(())
    }
}

async fn run_rollback(
    target_opts: &TargetOptions,
    id: &str,
    force: bool,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let result = target.client.extensions().rollback(id, force).await?;
    if json_out {
        return print_json(&result);
    }
    let mode = detect_color_mode();
    let data_note = if result.restored_data {
        ", data/ restored"
    } else {
        ""
    };
    println!(
        "{}",
        success_badge(
            &format!(
                "Rolled back extension '{}' from v{} to v{} ({} state key(s){data_note})",
                result.extension.id,
                result.previous_version,
                result.restored_version,
                result.restored_state_keys
            ),
            mode
        )
    );
    Ok(())
}

async fn run_trust(
    target_opts: &TargetOptions,
    command: ExtTrustCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match command {
        ExtTrustCommand::List => {
            let store = target.client.extensions().trust_list().await?;
            if json_out {
                print_json(&store)
            } else {
                print_trust_store(&store);
                Ok(())
            }
        }
        ExtTrustCommand::Add {
            key_id,
            public_key,
            publishers,
            role,
            label,
        } => {
            let record = target
                .client
                .extensions()
                .trust_add(&ExtensionTrustAddRequest {
                    key_id,
                    public_key,
                    publishers: publishers.into_iter().collect(),
                    role: role.into(),
                    label,
                })
                .await?;
            if json_out {
                print_json(&json!({ "key": record }))
            } else {
                let mode = detect_color_mode();
                println!(
                    "{}",
                    success_badge(
                        &format!(
                            "Trusted Ed25519 key '{}' (role: {:?}, publishers: {}).",
                            record.key_id,
                            record.role,
                            record
                                .publishers
                                .iter()
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        mode
                    )
                );
                Ok(())
            }
        }
        ExtTrustCommand::Remove { key_id } => {
            let removed = target.client.extensions().trust_remove(&key_id).await?;
            if json_out {
                print_json(&json!({ "key_id": key_id, "removed": removed }))
            } else {
                let mode = detect_color_mode();
                if removed {
                    println!(
                        "{}",
                        success_badge(&format!("Removed trusted key '{key_id}'."), mode)
                    );
                } else {
                    println!(
                        "{}",
                        warning_badge(&format!("Trusted key '{key_id}' was not found."), mode)
                    );
                }
                Ok(())
            }
        }
    }
}

async fn run_lock(
    target_opts: &TargetOptions,
    command: ExtLockCommand,
    json_out: bool,
) -> Result<()> {
    match command {
        ExtLockCommand::Export { output } => {
            let target = ConnectionTarget::resolve(target_opts)?;
            let lockfile = target.client.extensions().lockfile().await?;
            if let Some(path) = output {
                let pretty = serde_json::to_string_pretty(&lockfile).map_err(|err| {
                    CliError::Config(format!("failed serializing lockfile: {err}"))
                })?;
                tokio::fs::write(&path, format!("{pretty}\n")).await?;
                if json_out {
                    print_json(&json!({
                        "path": path,
                        "extensions": lockfile.extensions.len(),
                    }))
                } else {
                    let mode = detect_color_mode();
                    println!(
                        "{}",
                        success_badge(
                            &format!(
                                "Exported {} extension(s) to '{}'.",
                                lockfile.extensions.len(),
                                path.display()
                            ),
                            mode
                        )
                    );
                    Ok(())
                }
            } else {
                print_json(&lockfile)
            }
        }
        ExtLockCommand::Sync(args) => run_lock_sync(target_opts, &args, json_out).await,
    }
}

#[allow(clippy::too_many_lines)]
async fn run_lock_sync(
    target_opts: &TargetOptions,
    args: &ExtLockSyncArgs,
    json_out: bool,
) -> Result<()> {
    let file = args.file.as_path();
    let registry_url = args.registry.as_str();
    let prune = args.prune;
    let allow_unsigned = args.allow_unsigned;
    let yes = args.yes;
    let no_cli = args.no_cli;
    let raw = tokio::fs::read_to_string(file).await.map_err(|err| {
        CliError::InvalidArgument(format!("cannot read lockfile '{}': {err}", file.display()))
    })?;
    let lockfile: ExtensionLockfile = serde_json::from_str(&raw).map_err(|err| {
        CliError::InvalidArgument(format!("invalid lockfile '{}': {err}", file.display()))
    })?;
    lockfile.validate().map_err(CliError::InvalidArgument)?;

    if !yes {
        confirm_prompt(
            &format!(
                "Synchronize {} extension(s) from '{}'{}? [y/N]: ",
                lockfile.extensions.len(),
                file.display(),
                if prune {
                    " (with --prune removing unlisted extensions)"
                } else {
                    ""
                }
            ),
            json_out,
        )?;
    }

    let target = ConnectionTarget::resolve(target_opts)?;
    let status = target.client.status().await?;
    let server_platform = status.platform.unwrap_or_else(|| lockfile.platform.clone());
    let trust = target.client.extensions().trust_list().await?;
    let current = target.client.extensions().list().await?;
    let current_by_id: BTreeMap<ExtensionId, ExtensionSummary> =
        current.into_iter().map(|s| (s.id.clone(), s)).collect();

    // Order lockfile entries topologically so providers install before dependents.
    let ordered_entries = order_lockfile_entries(&lockfile);
    let registry_client = RegistryClient::with_insecure_http(target_opts.allow_insecure_http);
    let mut cached_index: Option<ExtensionRegistryIndex> = None;

    let mut applied = Vec::new();
    let mut pruned = Vec::new();

    for entry in &ordered_entries {
        let already_exact = current_by_id.get(&entry.id).is_some_and(|cur| {
            cur.package.as_ref() == Some(&entry.package)
                && cur.version.as_deref() == Some(entry.version.as_str())
        });
        if already_exact {
            if let Some(cur) = current_by_id.get(&entry.id)
                && let ExtensionManagement::Supervised { enabled, .. } = cur.management
                && enabled != entry.enabled
            {
                if entry.enabled {
                    let _ = target.client.extensions().enable(entry.id.as_str()).await?;
                } else {
                    let _ = target
                        .client
                        .extensions()
                        .disable_with_force(entry.id.as_str(), true)
                        .await?;
                }
                applied.push(format!("{}@{} (toggled)", entry.id, entry.version));
            }
            continue;
        }

        let (source, key_id, signature) = if let (Some(url), Some(sha)) =
            (entry.source_url.as_ref(), entry.archive_sha256.as_ref())
        {
            (
                ExtensionInstallSource::Url {
                    url: url.clone(),
                    expected_archive_sha256: sha.clone(),
                },
                entry.key_id.clone(),
                entry.signature.clone(),
            )
        } else {
            let index = ensure_verified_registry_index(
                &mut cached_index,
                &registry_client,
                &target,
                registry_url,
                &trust,
                allow_unsigned,
            )
            .await?;
            let reg_spec = format!("{}@{}", entry.package, entry.version);
            let reg_entry = RegistryClient::resolve_entry(index, &reg_spec)?;
            let bundle = reg_entry.bundles.get(&server_platform).ok_or_else(|| {
                CliError::InvalidArgument(format!(
                    "locked extension '{reg_spec}' has no bundle for platform '{server_platform}'"
                ))
            })?;
            let src = resolve_registry_install_source(&registry_client, &target, reg_entry, bundle)
                .await?;
            (src, bundle.key_id.clone(), bundle.signature.clone())
        };

        let is_replace = current_by_id.contains_key(&entry.id);
        let outcome = target
            .client
            .extensions()
            .install(&ExtensionInstallRequest {
                source,
                id: Some(entry.id.clone()),
                expected_manifest_sha256: Some(entry.manifest_sha256.clone()),
                key_id,
                signature,
                enable: entry.enabled,
                replace: is_replace,
                approve_permissions: is_replace,
                allow_unsigned,
                allow_downgrade: is_replace,
                allow_missing_deps: false,
                replace_package: is_replace,
                skip_data_snapshot: false,
                force: false,
            })
            .await?;
        if !no_cli
            && let Some(index) = cached_index.as_ref()
            && let Ok(reg_entry) = RegistryClient::resolve_entry(
                index,
                &format!("{}@{}", entry.package, entry.version),
            )
        {
            let _ = maybe_install_companion_cli_from_registry(
                &registry_client,
                target_opts,
                target.machine_id.as_ref(),
                reg_entry,
                &entry.id,
                &trust,
                allow_unsigned,
            )
            .await;
        }
        applied.push(format!("{}@{}", outcome.extension.id, entry.version));
    }

    if prune {
        let locked_ids: BTreeSet<&ExtensionId> =
            lockfile.extensions.iter().map(|e| &e.id).collect();
        // Remove extra supervised extensions in reverse dependency order via live graph.
        let live_graph = target.client.extensions().graph().await?;
        let mut to_prune: Vec<ExtensionId> = live_graph
            .boot_order
            .into_iter()
            .rev()
            .filter(|id| {
                !locked_ids.contains(id)
                    && current_by_id
                        .get(id)
                        .is_some_and(ExtensionSummary::is_supervised)
            })
            .collect();
        for (id, sum) in &current_by_id {
            if sum.is_supervised() && !locked_ids.contains(id) && !to_prune.contains(id) {
                to_prune.push(id.clone());
            }
        }
        for id in to_prune {
            let _ = target
                .client
                .extensions()
                .remove_with_force(id.as_str(), true)
                .await?;
            pruned.push(id.to_string());
        }
    }

    if json_out {
        print_json(&json!({
            "applied": applied,
            "pruned": pruned,
        }))
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(
                &format!(
                    "Lockfile sync complete ({} applied, {} pruned).",
                    applied.len(),
                    pruned.len()
                ),
                mode
            )
        );
        Ok(())
    }
}

fn order_lockfile_entries(lockfile: &ExtensionLockfile) -> Vec<proto::LockedExtensionEntry> {
    let mut by_id: BTreeMap<ExtensionId, proto::LockedExtensionEntry> = lockfile
        .extensions
        .iter()
        .cloned()
        .map(|e| (e.id.clone(), e))
        .collect();
    let nodes: Vec<ExtensionDependencyNode> = lockfile
        .extensions
        .iter()
        .map(|e| ExtensionDependencyNode {
            id: e.id.clone(),
            package: Some(e.package.clone()),
            enabled: true,
            running: false,
            provides: e.provides.clone(),
            requires: e.requires.clone(),
            optional: e.optional.clone(),
        })
        .collect();
    let graph = ExtensionDependencyGraph::build(nodes);
    let mut ordered = Vec::with_capacity(by_id.len());
    if let Ok(topo) = graph.topological_order() {
        for id in topo {
            if let Some(entry) = by_id.remove(&id) {
                ordered.push(entry);
            }
        }
    }
    ordered.extend(by_id.into_values());
    ordered
}

async fn fetch_and_record_verified_registry_index(
    client: &RegistryClient,
    target: &ConnectionTarget,
    registry_url: &str,
    trust: &ExtensionTrustStore,
    allow_unsigned: bool,
) -> Result<ExtensionRegistryIndex> {
    let min_seq = trust.registry_watermarks.get(registry_url).copied();
    let (index, _) = client
        .fetch_verified_index(
            registry_url,
            trust,
            min_seq,
            current_unix_ms(),
            allow_unsigned,
        )
        .await?;
    if index.signature.is_some() && index.sequence > min_seq.unwrap_or(0) {
        let _ = target
            .client
            .extensions()
            .trust_record_watermark(registry_url, index.sequence)
            .await?;
    }
    Ok(index)
}

async fn ensure_verified_registry_index<'a>(
    cache: &'a mut Option<ExtensionRegistryIndex>,
    client: &RegistryClient,
    target: &ConnectionTarget,
    registry_url: &str,
    trust: &ExtensionTrustStore,
    allow_unsigned: bool,
) -> Result<&'a ExtensionRegistryIndex> {
    if cache.is_none() {
        let index = fetch_and_record_verified_registry_index(
            client,
            target,
            registry_url,
            trust,
            allow_unsigned,
        )
        .await?;
        *cache = Some(index);
    }
    cache
        .as_ref()
        .ok_or_else(|| CliError::Config("missing cached registry index".to_owned()))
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

fn resolve_target_extension_id(
    explicit_as: Option<&str>,
    package: &PackageId,
) -> Result<ExtensionId> {
    if let Some(raw) = explicit_as {
        Ok(ExtensionId::new(raw.trim())?)
    } else {
        package
            .default_extension_id()
            .map_err(CliError::InvalidArgument)
    }
}

struct UpgradePermissionCheck<'a> {
    ext_id: &'a ExtensionId,
    new_perms: &'a ExtensionPermissions,
    new_pass_env: &'a [String],
    new_version: &'a str,
    manifest_sha256: Option<&'a str>,
}

async fn check_upgrade_permission_diff(
    target: &ConnectionTarget,
    check: &UpgradePermissionCheck<'_>,
    args: &ExtInstallArgs,
    json_out: bool,
) -> Result<bool> {
    if !args.replace {
        return Ok(args.approve_permissions);
    }
    let Ok(existing) = target.client.extensions().get(check.ext_id.as_str()).await else {
        return Ok(args.approve_permissions);
    };
    let old_pass_env: &[String] = existing
        .manifest
        .as_ref()
        .map_or(&[], |m| m.runtime.pass_env.as_slice());
    let diff = PermissionDiff::compute(
        &existing.summary.permissions,
        old_pass_env,
        check.new_perms,
        check.new_pass_env,
    );
    if !diff.has_escalation() {
        return Ok(args.approve_permissions);
    }
    if args.approve_permissions {
        return Ok(true);
    }
    let sha_display = check.manifest_sha256.unwrap_or("<manifest-sha256>");
    if json_out || !is_interactive_tty() {
        return Err(CliError::InvalidArgument(format!(
            "upgrade of '{}' requests elevated permissions ({}); re-run with --approve-permissions --manifest-sha256 {sha_display}",
            check.ext_id,
            diff.escalation_summary().join("; ")
        )));
    }
    let from_ver = existing.summary.version.as_deref().unwrap_or("unknown");
    print_permission_diff_card(
        check.ext_id,
        from_ver,
        check.new_version,
        &diff,
        sha_display,
    );
    confirm_prompt(
        &format!(
            "Approve elevated permissions for '{}'? [y/N]: ",
            check.ext_id
        ),
        json_out,
    )?;
    Ok(true)
}

#[allow(clippy::too_many_lines)]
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

    let instance_id =
        resolve_target_extension_id(args.as_id.as_deref(), &manifest.extension.package)?;
    let new_perms = manifest
        .bind_permissions(&instance_id)
        .map_err(CliError::InvalidArgument)?;

    if !args.yes {
        confirm_install_permissions(&manifest, &instance_id, json_out)?;
    }

    let target = ConnectionTarget::resolve(target_opts)?;
    match target.client.status().await {
        Ok(status) => {
            if let Some(server_platform) = status.platform.as_deref()
                && let Err(reason) = manifest.runtime.resolve_server_command(server_platform)
            {
                return Err(CliError::InvalidArgument(format!(
                    "extension '{}' bundle does not support target server platform '{server_platform}': {reason}",
                    manifest.extension.package
                )));
            }
        }
        Err(sdk::GatewayError::Codec(_)) => {}
        Err(err) => return Err(err.into()),
    }

    let approve_permissions = check_upgrade_permission_diff(
        &target,
        &UpgradePermissionCheck {
            ext_id: &instance_id,
            new_perms: &new_perms,
            new_pass_env: &manifest.runtime.pass_env,
            new_version: &manifest.extension.version,
            manifest_sha256: Some(&manifest_sha256),
        },
        args,
        json_out,
    )
    .await?;

    let archive_bytes = Bytes::from(archive_bytes);
    let archive_name = format!("{instance_id}.tar.gz");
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
            id: Some(instance_id.clone()),
            expected_manifest_sha256: Some(manifest_sha256),
            key_id: args.key_id.clone(),
            signature: args.signature.clone(),
            enable: !args.disabled,
            replace: args.replace,
            approve_permissions,
            allow_unsigned: args.allow_unsigned,
            allow_downgrade: args.allow_downgrade,
            allow_missing_deps: args.allow_missing_deps,
            replace_package: args.replace_package,
            skip_data_snapshot: args.skip_data_snapshot,
            force: args.force,
        })
        .await?;

    let cli_installed_path = if args.no_cli {
        None
    } else {
        maybe_install_companion_cli_from_archive(
            target_opts,
            target.machine_id.as_ref(),
            &manifest,
            &instance_id,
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
    let extension_id = args
        .as_id
        .as_deref()
        .map(|raw| ExtensionId::new(raw.trim()))
        .transpose()?;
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
            id: extension_id,
            expected_manifest_sha256,
            key_id: args.key_id.clone(),
            signature: args.signature.clone(),
            enable: !args.disabled,
            replace: args.replace,
            approve_permissions: args.approve_permissions,
            allow_unsigned: args.allow_unsigned,
            allow_downgrade: args.allow_downgrade,
            allow_missing_deps: args.allow_missing_deps,
            replace_package: args.replace_package,
            skip_data_snapshot: args.skip_data_snapshot,
            force: args.force,
        })
        .await?;
    finalize_install_outcome(&target, args, &outcome, None, json_out).await
}

#[allow(clippy::too_many_lines)]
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
    let trust = target.client.extensions().trust_list().await?;
    let registry_client = RegistryClient::with_insecure_http(target_opts.allow_insecure_http);
    let index = fetch_and_record_verified_registry_index(
        &registry_client,
        &target,
        &args.registry,
        &trust,
        args.allow_unsigned,
    )
    .await?;
    let entry: &RegistryExtensionEntry = RegistryClient::resolve_entry(&index, spec)?;
    let instance_id = resolve_target_extension_id(args.as_id.as_deref(), &entry.package)?;

    // Resolve unsatisfied transitive `[contracts].requires` providers from the registry unless `--no-deps`.
    if !args.no_deps && !entry.contracts.requires.is_empty() {
        let installed = target.client.extensions().list().await?;
        let installed_contracts: BTreeSet<ContractId> = installed
            .iter()
            .flat_map(|s| {
                s.provides
                    .iter()
                    .cloned()
                    .chain(s.interfaces.iter().cloned().map(ContractId::Interface))
                    .chain(s.signal_contracts.iter().cloned().map(ContractId::Signal))
            })
            .collect();
        let dep_entries = resolve_missing_registry_deps(&index, entry, &installed_contracts)?;
        for dep in dep_entries {
            let dep_id = dep
                .package
                .default_extension_id()
                .map_err(CliError::InvalidArgument)?;
            install_single_registry_entry(
                &registry_client,
                target_opts,
                &target,
                &trust,
                dep,
                &dep_id,
                &server_platform,
                None,
                None,
                args,
                false,
                json_out,
            )
            .await?;
        }
    }

    let (outcome, cli_installed_path) = install_single_registry_entry(
        &registry_client,
        target_opts,
        &target,
        &trust,
        entry,
        &instance_id,
        &server_platform,
        pinned_archive_sha.as_deref(),
        pinned_manifest_sha.as_deref(),
        args,
        args.replace,
        json_out,
    )
    .await?;

    finalize_install_outcome(
        &target,
        args,
        &outcome,
        cli_installed_path.as_deref(),
        json_out,
    )
    .await
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn install_single_registry_entry(
    registry_client: &RegistryClient,
    target_opts: &TargetOptions,
    target: &ConnectionTarget,
    trust: &ExtensionTrustStore,
    entry: &RegistryExtensionEntry,
    instance_id: &ExtensionId,
    server_platform: &str,
    pinned_archive_sha: Option<&str>,
    pinned_manifest_sha: Option<&str>,
    args: &ExtInstallArgs,
    is_replace: bool,
    json_out: bool,
) -> Result<(ExtensionInstallResult, Option<PathBuf>)> {
    let bundle = entry.bundles.get(server_platform).ok_or_else(|| {
        let available: Vec<&str> = entry.bundles.keys().map(String::as_str).collect();
        CliError::InvalidArgument(format!(
            "extension '{}@{}' has no bundle for server platform '{server_platform}' (available: [{}])",
            entry.package,
            entry.version,
            available.join(", ")
        ))
    })?;
    if let Some(expected_sha) = pinned_archive_sha
        && bundle.sha256.to_ascii_lowercase() != expected_sha
    {
        return Err(CliError::InvalidArgument(format!(
            "registry bundle for '{}@{}' ({server_platform}) SHA-256 '{}' does not match pinned --sha256 '{expected_sha}'",
            entry.package, entry.version, bundle.sha256
        )));
    }
    let expected_manifest_sha256 = match (pinned_manifest_sha, bundle.manifest_sha256.as_deref()) {
        (Some(pinned), Some(reg_sha)) if reg_sha.to_ascii_lowercase() != pinned => {
            return Err(CliError::InvalidArgument(format!(
                "registry bundle for '{}@{}' manifest SHA-256 '{reg_sha}' does not match pinned --manifest-sha256 '{pinned}'",
                entry.package, entry.version
            )));
        }
        (Some(pinned), _) => Some(pinned.to_owned()),
        (None, reg) => reg.map(str::to_ascii_lowercase),
    };

    if !args.yes {
        if json_out || !is_interactive_tty() {
            return Err(CliError::InvalidArgument(
                "refusing to install extension without --yes in non-interactive or --json mode; inspect permissions and pass --yes to confirm"
                    .to_owned(),
            ));
        }
        print_registry_permissions_card(entry, instance_id, server_platform, &bundle.url);
        confirm_prompt(
            &format!(
                "Install extension '{}' v{} as '{instance_id}' with these permissions? [y/N]: ",
                entry.package, entry.version
            ),
            json_out,
        )?;
    }

    let bound_perms = entry
        .permissions
        .bind_permissions(instance_id)
        .map_err(CliError::InvalidArgument)?;
    let approve_permissions = if is_replace {
        check_upgrade_permission_diff(
            target,
            &UpgradePermissionCheck {
                ext_id: instance_id,
                new_perms: &bound_perms,
                new_pass_env: &[],
                new_version: &entry.version,
                manifest_sha256: expected_manifest_sha256.as_deref(),
            },
            args,
            json_out,
        )
        .await?
    } else {
        args.approve_permissions
    };

    let source = resolve_registry_install_source(registry_client, target, entry, bundle).await?;
    let outcome = target
        .client
        .extensions()
        .install(&ExtensionInstallRequest {
            source,
            id: Some(instance_id.clone()),
            expected_manifest_sha256,
            key_id: bundle.key_id.clone().or_else(|| args.key_id.clone()),
            signature: bundle.signature.clone().or_else(|| args.signature.clone()),
            enable: !args.disabled,
            replace: is_replace,
            approve_permissions,
            allow_unsigned: args.allow_unsigned,
            allow_downgrade: args.allow_downgrade,
            allow_missing_deps: args.allow_missing_deps,
            replace_package: args.replace_package,
            skip_data_snapshot: args.skip_data_snapshot,
            force: args.force,
        })
        .await?;

    let cli_installed_path = if args.no_cli {
        None
    } else {
        maybe_install_companion_cli_from_registry(
            registry_client,
            target_opts,
            target.machine_id.as_ref(),
            entry,
            instance_id,
            trust,
            args.allow_unsigned,
        )
        .await?
    };
    Ok((outcome, cli_installed_path))
}

fn resolve_missing_registry_deps<'a>(
    index: &'a ExtensionRegistryIndex,
    root: &'a RegistryExtensionEntry,
    installed_contracts: &BTreeSet<ContractId>,
) -> Result<Vec<&'a RegistryExtensionEntry>> {
    let mut satisfied = installed_contracts.clone();
    let mut visiting: BTreeSet<PackageId> = BTreeSet::from([root.package.clone()]);
    let mut planned_pkgs: BTreeSet<PackageId> = BTreeSet::new();
    let mut plan: Vec<&'a RegistryExtensionEntry> = Vec::new();
    collect_missing_deps_dfs(
        index,
        root,
        &mut satisfied,
        &mut visiting,
        &mut planned_pkgs,
        &mut plan,
    )?;
    Ok(plan)
}

fn collect_missing_deps_dfs<'a>(
    index: &'a ExtensionRegistryIndex,
    entry: &'a RegistryExtensionEntry,
    satisfied: &mut BTreeSet<ContractId>,
    visiting: &mut BTreeSet<PackageId>,
    planned_pkgs: &mut BTreeSet<PackageId>,
    plan: &mut Vec<&'a RegistryExtensionEntry>,
) -> Result<()> {
    for req in &entry.contracts.requires {
        if satisfied.iter().any(|p| p.satisfies(req)) {
            continue;
        }
        let provider = select_registry_provider(index, entry, req)?;
        if visiting.contains(&provider.package) {
            return Err(CliError::InvalidArgument(format!(
                "circular dependency detected while resolving contract '{req}' via '{}'",
                provider.package
            )));
        }
        if planned_pkgs.contains(&provider.package) {
            continue;
        }
        visiting.insert(provider.package.clone());
        collect_missing_deps_dfs(index, provider, satisfied, visiting, planned_pkgs, plan)?;
        visiting.remove(&provider.package);
        planned_pkgs.insert(provider.package.clone());
        satisfied.extend(provider.contracts.provides.iter().cloned());
        plan.push(provider);
    }
    Ok(())
}

fn select_registry_provider<'a>(
    index: &'a ExtensionRegistryIndex,
    consumer: &RegistryExtensionEntry,
    req: &ContractId,
) -> Result<&'a RegistryExtensionEntry> {
    if let Some(rec_pkg) = consumer.contracts.recommended_providers.get(req)
        && let Ok(found) = RegistryClient::resolve_entry(index, rec_pkg.as_str())
        && found.contracts.provides.iter().any(|p| p.satisfies(req))
    {
        return Ok(found);
    }
    let providers = RegistryClient::find_providers(index, req);
    match providers.as_slice() {
        [] => Err(CliError::InvalidArgument(format!(
            "extension '{}' requires contract '{req}', but no provider was found in the registry (install one manually or pass --allow-missing-deps)",
            consumer.package
        ))),
        [single] => Ok(single),
        [first, ..] if first.package.publisher() == OFFICIAL_PUBLISHER => Ok(first),
        many => {
            let names: Vec<String> = many.iter().map(|e| e.package.to_string()).collect();
            Err(CliError::InvalidArgument(format!(
                "multiple third-party providers satisfy '{req}' ({}); install your preferred provider first",
                names.join(", ")
            )))
        }
    }
}

async fn resolve_registry_install_source(
    registry_client: &RegistryClient,
    target: &ConnectionTarget,
    entry: &RegistryExtensionEntry,
    bundle: &proto::RegistryArtifact,
) -> Result<ExtensionInstallSource> {
    let lower = bundle.url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Ok(ExtensionInstallSource::Url {
            url: bundle.url.clone(),
            expected_archive_sha256: bundle.sha256.clone(),
        });
    }
    let bytes = registry_client
        .download_verified_artifact(bundle, 256 * 1024 * 1024)
        .await?;
    let receipt = target
        .client
        .blobs()
        .upload(BlobData::new(
            "application/gzip",
            Some(format!("{}.tar.gz", entry.package.name())),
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
) -> (
    Option<ExtensionRuntimeState>,
    &[String],
    &[ContractId],
    Option<&str>,
) {
    match &summary.management {
        ExtensionManagement::Supervised {
            state,
            missing_config,
            missing_dependencies,
            last_error,
            ..
        } => (
            Some(*state),
            missing_config.as_slice(),
            missing_dependencies.as_slice(),
            last_error.as_deref(),
        ),
        ExtensionManagement::External { .. } => (None, &[], &[], None),
    }
}

async fn finalize_install_outcome(
    target: &ConnectionTarget,
    args: &ExtInstallArgs,
    outcome: &ExtensionInstallResult,
    cli_installed_path: Option<&Path>,
    json_out: bool,
) -> Result<()> {
    let (state, _, _, _) = supervised_lifecycle(&outcome.extension);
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
    let (state, missing_config, missing_deps, last_error) =
        supervised_lifecycle(&outcome.extension);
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
    if state == Some(ExtensionRuntimeState::NeedsDependencies) {
        let missing = missing_deps
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "{}",
            warning_badge(
                &format!(
                    "Extension '{}' is waiting on dependency contract(s): {missing}. Run `om ext tree` to inspect.",
                    outcome.extension.id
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
    force: bool,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let outcome = target
        .client
        .extensions()
        .remove_with_force(id, force)
        .await?;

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
    force: bool,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let (verb, summary) = match op {
        ToggleOp::Enable => ("Enabled", target.client.extensions().enable(id).await?),
        ToggleOp::Disable => (
            "Disabled",
            target
                .client
                .extensions()
                .disable_with_force(id, force)
                .await?,
        ),
        ToggleOp::Reload => ("Reloaded", target.client.extensions().reload(id).await?),
    };
    if json_out {
        print_json(&json!({ "extension": summary }))
    } else {
        let mode = detect_color_mode();
        let (state, missing_config, missing_deps, last_error) = supervised_lifecycle(&summary);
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
        if state == Some(ExtensionRuntimeState::NeedsDependencies) {
            let missing = missing_deps
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "{}",
                warning_badge(
                    &format!(
                        "Extension '{}' is waiting on dependency contract(s): {missing}.",
                        summary.id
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

fn confirm_install_permissions(
    manifest: &ExtensionManifest,
    instance_id: &ExtensionId,
    json_out: bool,
) -> Result<()> {
    if json_out || !is_interactive_tty() {
        return Err(CliError::InvalidArgument(
            "refusing to install extension without --yes in non-interactive or --json mode; inspect permissions and pass --yes to confirm"
                .to_owned(),
        ));
    }
    print_extension_permissions_card(manifest, instance_id);
    confirm_prompt(
        &format!(
            "Install extension '{}' v{} as '{instance_id}' with these permissions? [y/N]: ",
            manifest.extension.package, manifest.extension.version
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
    instance_id: &ExtensionId,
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
    let ext_id = instance_id.clone();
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
    instance_id: &ExtensionId,
    trust: &ExtensionTrustStore,
    allow_unsigned: bool,
) -> Result<Option<PathBuf>> {
    let client_platform = current_platform_target();
    if !entry.cli.contains_key(&client_platform) {
        return Ok(None);
    }
    let cli_bytes = registry_client
        .download_verified_cli_artifact(
            entry,
            &client_platform,
            trust,
            allow_unsigned,
            MAX_COMPANION_CLI_BYTES,
        )
        .await?;
    let layout = ClientLayout::new(&target_opts.cli_dir);
    let cache = ExtensionCliCache::from_layout(&layout);
    let scope = binding_scope_key(machine_id);
    let ext_id = instance_id.clone();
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
