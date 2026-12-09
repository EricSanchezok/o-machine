// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Remote model, provider, failover route, `models.dev` catalog, and connectivity probe console:
//! `om model { list | probe | provider | route | catalog }`.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read as _};

use clap::{Args, Subcommand, ValueEnum};
use host::theme::{success_badge, warning_badge};
use proto::identity::FieldPatch;
use sdk::{
    DraftProviderProbe, ModelOverride, OMachineClient, OracleProbeRequest, ProviderPutRequest,
    RoutePutRequest, RouteTarget, WireProtocol,
};
use serde_json::json;
use zeroize::Zeroize;

use crate::cli::ui::{
    print_catalog_models_table, print_catalog_providers_table, print_json, print_models_table,
    print_probe_report, print_provider_detail, print_providers_table, print_routes_table,
};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

/// Subcommands under `om model`.
#[derive(Debug, Subcommand)]
pub enum ModelCommand {
    /// List configured and discovered models exposed by the connected server's `Oracle`.
    List,
    /// Probe live connectivity for a saved model/route or an unsaved draft provider config.
    Probe(ModelProbeArgs),
    /// Manage remote LLM providers (`list`, `inspect`, `add`, `remove`, `reset`).
    Provider {
        /// Provider action to execute.
        #[command(subcommand)]
        command: ModelProviderCommand,
    },
    /// Manage named failover model route aliases (`list`, `set`, `remove`, `reset`).
    Route {
        /// Route action to execute.
        #[command(subcommand)]
        command: ModelRouteCommand,
    },
    /// Browse or refresh the server's `models.dev` metadata catalog (`providers`, `models`, `refresh`).
    Catalog {
        /// Catalog action to execute.
        #[command(subcommand)]
        command: ModelCatalogCommand,
    },
}

/// CLI wire-protocol argument mapping 1:1 to [`WireProtocol`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WireProtocolArg {
    /// `OpenAI` Chat Completions (`/chat/completions`).
    #[value(name = "open_ai_chat", alias = "openai-chat", alias = "openai_chat")]
    OpenAiChat,
    /// `OpenAI` Responses API (`/responses`).
    #[value(
        name = "open_ai_responses",
        alias = "openai-responses",
        alias = "openai_responses"
    )]
    OpenAiResponses,
    /// Anthropic Messages API (`/messages`).
    #[value(name = "anthropic")]
    Anthropic,
    /// Google Gemini `streamGenerateContent` API.
    #[value(name = "gemini")]
    Gemini,
}

impl From<WireProtocolArg> for WireProtocol {
    fn from(value: WireProtocolArg) -> Self {
        match value {
            WireProtocolArg::OpenAiChat => Self::OpenAiChat,
            WireProtocolArg::OpenAiResponses => Self::OpenAiResponses,
            WireProtocolArg::Anthropic => Self::Anthropic,
            WireProtocolArg::Gemini => Self::Gemini,
        }
    }
}

/// CLI arguments for `om model probe`.
#[derive(Args)]
pub struct ModelProbeArgs {
    /// Target model route/ID (e.g. `default`, `openai/gpt-4o-mini`, or raw model ID with draft flags).
    pub model: String,
    /// Probe timeout in seconds (`1..=60`, default `15`).
    #[arg(long, default_value_t = 15)]
    pub timeout_secs: u64,
    /// Draft probe wire protocol (tests an unsaved endpoint without persisting).
    #[arg(long, value_enum)]
    pub protocol: Option<WireProtocolArg>,
    /// Draft probe base URL (`http://` or `https://`).
    #[arg(long)]
    pub base_url: Option<String>,
    /// Draft probe API key (prefer `--api-key-stdin` in shared shells).
    #[arg(long, conflicts_with_all = ["api_key_stdin", "clear_api_key"])]
    pub api_key: Option<String>,
    /// Read the draft probe API key from `stdin`.
    #[arg(long, conflicts_with_all = ["api_key", "clear_api_key"])]
    pub api_key_stdin: bool,
    /// Explicitly send no API key during draft probe even when `--reuse-secrets-from` is set.
    #[arg(long, conflicts_with_all = ["api_key", "api_key_stdin"])]
    pub clear_api_key: bool,
    /// Existing provider ID whose encrypted credentials are reused server-side during draft probe.
    #[arg(long)]
    pub reuse_secrets_from: Option<String>,
    /// Static HTTP header `Name:Value` for draft probe (repeatable).
    #[arg(long = "header")]
    pub headers: Vec<String>,
    /// Sensitive HTTP header `Name:Value` for draft probe (repeatable).
    #[arg(long = "secret-header")]
    pub secret_headers: Vec<String>,
}

impl fmt::Debug for ModelProbeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelProbeArgs")
            .field("model", &self.model)
            .field("timeout_secs", &self.timeout_secs)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("api_key_stdin", &self.api_key_stdin)
            .field("clear_api_key", &self.clear_api_key)
            .field("reuse_secrets_from", &self.reuse_secrets_from)
            .field("headers_count", &self.headers.len())
            .field("secret_headers_count", &self.secret_headers.len())
            .finish()
    }
}

impl Drop for ModelProbeArgs {
    fn drop(&mut self) {
        if let Some(key) = self.api_key.as_mut() {
            key.zeroize();
        }
        for header in &mut self.secret_headers {
            header.zeroize();
        }
    }
}

/// Subcommands under `om model provider`.
#[derive(Debug, Subcommand)]
pub enum ModelProviderCommand {
    /// List all configured, overridden, and tombstoned LLM providers.
    List,
    /// Inspect non-secret configuration, headers, and model overrides for one provider.
    Inspect {
        /// Provider identifier (e.g. `openai`, `anthropic`, `ollama`).
        id: String,
    },
    /// Add or hot-update a remote LLM provider (API keys stored encrypted in `oracle.vault`).
    #[command(visible_aliases = ["set", "put"])]
    Add(ModelProviderAddArgs),
    /// Delete a managed provider or disable (tombstone) a bootstrap (`env`/`config`) provider.
    #[command(visible_aliases = ["delete", "rm"])]
    Remove {
        /// Provider identifier to remove or disable.
        id: String,
    },
    /// Clear runtime overlays/tombstones for a provider, restoring its bootstrap baseline if any.
    Reset {
        /// Provider identifier to reset.
        id: String,
    },
}

/// CLI arguments for `om model provider add`.
#[derive(Args)]
pub struct ModelProviderAddArgs {
    /// Provider identifier (`1..=64` ASCII `[a-zA-Z0-9._-]`, no `/` or `__`).
    pub id: String,
    /// Upstream wire protocol (auto-filled from existing provider or `models.dev` catalog when omitted).
    #[arg(long, value_enum)]
    pub protocol: Option<WireProtocolArg>,
    /// Upstream base URL (`http://` or `https://`; auto-filled from existing provider or catalog when omitted).
    #[arg(long)]
    pub base_url: Option<String>,
    /// API key stored encrypted in `oracle.vault` (prefer `--api-key-stdin` in shared shells).
    #[arg(long, conflicts_with_all = ["api_key_stdin", "clear_api_key"])]
    pub api_key: Option<String>,
    /// Read the API key from `stdin`.
    #[arg(long, conflicts_with_all = ["api_key", "clear_api_key"])]
    pub api_key_stdin: bool,
    /// Explicitly clear the stored/bootstrap API key for this provider.
    #[arg(long, conflicts_with_all = ["api_key", "api_key_stdin"])]
    pub clear_api_key: bool,
    /// Set non-secret static HTTP header `Name:Value` (repeatable; replaces public headers when supplied).
    #[arg(long = "header", conflicts_with = "clear_headers")]
    pub headers: Vec<String>,
    /// Clear all non-secret static HTTP headers.
    #[arg(long, conflicts_with = "headers")]
    pub clear_headers: bool,
    /// Set encrypted secret HTTP header `Name:Value` in `oracle.vault` (repeatable).
    #[arg(long = "secret-header")]
    pub secret_headers: Vec<String>,
    /// Remove an encrypted secret HTTP header by name (repeatable).
    #[arg(long = "clear-secret-header")]
    pub clear_secret_headers: Vec<String>,
    /// Register an explicit model ID under this provider (repeatable; surfaces custom models in `om model list`).
    #[arg(long = "model")]
    pub models: Vec<String>,
    /// Enable or disable this provider without deleting its configuration (`true` or `false`).
    #[arg(long)]
    pub enabled: Option<bool>,
    /// Immediately probe `<id>/<model>` after saving to verify connectivity.
    #[arg(long)]
    pub probe: Option<String>,
}

impl fmt::Debug for ModelProviderAddArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelProviderAddArgs")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("api_key_stdin", &self.api_key_stdin)
            .field("clear_api_key", &self.clear_api_key)
            .field("headers_count", &self.headers.len())
            .field("clear_headers", &self.clear_headers)
            .field("secret_headers_count", &self.secret_headers.len())
            .field("clear_secret_headers", &self.clear_secret_headers)
            .field("models", &self.models)
            .field("enabled", &self.enabled)
            .field("probe", &self.probe)
            .finish()
    }
}

impl Drop for ModelProviderAddArgs {
    fn drop(&mut self) {
        if let Some(key) = self.api_key.as_mut() {
            key.zeroize();
        }
        for header in &mut self.secret_headers {
            header.zeroize();
        }
    }
}

/// Subcommands under `om model route`.
#[derive(Debug, Subcommand)]
pub enum ModelRouteCommand {
    /// List configured failover model route aliases.
    List,
    /// Create or hot-update a named failover route alias.
    Set(ModelRouteSetArgs),
    /// Delete a managed route or disable (tombstone) a `config.toml` route.
    #[command(visible_aliases = ["delete", "rm"])]
    Remove {
        /// Route alias to remove or disable.
        alias: String,
    },
    /// Clear runtime overlays/tombstones for a route alias, restoring `config.toml` baseline if any.
    Reset {
        /// Route alias to reset.
        alias: String,
    },
}

/// CLI arguments for `om model route set`.
#[derive(Debug, Args)]
pub struct ModelRouteSetArgs {
    /// Logical route alias (e.g. `default`, `smart`, `fast`).
    pub alias: String,
    /// Ordered failover target `<provider>/<model>` (repeatable; tried in order).
    #[arg(long = "target", required = true)]
    pub targets: Vec<String>,
}

/// Subcommands under `om model catalog`.
#[derive(Debug, Subcommand)]
pub enum ModelCatalogCommand {
    /// List known LLM providers from the server's `models.dev` catalog.
    Providers {
        /// Optional case-insensitive substring filter matching provider ID or display name.
        #[arg(long)]
        query: Option<String>,
    },
    /// List catalog models for one provider from the server's `models.dev` catalog.
    Models {
        /// Catalog provider ID (e.g. `openai`, `anthropic`, `deepseek`).
        provider: String,
        /// Optional case-insensitive substring filter matching model ID.
        #[arg(long)]
        query: Option<String>,
        /// Include upstream deprecated models.
        #[arg(long)]
        deprecated: bool,
    },
    /// Perform an ETag-conditional refresh of the server's `models.dev` catalog.
    Refresh,
}

/// Executes a `model` subcommand.
pub async fn run_model(
    target_opts: &TargetOptions,
    cmd: ModelCommand,
    json_out: bool,
) -> Result<()> {
    let target = ConnectionTarget::resolve(target_opts)?;
    match cmd {
        ModelCommand::List => {
            let snapshot = target.client.runtime().models().await?;
            if json_out {
                print_json(&snapshot)?;
            } else {
                print_models_table(&snapshot.models, &snapshot.route_aliases);
            }
        }
        ModelCommand::Probe(args) => handle_probe(&target.client, args, json_out).await?,
        ModelCommand::Provider { command } => {
            handle_provider(&target.client, command, json_out).await?;
        }
        ModelCommand::Route { command } => handle_route(&target.client, command, json_out).await?,
        ModelCommand::Catalog { command } => {
            handle_catalog(&target.client, command, json_out).await?;
        }
    }
    Ok(())
}

async fn handle_probe(client: &OMachineClient, args: ModelProbeArgs, json_out: bool) -> Result<()> {
    let has_draft = args.protocol.is_some()
        || args.base_url.is_some()
        || args.api_key.is_some()
        || args.api_key_stdin
        || args.clear_api_key
        || args.reuse_secrets_from.is_some()
        || !args.headers.is_empty()
        || !args.secret_headers.is_empty();

    let draft_provider = if has_draft {
        let existing_src = match args.reuse_secrets_from.as_deref() {
            Some(src) if args.protocol.is_none() || args.base_url.is_none() => {
                Some(client.oracle().provider(src).await?)
            }
            _ => None,
        };
        let protocol = args
            .protocol
            .map(WireProtocol::from)
            .or_else(|| existing_src.as_ref().map(|d| d.summary.protocol))
            .ok_or_else(|| {
                CliError::InvalidArgument(
                    "draft probe requires --protocol (or --reuse-secrets-from an existing provider)"
                        .to_owned(),
                )
            })?;
        let base_url = args
            .base_url
            .clone()
            .or_else(|| existing_src.as_ref().map(|d| d.summary.base_url.clone()))
            .ok_or_else(|| {
                CliError::InvalidArgument(
                    "draft probe requires --base-url (or --reuse-secrets-from an existing provider)"
                        .to_owned(),
                )
            })?;
        let api_key = resolve_api_key_patch(
            args.api_key.as_deref(),
            args.api_key_stdin,
            args.clear_api_key,
        )?;
        let headers = parse_header_kv_list(&args.headers, "--header")?;
        let secret_headers = parse_header_kv_list(&args.secret_headers, "--secret-header")?;
        Some(DraftProviderProbe {
            protocol,
            base_url,
            api_key,
            reuse_secrets_from_provider: args.reuse_secrets_from.clone(),
            headers,
            secret_headers,
        })
    } else {
        None
    };

    let timeout_ms = args.timeout_secs.clamp(1, 60).saturating_mul(1_000);
    let report = client
        .oracle()
        .probe(&OracleProbeRequest {
            model: args.model.clone(),
            timeout_ms: Some(timeout_ms),
            draft_provider,
        })
        .await?;

    if json_out {
        print_json(&report)?;
    } else {
        print_probe_report(&report);
    }
    Ok(())
}

async fn handle_provider(
    client: &OMachineClient,
    cmd: ModelProviderCommand,
    json_out: bool,
) -> Result<()> {
    match cmd {
        ModelProviderCommand::List => {
            let providers = client.oracle().providers().await?;
            if json_out {
                print_json(&json!({ "providers": providers }))?;
            } else {
                print_providers_table(&providers);
            }
        }
        ModelProviderCommand::Inspect { id } => {
            let detail = client.oracle().provider(&id).await?;
            if json_out {
                print_json(&json!({ "provider": detail }))?;
            } else {
                print_provider_detail(&detail);
            }
        }
        ModelProviderCommand::Add(args) => handle_provider_add(client, args, json_out).await?,
        ModelProviderCommand::Remove { id } => {
            let res = client.oracle().delete_provider(&id).await?;
            if json_out {
                print_json(&res)?;
            } else {
                let mode = detect_color_mode();
                if res.disabled_bootstrap {
                    println!(
                        "{}",
                        warning_badge(
                            &format!(
                                "Disabled bootstrap provider '{}' (use `om model provider reset {}` to restore).",
                                res.id, res.id
                            ),
                            mode
                        )
                    );
                } else {
                    println!(
                        "{}",
                        success_badge(&format!("Removed provider '{}'.", res.id), mode)
                    );
                }
            }
        }
        ModelProviderCommand::Reset { id } => {
            let res = client.oracle().reset_provider(&id).await?;
            if json_out {
                print_json(&res)?;
            } else {
                let mode = detect_color_mode();
                match &res.provider {
                    Some(restored) => {
                        println!(
                            "{}",
                            success_badge(
                                &format!(
                                    "Reset provider '{}' to {} baseline.",
                                    res.id, restored.summary.origin
                                ),
                                mode
                            )
                        );
                    }
                    None => {
                        println!(
                            "{}",
                            success_badge(&format!("Cleared managed provider '{}'.", res.id), mode)
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

async fn handle_provider_add(
    client: &OMachineClient,
    args: ModelProviderAddArgs,
    json_out: bool,
) -> Result<()> {
    let req = build_provider_put_request(client, &args).await?;
    let res = client.oracle().put_provider(&req).await?;
    let probe_report = match args.probe.as_deref() {
        Some(model) => {
            let target_model = if model.contains('/') {
                model.to_owned()
            } else {
                format!("{}/{}", args.id, model.trim())
            };
            Some(
                client
                    .oracle()
                    .probe(&OracleProbeRequest {
                        model: target_model,
                        timeout_ms: None,
                        draft_provider: None,
                    })
                    .await?,
            )
        }
        None => None,
    };

    if json_out {
        if let Some(report) = probe_report {
            print_json(&json!({
                "provider": res.provider,
                "created": res.created,
                "probe": report,
            }))?;
        } else {
            print_json(&res)?;
        }
    } else {
        let mode = detect_color_mode();
        let verb = if res.created { "Added" } else { "Updated" };
        println!(
            "{}",
            success_badge(
                &format!("{verb} provider '{}'.", res.provider.summary.id),
                mode
            )
        );
        print_provider_detail(&res.provider);
        if let Some(report) = probe_report {
            println!();
            print_probe_report(&report);
        }
    }
    Ok(())
}

async fn build_provider_put_request(
    client: &OMachineClient,
    args: &ModelProviderAddArgs,
) -> Result<ProviderPutRequest> {
    let existing = if args.protocol.is_none() || args.base_url.is_none() || !args.models.is_empty()
    {
        match client.oracle().provider(&args.id).await {
            Ok(detail) => Some(detail),
            Err(sdk::GatewayError::NotFound(_)) => None,
            Err(err) => return Err(CliError::Gateway(err)),
        }
    } else {
        None
    };

    let catalog_match =
        if (args.protocol.is_none() || args.base_url.is_none()) && existing.is_none() {
            client
                .oracle()
                .catalog_providers(Some(&args.id))
                .await?
                .into_iter()
                .find(|p| p.id == args.id)
        } else {
            None
        };

    let protocol = args
        .protocol
        .map(WireProtocol::from)
        .or_else(|| existing.as_ref().map(|d| d.summary.protocol))
        .or_else(|| catalog_match.as_ref().map(|c| c.protocol))
        .ok_or_else(|| {
            CliError::InvalidArgument(format!(
                "provider '{}' is not in catalog; pass --protocol <open_ai_chat|open_ai_responses|anthropic|gemini>",
                args.id
            ))
        })?;
    let base_url = args
        .base_url
        .clone()
        .or_else(|| existing.as_ref().map(|d| d.summary.base_url.clone()))
        .or_else(|| catalog_match.as_ref().map(|c| c.base_url.clone()))
        .ok_or_else(|| {
            CliError::InvalidArgument(format!(
                "provider '{}' is not in catalog; pass --base-url <https://...>",
                args.id
            ))
        })?;
    let api_key = resolve_api_key_patch(
        args.api_key.as_deref(),
        args.api_key_stdin,
        args.clear_api_key,
    )?;
    let headers = if args.clear_headers {
        Some(BTreeMap::new())
    } else if !args.headers.is_empty() {
        Some(parse_header_kv_list(&args.headers, "--header")?)
    } else {
        None
    };
    let secret_headers =
        parse_secret_header_patches(&args.secret_headers, &args.clear_secret_headers)?;
    let models = merge_cli_model_overrides(existing.map(|d| d.models), &args.models)?;

    Ok(ProviderPutRequest {
        id: args.id.clone(),
        protocol,
        base_url,
        api_key,
        headers,
        secret_headers,
        models,
        enabled: args.enabled,
    })
}

fn parse_secret_header_patches(
    set_specs: &[String],
    clear_keys: &[String],
) -> Result<Option<BTreeMap<String, FieldPatch<String>>>> {
    if set_specs.is_empty() && clear_keys.is_empty() {
        return Ok(None);
    }
    let mut patches = BTreeMap::new();
    for (k, v) in parse_header_kv_list(set_specs, "--secret-header")? {
        patches.insert(k, FieldPatch::Set(v));
    }
    for name in clear_keys {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidArgument(
                "--clear-secret-header cannot be empty".to_owned(),
            ));
        }
        patches.insert(trimmed.to_owned(), FieldPatch::Clear);
    }
    Ok(Some(patches))
}

fn merge_cli_model_overrides(
    existing: Option<BTreeMap<String, ModelOverride>>,
    add_models: &[String],
) -> Result<Option<BTreeMap<String, ModelOverride>>> {
    if add_models.is_empty() {
        return Ok(None);
    }
    let mut map = existing.unwrap_or_default();
    for model_id in add_models {
        let trimmed = model_id.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidArgument(
                "--model cannot be empty".to_owned(),
            ));
        }
        map.entry(trimmed.to_owned()).or_default();
    }
    Ok(Some(map))
}

async fn handle_route(
    client: &OMachineClient,
    cmd: ModelRouteCommand,
    json_out: bool,
) -> Result<()> {
    match cmd {
        ModelRouteCommand::List => {
            let routes = client.oracle().routes().await?;
            if json_out {
                print_json(&json!({ "routes": routes }))?;
            } else {
                print_routes_table(&routes);
            }
        }
        ModelRouteCommand::Set(args) => {
            let mut targets = Vec::with_capacity(args.targets.len());
            for raw in &args.targets {
                let (provider, model) = raw.split_once('/').ok_or_else(|| {
                    CliError::InvalidArgument(format!(
                        "invalid --target '{raw}' (expected '<provider>/<model>')"
                    ))
                })?;
                if provider.trim().is_empty() || model.trim().is_empty() {
                    return Err(CliError::InvalidArgument(format!(
                        "invalid --target '{raw}' (provider and model must be non-empty)"
                    )));
                }
                targets.push(RouteTarget::new(provider.trim(), model.trim()));
            }
            let res = client
                .oracle()
                .put_route(&RoutePutRequest {
                    alias: args.alias,
                    targets,
                })
                .await?;
            if json_out {
                print_json(&res)?;
            } else {
                let mode = detect_color_mode();
                let verb = if res.created { "Created" } else { "Updated" };
                println!(
                    "{}",
                    success_badge(&format!("{verb} route '{}'.", res.route.alias), mode)
                );
            }
        }
        ModelRouteCommand::Remove { alias } => {
            let res = client.oracle().delete_route(&alias).await?;
            if json_out {
                print_json(&res)?;
            } else {
                let mode = detect_color_mode();
                if res.disabled_bootstrap {
                    println!(
                        "{}",
                        warning_badge(
                            &format!(
                                "Disabled config route '{}' (use `om model route reset {}` to restore).",
                                res.alias, res.alias
                            ),
                            mode
                        )
                    );
                } else {
                    println!(
                        "{}",
                        success_badge(&format!("Removed route '{}'.", res.alias), mode)
                    );
                }
            }
        }
        ModelRouteCommand::Reset { alias } => {
            let res = client.oracle().reset_route(&alias).await?;
            if json_out {
                print_json(&res)?;
            } else {
                let mode = detect_color_mode();
                let msg = if res.route.is_some() {
                    format!("Reset route '{}' to config baseline.", res.alias)
                } else {
                    format!("Cleared managed route '{}'.", res.alias)
                };
                println!("{}", success_badge(&msg, mode));
            }
        }
    }
    Ok(())
}

async fn handle_catalog(
    client: &OMachineClient,
    cmd: ModelCatalogCommand,
    json_out: bool,
) -> Result<()> {
    match cmd {
        ModelCatalogCommand::Providers { query } => {
            let providers = client.oracle().catalog_providers(query.as_deref()).await?;
            if json_out {
                print_json(&json!({ "providers": providers }))?;
            } else {
                print_catalog_providers_table(&providers);
            }
        }
        ModelCatalogCommand::Models {
            provider,
            query,
            deprecated,
        } => {
            let models = client
                .oracle()
                .catalog_models(&provider, query.as_deref(), deprecated)
                .await?;
            if json_out {
                print_json(&json!({ "provider": provider, "models": models }))?;
            } else {
                print_catalog_models_table(&provider, &models);
            }
        }
        ModelCatalogCommand::Refresh => {
            let res = client.oracle().refresh_catalog().await?;
            if json_out {
                print_json(&res)?;
            } else {
                let mode = detect_color_mode();
                let msg = if res.updated {
                    format!(
                        "Refreshed models.dev catalog ({} providers · {} models).",
                        res.provider_count, res.model_count
                    )
                } else {
                    format!(
                        "Catalog already up to date ({} providers · {} models).",
                        res.provider_count, res.model_count
                    )
                };
                println!("{}", success_badge(&msg, mode));
            }
        }
    }
    Ok(())
}

fn resolve_api_key_patch(
    inline: Option<&str>,
    from_stdin: bool,
    clear: bool,
) -> Result<FieldPatch<String>> {
    if clear {
        return Ok(FieldPatch::Clear);
    }
    if from_stdin {
        let mut raw = String::new();
        io::stdin().read_to_string(&mut raw)?;
        let trimmed = raw.trim().to_owned();
        raw.zeroize();
        if trimmed.is_empty() {
            return Err(CliError::InvalidArgument(
                "stdin was empty while reading --api-key-stdin".to_owned(),
            ));
        }
        return Ok(FieldPatch::Set(trimmed));
    }
    if let Some(key) = inline {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidArgument(
                "--api-key cannot be empty (use --clear-api-key to remove)".to_owned(),
            ));
        }
        return Ok(FieldPatch::Set(trimmed.to_owned()));
    }
    Ok(FieldPatch::Unchanged)
}

fn parse_header_kv_list(specs: &[String], flag: &str) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for spec in specs {
        let (k, v) = spec.split_once(':').ok_or_else(|| {
            CliError::InvalidArgument(format!(
                "invalid {flag} entry (expected 'Header-Name:Value')"
            ))
        })?;
        let name = k.trim();
        if name.is_empty() {
            return Err(CliError::InvalidArgument(format!(
                "{flag} header name must not be empty"
            )));
        }
        out.insert(name.to_owned(), v.trim().to_owned());
    }
    Ok(out)
}
