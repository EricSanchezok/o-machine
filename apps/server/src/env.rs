// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single authoritative process environment & `0600 secrets.env` registry for `o-machine-server`.
//!
//! Architectural invariants:
//! - This module is the **only** place in `apps/server` that defines environment variable names,
//!   reads `std::env`, or loads/writes `<data-dir>/secrets.env`.
//! - Operational runtime flags (`OMACHINE_*`, `RUST_LOG`) follow `CLI > Process Env > config.toml`.
//! - Static provider credentials obey a single per-instance override track:
//!   **`secrets.env (0600) > ambient Process Env`** so interactive onboarding and future remote
//!   key updates survive restarts even when host shells export older shared keys.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use oracle::ModelCatalog;
use zeroize::Zeroize as _;

use crate::config::schema::{
    DEFAULT_BIND, DEFAULT_LOG_LEVEL, DEFAULT_MODEL, DaemonConfig, LogFormat, StorageSection,
};
use crate::error::{Result, ServerError};
use crate::fs_atomic::write_secret_0600_atomic;
use crate::layout::WORKSPACE_DIR_NAME;

/// Default server home directory (`--data-dir`).
pub const OMACHINE_DATA_DIR: &str = "OMACHINE_DATA_DIR";
/// Explicit path to `config.toml` (`--config`).
pub const OMACHINE_CONFIG: &str = "OMACHINE_CONFIG";
/// Overrides `[server].bind`.
pub const OMACHINE_BIND: &str = "OMACHINE_BIND";
/// Overrides `[server].advertised_endpoints` (comma-separated HTTP(S) URLs).
pub const OMACHINE_ADVERTISED_ENDPOINTS: &str = "OMACHINE_ADVERTISED_ENDPOINTS";
/// Overrides `[storage].backend`.
pub const OMACHINE_STORAGE_BACKEND: &str = "OMACHINE_STORAGE_BACKEND";
/// Overrides `[workspace].dir`.
pub const OMACHINE_WORKSPACE_DIR: &str = "OMACHINE_WORKSPACE_DIR";
/// Overrides `[logging].level` (overridden by `RUST_LOG` when both are set).
pub const OMACHINE_LOG: &str = "OMACHINE_LOG";
/// Standard Rust tracing filter directive (highest-priority log filter override).
pub const RUST_LOG: &str = "RUST_LOG";
/// Overrides `[logging].format` (`pretty`/`compact`/`json`).
pub const OMACHINE_LOG_FORMAT: &str = "OMACHINE_LOG_FORMAT";
/// Overrides `[logging.file].enabled` (`true`/`false`/`1`/`0`).
pub const OMACHINE_LOG_FILE_ENABLED: &str = "OMACHINE_LOG_FILE_ENABLED";
/// Overrides `[kernel].default_model`.
pub const OMACHINE_DEFAULT_MODEL: &str = "OMACHINE_DEFAULT_MODEL";
/// Overrides `[kernel].bot_model` (empty string clears override).
pub const OMACHINE_BOT_MODEL: &str = "OMACHINE_BOT_MODEL";
/// Overrides `[kernel].utility_model` (empty string clears override).
pub const OMACHINE_UTILITY_MODEL: &str = "OMACHINE_UTILITY_MODEL";
/// Overrides `[oracle].discover_from_env` (`true`/`false`/`1`/`0`).
pub const OMACHINE_DISCOVER_FROM_ENV: &str = "OMACHINE_DISCOVER_FROM_ENV";
/// Offline `om-rec-...` Recovery Key consumed by `identity rotate-key`.
pub const OMACHINE_RECOVERY_KEY: &str = "OMACHINE_RECOVERY_KEY";
/// Standard cross-CLI convention disabling ANSI colors when set to any value.
pub const NO_COLOR: &str = "NO_COLOR";

const ENV_HOME: &str = "HOME";
const ENV_USERPROFILE: &str = "USERPROFILE";
const ENV_TERM: &str = "TERM";
const ENV_TERM_PROGRAM: &str = "TERM_PROGRAM";
const ENV_KITTY_WINDOW_ID: &str = "KITTY_WINDOW_ID";
const ENV_GHOSTTY_RESOURCES_DIR: &str = "GHOSTTY_RESOURCES_DIR";
const ENV_WEZTERM_EXECUTABLE: &str = "WEZTERM_EXECUTABLE";
const ENV_TMUX: &str = "TMUX";
const ENV_STY: &str = "STY";

/// Supported inline terminal graphics protocol detected from standard terminal environment vars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalGraphics {
    /// iTerm2 / `WezTerm` inline image protocol (`OSC 1337`).
    ITerm2,
    /// Kitty / Ghostty graphics protocol (`APC G`).
    Kitty,
    /// Universal Unicode half-block fallback (plain SSH, tmux/screen, non-TTY, or `NO_COLOR`).
    UnicodeFallback,
}

/// Static descriptor documenting one environment variable honored by `o-machine-server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvVarSpec {
    /// Exact environment variable name.
    pub name: &'static str,
    /// Owning config section or operational domain.
    pub scope: &'static str,
    /// Effective fallback when unset.
    pub default_hint: &'static str,
    /// When `true`, live inspection (`config env`) masks the value as `[SET]` instead of printing it.
    pub sensitive: bool,
    /// Concise operator description.
    pub description: &'static str,
}

/// Live presence state reported by [`env_status_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvVarStatus {
    /// Variable is not set in the current environment.
    Unset,
    /// Non-sensitive variable is set to the displayed value.
    Set(String),
    /// Sensitive variable is set (value masked for safety).
    SetRedacted,
}

/// Complete, self-documenting registry of every environment variable read by `o-machine-server`.
pub const ENV_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: OMACHINE_DATA_DIR,
        scope: "host",
        default_hint: "~/.o-machine",
        sensitive: false,
        description: "Root server home directory (identity/, data/, logs/, workspace/, config.toml)",
    },
    EnvVarSpec {
        name: OMACHINE_CONFIG,
        scope: "host",
        default_hint: "<data-dir>/config.toml",
        sensitive: false,
        description: "Explicit path to operator config.toml",
    },
    EnvVarSpec {
        name: OMACHINE_BIND,
        scope: "[server]",
        default_hint: DEFAULT_BIND,
        sensitive: false,
        description: "TCP socket address to bind",
    },
    EnvVarSpec {
        name: OMACHINE_ADVERTISED_ENDPOINTS,
        scope: "[server]",
        default_hint: "http://<bound-addr>",
        sensitive: false,
        description: "Comma-separated public/LAN HTTP(S) endpoints advertised in QR tickets",
    },
    EnvVarSpec {
        name: OMACHINE_STORAGE_BACKEND,
        scope: "[storage]",
        default_hint: "in_memory",
        sensitive: false,
        description: "Persistence backend selector (currently: in_memory)",
    },
    EnvVarSpec {
        name: OMACHINE_WORKSPACE_DIR,
        scope: "[workspace]",
        default_hint: WORKSPACE_DIR_NAME,
        sensitive: false,
        description: "Isolated cloud agent workspace directory (relative to data-dir or absolute)",
    },
    EnvVarSpec {
        name: OMACHINE_LOG,
        scope: "[logging]",
        default_hint: DEFAULT_LOG_LEVEL,
        sensitive: false,
        description: "Tracing EnvFilter directive (overridden by RUST_LOG when set)",
    },
    EnvVarSpec {
        name: RUST_LOG,
        scope: "[logging]",
        default_hint: "<OMACHINE_LOG>",
        sensitive: false,
        description: "Standard Rust tracing filter directive (highest-priority log filter)",
    },
    EnvVarSpec {
        name: OMACHINE_LOG_FORMAT,
        scope: "[logging]",
        default_hint: "pretty",
        sensitive: false,
        description: "Diagnostic log output format (pretty | compact | json)",
    },
    EnvVarSpec {
        name: OMACHINE_LOG_FILE_ENABLED,
        scope: "[logging.file]",
        default_hint: "false",
        sensitive: false,
        description: "Enable non-blocking rolling log files under logs/ (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_DEFAULT_MODEL,
        scope: "[kernel]",
        default_hint: DEFAULT_MODEL,
        sensitive: false,
        description: "Primary model route/ID for Foreground inference & compaction",
    },
    EnvVarSpec {
        name: OMACHINE_BOT_MODEL,
        scope: "[kernel]",
        default_hint: "<default_model>",
        sensitive: false,
        description: "Dedicated model route/ID for specialist Bots (empty clears override)",
    },
    EnvVarSpec {
        name: OMACHINE_UTILITY_MODEL,
        scope: "[kernel]",
        default_hint: "<default_model>",
        sensitive: false,
        description: "Lightweight utility model route/ID (empty clears override)",
    },
    EnvVarSpec {
        name: OMACHINE_DISCOVER_FROM_ENV,
        scope: "[oracle]",
        default_hint: "true",
        sensitive: false,
        description: "Auto-discover LLM providers from vendor API key env vars (true | false)",
    },
    EnvVarSpec {
        name: OMACHINE_RECOVERY_KEY,
        scope: "identity",
        default_hint: "<unset>",
        sensitive: true,
        description: "Offline cold Recovery Key (om-rec-...) used exclusively by identity rotate-key",
    },
    EnvVarSpec {
        name: NO_COLOR,
        scope: "terminal",
        default_hint: "<unset>",
        sensitive: false,
        description: "Disables ANSI colors and rounded styling when set (https://no-color.org)",
    },
];

/// Reads a UTF-8 environment variable from the live process environment.
#[must_use]
pub fn process_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Returns `true` when `NO_COLOR` is present in the process environment.
#[must_use]
pub fn is_no_color_set() -> bool {
    std::env::var_os(NO_COLOR).is_some()
}

/// Detects inline terminal graphics capability for crisp 1:1 QR rendering.
#[must_use]
pub fn detect_terminal_graphics(is_tty: bool) -> TerminalGraphics {
    detect_terminal_graphics_from(is_tty, |key| std::env::var(key).ok())
}

/// Pure testable variant of [`detect_terminal_graphics`] accepting an injectable env lookup.
#[must_use]
pub fn detect_terminal_graphics_from(
    is_tty: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> TerminalGraphics {
    if !is_tty || lookup(NO_COLOR).is_some() {
        return TerminalGraphics::UnicodeFallback;
    }
    // Terminal multiplexers strip or mangle raw inline image escape sequences unless
    // passthrough is explicitly configured; prefer clean Unicode half-blocks inside them.
    if lookup(ENV_TMUX).is_some() || lookup(ENV_STY).is_some() {
        return TerminalGraphics::UnicodeFallback;
    }

    let term_program = lookup(ENV_TERM_PROGRAM)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let term = lookup(ENV_TERM).unwrap_or_default().to_ascii_lowercase();

    if term_program == "iterm.app"
        || term_program == "wezterm"
        || lookup(ENV_WEZTERM_EXECUTABLE).is_some()
    {
        return TerminalGraphics::ITerm2;
    }
    if term_program == "ghostty"
        || term == "xterm-ghostty"
        || term == "xterm-kitty"
        || lookup(ENV_GHOSTTY_RESOURCES_DIR).is_some()
        || lookup(ENV_KITTY_WINDOW_ID).is_some()
    {
        return TerminalGraphics::Kitty;
    }
    TerminalGraphics::UnicodeFallback
}

/// Returns `true` when `RUST_LOG` is explicitly set in the process environment.
#[must_use]
pub fn has_rust_log() -> bool {
    std::env::var_os(RUST_LOG).is_some()
}

/// Resolves the default host data directory (`$HOME/.o-machine`, `$USERPROFILE/.o-machine`, or `.o-machine`).
#[must_use]
pub fn default_data_dir() -> PathBuf {
    std::env::var_os(ENV_HOME)
        .or_else(|| std::env::var_os(ENV_USERPROFILE))
        .map_or_else(
            || PathBuf::from(".o-machine"),
            |home| PathBuf::from(home).join(".o-machine"),
        )
}

/// Captures live status for every entry in [`ENV_SPECS`] (masking sensitive values).
#[must_use]
pub fn env_status_snapshot() -> Vec<(&'static EnvVarSpec, EnvVarStatus)> {
    env_status_snapshot_from(process_var)
}

/// Pure testable variant of [`env_status_snapshot`] using an injectable lookup closure.
#[must_use]
pub fn env_status_snapshot_from(
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static EnvVarSpec, EnvVarStatus)> {
    ENV_SPECS
        .iter()
        .map(|spec| {
            let status = match lookup(spec.name) {
                None => EnvVarStatus::Unset,
                Some(_) if spec.sensitive => EnvVarStatus::SetRedacted,
                Some(val) => EnvVarStatus::Set(val),
            };
            (spec, status)
        })
        .collect()
}

/// Applies all config-level environment overrides (`OMACHINE_*` and `RUST_LOG`) from the live process.
pub fn apply_process_env_overrides(cfg: &mut DaemonConfig) -> Result<()> {
    apply_env_overrides_from(cfg, process_var)
}

/// Applies config-level environment overrides using an injectable `lookup` closure.
///
/// For log filtering, `RUST_LOG` overrides `OMACHINE_LOG` so `config validate`, `config show`,
/// and `logging::init_daemon_logging` always agree on the exact effective `logging.level`.
pub fn apply_env_overrides_from(
    cfg: &mut DaemonConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if let Some(bind) = lookup(OMACHINE_BIND) {
        bind.trim().clone_into(&mut cfg.server.bind);
    }
    if let Some(endpoints) = lookup(OMACHINE_ADVERTISED_ENDPOINTS) {
        cfg.server.advertised_endpoints = endpoints
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(backend) = lookup(OMACHINE_STORAGE_BACKEND) {
        cfg.storage = StorageSection::from_backend_name(&backend)
            .map_err(|msg| ServerError::Config(format!("{OMACHINE_STORAGE_BACKEND}: {msg}")))?;
    }
    if let Some(ws_dir) = lookup(OMACHINE_WORKSPACE_DIR) {
        cfg.workspace.dir = PathBuf::from(ws_dir.trim());
    }
    if let Some(level) = lookup(OMACHINE_LOG) {
        level.trim().clone_into(&mut cfg.logging.level);
    }
    if let Some(rust_log) = lookup(RUST_LOG) {
        let trimmed = rust_log.trim();
        if !trimmed.is_empty() {
            trimmed.clone_into(&mut cfg.logging.level);
        }
    }
    if let Some(fmt) = lookup(OMACHINE_LOG_FORMAT) {
        cfg.logging.format = LogFormat::parse(&fmt)
            .map_err(|msg| ServerError::Config(format!("{OMACHINE_LOG_FORMAT}: {msg}")))?;
    }
    if let Some(enabled) = lookup(OMACHINE_LOG_FILE_ENABLED) {
        cfg.logging.file.enabled = parse_env_bool(OMACHINE_LOG_FILE_ENABLED, &enabled)?;
    }
    if let Some(model) = lookup(OMACHINE_DEFAULT_MODEL) {
        model.trim().clone_into(&mut cfg.kernel.default_model);
    }
    if let Some(bot_model) = lookup(OMACHINE_BOT_MODEL) {
        let trimmed = bot_model.trim();
        cfg.kernel.bot_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(utility_model) = lookup(OMACHINE_UTILITY_MODEL) {
        let trimmed = utility_model.trim();
        cfg.kernel.utility_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(raw_bool) = lookup(OMACHINE_DISCOVER_FROM_ENV) {
        cfg.oracle.discover_from_env = parse_env_bool(OMACHINE_DISCOVER_FROM_ENV, &raw_bool)?;
    }
    Ok(())
}

/// Expands a `"${ENV_VAR}"` placeholder against the live process environment.
pub fn expand_env_placeholder(raw: &str) -> Result<String> {
    expand_env_placeholder_with(raw, process_var)
}

/// Expands a `"${ENV_VAR}"` placeholder using an injectable `lookup` closure.
pub fn expand_env_placeholder_with(
    raw: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    {
        let var = inner.trim();
        if var.is_empty() {
            return Err(ServerError::Config(
                "empty environment variable placeholder '${}'".to_owned(),
            ));
        }
        return lookup(var).ok_or_else(|| {
            ServerError::Config(format!(
                "referenced environment variable '{var}' is not set"
            ))
        });
    }
    Ok(trimmed.to_owned())
}

fn parse_env_bool(key: &str, raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(ServerError::Config(format!(
            "invalid boolean '{other}' for {key} (expected true/false/1/0)"
        ))),
    }
}

/// Authoritative provenance of a resolved static credential variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvSource {
    /// Supplied by the live process environment (Docker `-e`, systemd, shell `export`).
    Process,
    /// Loaded from `<data-dir>/secrets.env` (`0600`).
    SecretsFile,
    /// Staged in-memory during interactive onboarding prior to atomic disk persistence.
    Staged,
}

impl EnvSource {
    /// Human-readable short provenance label rendered in CLI tables and wizard prompts.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::SecretsFile => "secrets.env",
            Self::Staged => "staged",
        }
    }
}

/// Redacted live status of one detected LLM provider credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEnvStatus {
    /// Canonical catalog provider identifier (e.g. `"openai"`, `"anthropic"`).
    pub provider_id: String,
    /// Human-readable provider display name.
    pub provider_name: String,
    /// Matched environment variable name (e.g. `"OPENAI_API_KEY"`).
    pub env_var: String,
    /// Provenance (`secrets.env` vs `process`).
    pub source: EnvSource,
    /// `true` when an entry in `secrets.env` explicitly overrides a non-empty ambient process env var.
    pub shadows_process_env: bool,
}

/// Single-track static credential overlay (`0600 secrets.env > ambient Process Env`), zeroized on drop.
///
/// Optional `staged_vars` take top priority exclusively during pre-save onboarding connectivity probes
/// so newly entered keys are verified before anything is written to disk.
#[derive(Clone, Default)]
pub struct SecretEnvOverlay {
    file_vars: BTreeMap<String, String>,
    staged_vars: BTreeMap<String, String>,
}

impl SecretEnvOverlay {
    /// Creates an empty overlay that resolves strictly against the process environment.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            file_vars: BTreeMap::new(),
            staged_vars: BTreeMap::new(),
        }
    }

    /// Loads `<data-dir>/secrets.env` when present (returning [`SecretEnvOverlay::empty`] if absent).
    ///
    /// On Unix, fails fast if `secrets.env` has group or other permission bits set (`mode & 0o077 != 0`),
    /// matching the `0600` security invariant enforced for `identity/signing.key`.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::empty());
        }
        verify_secret_file_permissions(path)?;
        let raw = fs::read_to_string(path).map_err(|err| {
            ServerError::Config(format!("failed to read '{}': {err}", path.display()))
        })?;
        let label = path.display().to_string();
        let file_vars = parse_secrets_env_str(&raw, &label)?;
        Ok(Self {
            file_vars,
            staged_vars: BTreeMap::new(),
        })
    }

    /// Parses an in-memory `.env` document into a [`SecretEnvOverlay`] (pure testable helper).
    pub fn from_dotenv_str(raw: &str, source_label: &str) -> Result<Self> {
        Ok(Self {
            file_vars: parse_secrets_env_str(raw, source_label)?,
            staged_vars: BTreeMap::new(),
        })
    }

    /// Returns a cloned overlay with staged in-memory entries layered above process & file vars.
    #[must_use]
    pub fn with_staged(&self, staged: &BTreeMap<String, String>) -> Self {
        let mut copy = self.clone();
        for (k, v) in staged {
            copy.staged_vars.insert(k.clone(), v.clone());
        }
        copy
    }

    /// Resolves `key` against `<data-dir>/secrets.env` and the ambient process environment.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        self.lookup_with_source(key).map(|(val, _)| val)
    }

    /// Resolves `key` alongside its [`EnvSource`] (`Staged > SecretsFile > Process`).
    #[must_use]
    pub fn lookup_with_source(&self, key: &str) -> Option<(String, EnvSource)> {
        self.lookup_with_source_using(key, process_var)
    }

    /// Pure testable resolution accepting an injectable process-environment lookup closure
    /// (`Staged > SecretsFile > Process`).
    #[must_use]
    pub fn lookup_with_source_using(
        &self,
        key: &str,
        process_lookup: impl Fn(&str) -> Option<String>,
    ) -> Option<(String, EnvSource)> {
        if let Some(val) = self.staged_vars.get(key)
            && !val.trim().is_empty()
        {
            return Some((val.clone(), EnvSource::Staged));
        }
        if let Some(val) = self.file_vars.get(key)
            && !val.trim().is_empty()
        {
            return Some((val.clone(), EnvSource::SecretsFile));
        }
        if let Some(val) = process_lookup(key)
            && !val.trim().is_empty()
        {
            return Some((val, EnvSource::Process));
        }
        None
    }

    /// Returns every catalog provider currently satisfied by `secrets.env` or ambient `Process Env`.
    #[must_use]
    pub fn provider_statuses(&self, catalog: &ModelCatalog) -> Vec<ProviderEnvStatus> {
        self.provider_statuses_with(catalog, process_var)
    }

    /// Pure testable variant of [`SecretEnvOverlay::provider_statuses`].
    #[must_use]
    pub fn provider_statuses_with(
        &self,
        catalog: &ModelCatalog,
        process_lookup: impl Fn(&str) -> Option<String>,
    ) -> Vec<ProviderEnvStatus> {
        let mut statuses = Vec::new();
        for provider in catalog.providers() {
            if let Some((env_var, source)) = provider.env.iter().find_map(|var| {
                self.lookup_with_source_using(var, &process_lookup)
                    .map(|(_, src)| (var.clone(), src))
            }) {
                let shadows_process_env = source == EnvSource::SecretsFile
                    && process_lookup(&env_var).is_some_and(|val| !val.trim().is_empty());
                statuses.push(ProviderEnvStatus {
                    provider_id: provider.id.clone(),
                    provider_name: provider.name.clone(),
                    env_var,
                    source,
                    shadows_process_env,
                });
            }
        }
        statuses
    }

    /// Returns the sorted list of variable names currently present in `secrets.env`.
    #[must_use]
    pub fn file_keys(&self) -> Vec<&str> {
        self.file_vars.keys().map(String::as_str).collect()
    }
}

impl Drop for SecretEnvOverlay {
    fn drop(&mut self) {
        for val in self.file_vars.values_mut() {
            val.zeroize();
        }
        for val in self.staged_vars.values_mut() {
            val.zeroize();
        }
    }
}

impl fmt::Debug for SecretEnvOverlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretEnvOverlay")
            .field("file_keys", &self.file_vars.keys().collect::<Vec<_>>())
            .field("staged_keys", &self.staged_vars.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Derives the canonical environment variable name for a custom `[oracle.providers.<id>]` API key
/// (e.g. `"my-ollama"` -> `"OMACHINE_PROVIDER_MY_OLLAMA_API_KEY"`).
#[must_use]
pub fn custom_provider_env_var(provider_id: &str) -> String {
    let mut slug = String::new();
    let mut prev_underscore = false;
    for ch in provider_id.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_uppercase());
            prev_underscore = false;
        } else if !prev_underscore && !slug.is_empty() {
            slug.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty() {
        "OMACHINE_PROVIDER_CUSTOM_API_KEY".to_owned()
    } else {
        format!("OMACHINE_PROVIDER_{trimmed}_API_KEY")
    }
}

/// Atomically creates or updates `<data-dir>/secrets.env` with strict `0600` permissions while
/// preserving existing comments and unrelated entries.
///
/// Returns `Ok(false)` without touching disk when `updates` is empty. Refuses to persist the
/// offline cold [`OMACHINE_RECOVERY_KEY`], invalid env keys, or multiline values.
pub fn upsert_secrets_env_atomic(path: &Path, updates: &BTreeMap<String, String>) -> Result<bool> {
    if updates.is_empty() {
        return Ok(false);
    }
    for (key, val) in updates {
        validate_secret_env_entry(key, val)?;
    }

    let existing_raw = if path.exists() {
        verify_secret_file_permissions(path)?;
        Some(fs::read_to_string(path).map_err(|err| {
            ServerError::Config(format!("failed to read '{}': {err}", path.display()))
        })?)
    } else {
        None
    };

    let rendered = merge_secrets_env_lines(existing_raw.as_deref(), updates);
    write_secret_0600_atomic(path, rendered.as_bytes())?;
    Ok(true)
}

const SECRETS_ENV_HEADER: &str = "\
# O-Machine Server static provider & secret credentials (0600).\n\
# Entries here are specific to this O-Machine instance and take precedence over ambient environment variables.\n";

fn merge_secrets_env_lines(
    existing_raw: Option<&str>,
    updates: &BTreeMap<String, String>,
) -> String {
    let mut remaining = updates.clone();
    let mut out_lines: Vec<String> = Vec::new();

    if let Some(raw) = existing_raw {
        for line in raw.lines() {
            if let Some(key) = extract_line_env_key(line)
                && let Some(new_val) = remaining.remove(key)
            {
                out_lines.push(format!("{key}={}", format_env_value(&new_val)));
                continue;
            }
            out_lines.push(line.to_owned());
        }
    } else {
        out_lines.push(SECRETS_ENV_HEADER.trim_end_matches('\n').to_owned());
        out_lines.push(String::new());
    }

    for (key, val) in remaining {
        out_lines.push(format!("{key}={}", format_env_value(&val)));
    }
    let mut body = out_lines.join("\n");
    body.push('\n');
    body
}

fn extract_line_env_key(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let body = strip_export_prefix(trimmed);
    let (raw_key, _) = body.split_once('=')?;
    let key = raw_key.trim();
    is_valid_env_key(key).then_some(key)
}

fn parse_secrets_env_str(raw: &str, source_label: &str) -> Result<BTreeMap<String, String>> {
    let mut vars = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = strip_export_prefix(trimmed);
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: expected KEY=VALUE assignment"
            )));
        };
        let key = raw_key.trim();
        if !is_valid_env_key(key) {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: invalid environment variable name '{key}'"
            )));
        }
        let value = parse_env_value(raw_val.trim(), source_label, line_no)?;
        vars.insert(key.to_owned(), value);
    }
    Ok(vars)
}

fn strip_export_prefix(line: &str) -> &str {
    line.strip_prefix("export ")
        .or_else(|| line.strip_prefix("export\t"))
        .map_or(line, str::trim_start)
}

fn parse_env_value(raw: &str, source_label: &str, line_no: usize) -> Result<String> {
    if let Some(rest) = raw.strip_prefix('"') {
        let Some(inner) = rest.strip_suffix('"') else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: unterminated double-quoted value"
            )));
        };
        return unescape_double_quoted(inner, source_label, line_no);
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let Some(inner) = rest.strip_suffix('\'') else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: unterminated single-quoted value"
            )));
        };
        return Ok(inner.to_owned());
    }
    // Strip inline comment only when preceded by whitespace (`KEY=val # note`).
    let mut prev_ws = false;
    for (byte_idx, ch) in raw.char_indices() {
        if ch == '#' && prev_ws {
            return Ok(raw[..byte_idx].trim_end().to_owned());
        }
        prev_ws = ch.is_whitespace();
    }
    Ok(raw.to_owned())
}

fn unescape_double_quoted(inner: &str, source_label: &str, line_no: usize) -> Result<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: trailing backslash in double-quoted value"
            )));
        };
        match escaped {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Ok(out)
}

fn format_env_value(val: &str) -> String {
    let needs_quotes = val.is_empty()
        || val.chars().any(|ch| {
            ch.is_whitespace() || matches!(ch, '#' | '"' | '\'' | '\\' | '$' | '=' | ';' | '`')
        });
    if !needs_quotes {
        return val.to_owned();
    }
    let mut escaped = String::with_capacity(val.len() + 2);
    escaped.push('"');
    for ch in val.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

fn validate_secret_env_entry(key: &str, val: &str) -> Result<()> {
    if !is_valid_env_key(key) {
        return Err(ServerError::Validation(format!(
            "invalid secret environment variable name '{key}'"
        )));
    }
    if key == OMACHINE_RECOVERY_KEY {
        return Err(ServerError::Validation(
            "OMACHINE_RECOVERY_KEY is an offline cold key and must never be persisted to secrets.env"
                .to_owned(),
        ));
    }
    if val.contains('\n') || val.contains('\r') || val.contains('\0') {
        return Err(ServerError::Validation(format!(
            "secret value for '{key}' must be a single line without control characters"
        )));
    }
    Ok(())
}

/// Returns `true` when `key` is a valid POSIX shell identifier (`^[A-Za-z_][A-Za-z0-9_]*$`).
#[must_use]
pub fn is_valid_env_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn verify_secret_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let meta = fs::metadata(path)?;
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(ServerError::Config(format!(
                "refusing to read '{}' with insecure permissions {:04o}; run `chmod 600 {}`",
                path.display(),
                mode,
                path.display()
            )));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}
