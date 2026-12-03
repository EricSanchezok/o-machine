// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `OMACHINE_*` environment override layer and `${ENV_VAR}` secret placeholder expansion.
//!
//! All lookups are injectable via pure closures so unit tests remain 100% parallel and free of
//! `unsafe` process-global environment mutation.

use crate::config::schema::{DaemonConfig, StorageSection};
use crate::error::{Result, ServerError};

/// Env var overriding `[server].bind`.
pub const ENV_BIND: &str = "OMACHINE_BIND";
/// Env var overriding `[server].advertised_endpoints` (comma-separated HTTP(S) URLs).
pub const ENV_ADVERTISED_ENDPOINTS: &str = "OMACHINE_ADVERTISED_ENDPOINTS";
/// Env var overriding `[storage].backend`.
pub const ENV_STORAGE_BACKEND: &str = "OMACHINE_STORAGE_BACKEND";
/// Env var overriding `[kernel].default_model`.
pub const ENV_DEFAULT_MODEL: &str = "OMACHINE_DEFAULT_MODEL";
/// Env var overriding `[kernel].bot_model` (empty string clears override).
pub const ENV_BOT_MODEL: &str = "OMACHINE_BOT_MODEL";
/// Env var overriding `[kernel].utility_model` (empty string clears override).
pub const ENV_UTILITY_MODEL: &str = "OMACHINE_UTILITY_MODEL";
/// Env var overriding `[oracle].discover_from_env` (`true`/`false`/`1`/`0`).
pub const ENV_DISCOVER_FROM_ENV: &str = "OMACHINE_DISCOVER_FROM_ENV";

/// Applies standard `OMACHINE_*` environment overrides from the live process environment.
pub fn apply_process_env_overrides(cfg: &mut DaemonConfig) -> Result<()> {
    apply_env_overrides_from(cfg, |key| std::env::var(key).ok())
}

/// Applies `OMACHINE_*` environment overrides using an injectable `lookup` closure.
pub fn apply_env_overrides_from(
    cfg: &mut DaemonConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if let Some(bind) = lookup(ENV_BIND) {
        bind.trim().clone_into(&mut cfg.server.bind);
    }
    if let Some(endpoints) = lookup(ENV_ADVERTISED_ENDPOINTS) {
        cfg.server.advertised_endpoints = endpoints
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(backend) = lookup(ENV_STORAGE_BACKEND) {
        cfg.storage = StorageSection::from_backend_name(&backend)
            .map_err(|msg| ServerError::Config(format!("{ENV_STORAGE_BACKEND}: {msg}")))?;
    }
    if let Some(model) = lookup(ENV_DEFAULT_MODEL) {
        model.trim().clone_into(&mut cfg.kernel.default_model);
    }
    if let Some(bot_model) = lookup(ENV_BOT_MODEL) {
        let trimmed = bot_model.trim();
        cfg.kernel.bot_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(utility_model) = lookup(ENV_UTILITY_MODEL) {
        let trimmed = utility_model.trim();
        cfg.kernel.utility_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(raw_bool) = lookup(ENV_DISCOVER_FROM_ENV) {
        cfg.oracle.discover_from_env = parse_env_bool(ENV_DISCOVER_FROM_ENV, &raw_bool)?;
    }
    Ok(())
}

/// Expands a `"${ENV_VAR}"` placeholder against the live process environment.
pub fn expand_env_placeholder(raw: &str) -> Result<String> {
    expand_env_placeholder_with(raw, |key| std::env::var(key).ok())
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
