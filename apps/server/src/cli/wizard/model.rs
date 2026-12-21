// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Interactive "Inference First" LLM provider, single-track credential, model catalog selection,
//! and optional live connectivity verification sub-flow for `oms init`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use gateway::protocol::normalize_http_base_url;
use host::theme::{ColorMode, accent};
use indicatif::{ProgressBar, ProgressStyle};
use oracle::{
    CatalogModel, CatalogProvider, DEFAULT_PROBE_TIMEOUT, ModelCatalog, ProbeReport, WireProtocol,
};

use crate::assembly::assemble_oracle_with_overlay;
use crate::config::{DaemonConfig, ProviderEntry};
use crate::env::{EnvSource, SecretEnvOverlay, custom_provider_env_var, is_valid_env_key};
use crate::error::{Result, ServerError};

const POPULAR_PROVIDER_IDS: &[&str] = &[
    "anthropic",
    "openai",
    "google",
    "deepseek",
    "openrouter",
    "minimax",
    "minimax-cn",
    "volcengine",
    "zhipuai",
    "xai",
    "groq",
    "mistral",
];

/// Result produced by [`run_model_setup`] to merge into `InitParams`.
#[derive(Clone)]
pub(super) struct ModelSetupOutcome {
    /// Selected default model (`"<provider>/<model>"` or preserved fallback `"default"`).
    pub default_model: String,
    /// Optional custom `[oracle.providers.<id>]` entry written into `config.toml` (zero plaintext secrets).
    pub custom_provider: Option<(String, ProviderEntry)>,
    /// Newly entered static API keys staged for atomic `0600 <data-dir>/secrets.env` persistence.
    pub secret_entries: BTreeMap<String, String>,
    /// `true` when the live connectivity probe succeeded for the selected target.
    pub probe_verified: bool,
}

impl fmt::Debug for ModelSetupOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelSetupOutcome")
            .field("default_model", &self.default_model)
            .field("custom_provider", &self.custom_provider)
            .field(
                "secret_keys",
                &self.secret_entries.keys().collect::<Vec<_>>(),
            )
            .field("probe_verified", &self.probe_verified)
            .finish()
    }
}

#[derive(Clone)]
struct ModelSelection {
    default_model: String,
    custom_provider: Option<(String, ProviderEntry)>,
    secret_entries: BTreeMap<String, String>,
}

impl fmt::Debug for ModelSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelSelection")
            .field("default_model", &self.default_model)
            .field("custom_provider", &self.custom_provider)
            .field(
                "secret_keys",
                &self.secret_entries.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

const MANUAL_MODEL_SENTINEL: &str = "__manual__";
const SELECT_MAX_ROWS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProviderChoice {
    Catalog(String),
    Custom,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialChoice {
    ReuseExisting,
    EnterNew,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeRecovery {
    Reconfigure,
    Retry,
    ContinueAnyway,
}

/// Runs the interactive Provider -> Credential -> Model -> Optional Connectivity Probe flow.
pub(super) async fn run_model_setup(
    base: &DaemonConfig,
    secrets: &SecretEnvOverlay,
    mode: ColorMode,
) -> Result<ModelSetupOutcome> {
    let catalog = ModelCatalog::builtin();

    loop {
        let choice = prompt_provider_choice(&catalog, secrets)?;
        let selection = match choice {
            ProviderChoice::Skip => {
                cliclack::log::info(
                    "Skipped model setup. You can export provider API keys or run `oms config probe` later.",
                )?;
                return Ok(ModelSetupOutcome {
                    default_model: base.kernel.default_model.clone(),
                    custom_provider: None,
                    secret_entries: BTreeMap::new(),
                    probe_verified: false,
                });
            }
            ProviderChoice::Catalog(provider_id) => {
                configure_catalog_provider(&catalog, &provider_id, secrets)?
            }
            ProviderChoice::Custom => configure_custom_provider()?,
        };

        let should_probe = cliclack::confirm("Verify connection now?")
            .initial_value(true)
            .interact()?;
        if !should_probe {
            return Ok(ModelSetupOutcome {
                default_model: selection.default_model,
                custom_provider: selection.custom_provider,
                secret_entries: selection.secret_entries,
                probe_verified: false,
            });
        }

        if let Some(verified) = run_probe_recovery_loop(
            base,
            secrets,
            &selection.default_model,
            selection.custom_provider.as_ref(),
            &selection.secret_entries,
            mode,
        )
        .await?
        {
            return Ok(ModelSetupOutcome {
                default_model: selection.default_model,
                custom_provider: selection.custom_provider,
                secret_entries: selection.secret_entries,
                probe_verified: verified,
            });
        }
    }
}

fn prompt_provider_choice(
    catalog: &ModelCatalog,
    secrets: &SecretEnvOverlay,
) -> Result<ProviderChoice> {
    let detected = secrets.provider_statuses(catalog);
    let mut seen = BTreeSet::new();
    let mut select = cliclack::select("Select LLM provider (↑/↓ scroll · type to filter)")
        .filter_mode()
        .max_rows(SELECT_MAX_ROWS);

    for status in &detected {
        seen.insert(status.provider_id.clone());
        let model_count = catalog
            .provider(&status.provider_id)
            .map_or(0, |p| p.models.len());
        let label = format!("✓ {} ({})", status.provider_name, status.provider_id);
        let hint = format!(
            "{} ({}) · {} models",
            status.env_var,
            status.source.as_str(),
            model_count
        );
        select = select.item(
            ProviderChoice::Catalog(status.provider_id.clone()),
            label,
            hint,
        );
    }

    for &popular_id in POPULAR_PROVIDER_IDS {
        if seen.contains(popular_id) {
            continue;
        }
        if let Some(provider) = catalog.provider(popular_id) {
            seen.insert(provider.id.clone());
            select = add_catalog_provider_item(select, provider);
        }
    }

    select = select.item(
        ProviderChoice::Custom,
        "Custom OpenAI-Compatible / Local Endpoint",
        "Ollama, vLLM, LM Studio, LiteLLM, or private API gateway",
    );
    select = select.item(
        ProviderChoice::Skip,
        "Skip model setup for now",
        "Keep default_model and configure providers later",
    );

    for provider in catalog.providers() {
        if seen.contains(&provider.id) {
            continue;
        }
        select = add_catalog_provider_item(select, provider);
    }

    Ok(select.interact()?)
}

fn add_catalog_provider_item(
    select: cliclack::Select<ProviderChoice>,
    provider: &CatalogProvider,
) -> cliclack::Select<ProviderChoice> {
    let env_hint = provider.primary_env_var().unwrap_or("no API key required");
    let label = format!("{} ({})", provider.name, provider.id);
    let hint = format!("{env_hint} · {} models", provider.models.len());
    select.item(ProviderChoice::Catalog(provider.id.clone()), label, hint)
}

fn configure_catalog_provider(
    catalog: &ModelCatalog,
    provider_id: &str,
    secrets: &SecretEnvOverlay,
) -> Result<ModelSelection> {
    let provider = catalog.provider(provider_id).ok_or_else(|| {
        ServerError::InvalidArgument(format!("unknown catalog provider '{provider_id}'"))
    })?;

    let mut secret_entries = BTreeMap::new();
    let existing = provider.env.iter().find_map(|var| {
        secrets
            .lookup_with_source(var)
            .map(|(_, source)| (var.as_str(), source))
    });

    match (existing, provider.primary_env_var()) {
        (Some((matched_var, source)), _) => {
            let (reuse_label, reuse_hint, new_label, new_hint) = match source {
                EnvSource::Process => (
                    format!("Use {matched_var} from environment"),
                    "Recommended",
                    "Enter a new API key",
                    "Saved to secrets.env (overrides environment variable)",
                ),
                EnvSource::SecretsFile | EnvSource::Staged => (
                    format!("Keep saved {matched_var}"),
                    "From secrets.env",
                    "Replace saved API key",
                    "Updates secrets.env",
                ),
            };
            let choice = cliclack::select(format!("Credentials for {}", provider.name))
                .initial_value(CredentialChoice::ReuseExisting)
                .item(CredentialChoice::ReuseExisting, reuse_label, reuse_hint)
                .item(CredentialChoice::EnterNew, new_label, new_hint)
                .interact()?;
            if choice == CredentialChoice::EnterNew {
                let api_key = prompt_required_api_key(&provider.name)?;
                secret_entries.insert(matched_var.to_owned(), api_key);
            }
        }
        (None, Some(primary_var)) => {
            let api_key = prompt_required_api_key(&provider.name)?;
            secret_entries.insert(primary_var.to_owned(), api_key);
        }
        (None, None) => {}
    }

    let model_id = prompt_catalog_model(provider)?;
    let qualified = format!("{}/{model_id}", provider.id);
    Ok(ModelSelection {
        default_model: qualified,
        custom_provider: None,
        secret_entries,
    })
}

fn configure_custom_provider() -> Result<ModelSelection> {
    let provider_id: String = cliclack::input("Custom provider ID")
        .default_input("custom")
        .validate(|raw: &String| {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || !trimmed
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
            {
                Err("Use non-empty ASCII letters, digits, '-' or '_' (e.g. ollama, litellm)")
            } else {
                Ok(())
            }
        })
        .interact()?;
    let provider_id = provider_id.trim().to_owned();

    let protocol = cliclack::select("API protocol")
        .initial_value(WireProtocol::OpenAiChat)
        .item(
            WireProtocol::OpenAiChat,
            "OpenAI-compatible (Chat Completions)",
            "Ollama, vLLM, LM Studio, LiteLLM, DeepSeek, Qwen",
        )
        .item(
            WireProtocol::OpenAiResponses,
            "OpenAI Responses",
            "Native OpenAI reasoning endpoints",
        )
        .item(
            WireProtocol::Anthropic,
            "Anthropic Messages",
            "Claude-compatible gateways",
        )
        .item(
            WireProtocol::Gemini,
            "Google Gemini",
            "Gemini-compatible gateways",
        )
        .interact()?;

    let base_url: String = cliclack::input("Provider base URL")
        .placeholder("http://127.0.0.1:11434/v1")
        .validate(|raw: &String| normalize_http_base_url(raw.trim()).map(|_| ()))
        .interact()?;
    let base_url = normalize_http_base_url(base_url.trim())
        .map_err(|err| ServerError::Validation(err.to_string()))?;

    let env_var = custom_provider_env_var(&provider_id);
    let raw_key =
        cliclack::password("API key (optional; press Enter for local endpoints like Ollama)")
            .mask('•')
            .allow_empty()
            .interact()?;

    let mut secret_entries = BTreeMap::new();
    let api_key_ref = if raw_key.trim().is_empty() {
        None
    } else {
        if !is_valid_env_key(&env_var) {
            return Err(ServerError::Validation(format!(
                "derived invalid env var '{env_var}' for provider '{provider_id}'"
            )));
        }
        secret_entries.insert(env_var.clone(), raw_key.trim().to_owned());
        Some(format!("${{{env_var}}}"))
    };

    let model_id: String = cliclack::input("Default model ID served by this endpoint")
        .placeholder("qwen3:32b")
        .validate(|raw: &String| {
            if raw.trim().is_empty() {
                Err("Model ID cannot be empty")
            } else {
                Ok(())
            }
        })
        .interact()?;
    let model_id = model_id.trim().to_owned();

    let entry = ProviderEntry {
        protocol,
        base_url,
        api_key: api_key_ref,
        headers: BTreeMap::new(),
        models: BTreeMap::new(),
    };
    let qualified = format!("{provider_id}/{model_id}");
    Ok(ModelSelection {
        default_model: qualified,
        custom_provider: Some((provider_id, entry)),
        secret_entries,
    })
}

fn prompt_required_api_key(provider_name: &str) -> Result<String> {
    let key = cliclack::password(format!("Enter {provider_name} API key"))
        .mask('•')
        .validate(|raw: &String| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err("API key cannot be empty")
            } else if trimmed.contains('\n') || trimmed.contains('\r') {
                Err("API key must be a single line")
            } else {
                Ok(())
            }
        })
        .interact()?;
    Ok(key.trim().to_owned())
}

fn prompt_catalog_model(provider: &CatalogProvider) -> Result<String> {
    let models = ordered_catalog_models(provider);
    if models.is_empty() {
        return prompt_manual_model_id(&provider.name);
    }

    let mut select = cliclack::select(format!(
        "Select default model for {} (↑/↓ scroll · type to filter)",
        provider.name
    ))
    .filter_mode()
    .max_rows(SELECT_MAX_ROWS);
    for (id, model) in &models {
        select = select.item((*id).to_owned(), *id, format_model_hint(model));
    }
    select = select.item(
        MANUAL_MODEL_SENTINEL.to_owned(),
        "Enter model ID manually...",
        "Use a model ID not listed above",
    );

    let picked = select.interact()?;
    if picked == MANUAL_MODEL_SENTINEL {
        prompt_manual_model_id(&provider.name)
    } else {
        Ok(picked)
    }
}

fn prompt_manual_model_id(provider_name: &str) -> Result<String> {
    let raw: String = cliclack::input(format!("Enter model ID for {provider_name}"))
        .validate(|val: &String| {
            if val.trim().is_empty() {
                Err("Model ID cannot be empty")
            } else {
                Ok(())
            }
        })
        .interact()?;
    Ok(raw.trim().to_owned())
}

async fn run_probe_recovery_loop(
    base: &DaemonConfig,
    secrets: &SecretEnvOverlay,
    target_model: &str,
    custom_provider: Option<&(String, ProviderEntry)>,
    staged_entries: &BTreeMap<String, String>,
    mode: ColorMode,
) -> Result<Option<bool>> {
    let mut probe_cfg = base.clone();
    if let Some((id, entry)) = custom_provider {
        probe_cfg.oracle.providers.insert(id.clone(), entry.clone());
    }
    let overlay = secrets.with_staged(staged_entries);

    loop {
        match run_probe_with_spinner(&probe_cfg, &overlay, target_model, DEFAULT_PROBE_TIMEOUT)
            .await
        {
            Ok(report) => {
                let detail = if report.reply_preview.is_empty() {
                    format!(
                        "Connected to {}/{} ({} ms)",
                        report.provider, report.model, report.latency_ms
                    )
                } else {
                    format!(
                        "Connected to {}/{} ({} ms · reply: \"{}\")",
                        report.provider, report.model, report.latency_ms, report.reply_preview
                    )
                };
                cliclack::log::success(accent(&detail, mode))?;
                return Ok(Some(true));
            }
            Err(err) => {
                cliclack::log::error(format!("Connectivity probe failed: {err}"))?;
                let recovery = cliclack::select("How would you like to proceed?")
                    .initial_value(ProbeRecovery::Reconfigure)
                    .item(
                        ProbeRecovery::Reconfigure,
                        "Change API key, provider, or model",
                        "Return to provider selection",
                    )
                    .item(
                        ProbeRecovery::Retry,
                        "Retry connectivity probe",
                        "Re-test the same model and credentials",
                    )
                    .item(
                        ProbeRecovery::ContinueAnyway,
                        "Continue anyway",
                        "Save configuration without live verification",
                    )
                    .interact()?;
                match recovery {
                    ProbeRecovery::Reconfigure => return Ok(None),
                    ProbeRecovery::Retry => {}
                    ProbeRecovery::ContinueAnyway => return Ok(Some(false)),
                }
            }
        }
    }
}

async fn run_probe_with_spinner(
    config: &DaemonConfig,
    overlay: &SecretEnvOverlay,
    model: &str,
    timeout: Duration,
) -> Result<ProbeReport> {
    let spinner = ProgressBar::new_spinner();
    let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
        .unwrap_or_else(|_| ProgressStyle::default_spinner())
        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"]);
    spinner.set_style(style);
    spinner.enable_steady_tick(Duration::from_millis(80));
    spinner.set_message(format!("Probing {model}..."));

    let outcome = async {
        let assembled = assemble_oracle_with_overlay(config, overlay)?;
        assembled
            .router
            .probe_model(model, timeout)
            .await
            .map_err(ServerError::Kernel)
    }
    .await;

    spinner.finish_and_clear();
    outcome
}

/// Orders catalog models for picker display: active (non-deprecated) tool-capable models first,
/// deterministically sorted by model ID.
#[must_use]
pub(super) fn ordered_catalog_models(provider: &CatalogProvider) -> Vec<(&str, &CatalogModel)> {
    let has_active = provider.models.values().any(|m| !m.deprecated);
    let mut entries: Vec<(&str, &CatalogModel)> = provider
        .models
        .iter()
        .filter(|(_, m)| !has_active || !m.deprecated)
        .map(|(id, m)| (id.as_str(), m))
        .collect();
    entries.sort_by(|(id_a, a), (id_b, b)| {
        a.deprecated
            .cmp(&b.deprecated)
            .then_with(|| b.supports_tool_call.cmp(&a.supports_tool_call))
            .then_with(|| id_a.cmp(id_b))
    });
    entries
}

/// Formats a compact capability hint for a [`CatalogModel`] (e.g. `"200K ctx · reasoning · tools"`).
#[must_use]
pub(super) fn format_model_hint(model: &CatalogModel) -> String {
    let ctx = model.spec.max_context_tokens;
    let ctx_label = if ctx >= 1_000_000 {
        let tenths = ctx / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M ctx", tenths / 10)
        } else {
            format!("{}.{}M ctx", tenths / 10, tenths % 10)
        }
    } else if ctx >= 1_000 {
        format!("{}K ctx", ctx / 1_000)
    } else {
        format!("{ctx} ctx")
    };

    let mut parts = vec![ctx_label];
    if model.supports_reasoning {
        parts.push("reasoning".to_owned());
    }
    if model.supports_tool_call {
        parts.push("tools".to_owned());
    }
    if model.spec.supports_mime("image/png") {
        parts.push("vision".to_owned());
    }
    parts.join(" · ")
}
