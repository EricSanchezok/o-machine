// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fail-fast semantic validation and downstream crate configuration conversions for
//! [`DaemonConfig`].

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::Component;
use std::time::Duration;

use gateway::protocol::normalize_endpoint_url;
use gateway::{RateLimitConfig, ServerConfig, parse_ip_net};
use kernel::KernelConfig;
use oracle::{
    ModelCatalog, OracleConfig, ProviderConfig, RouteConfig, RouteTarget,
    discover_providers_from_env,
};
use proto::oracle::ProviderOrigin;
use tracing_subscriber::EnvFilter;

use crate::assembly::{BaselineProvider, OracleBaseline};

use crate::config::schema::{CONFIG_SCHEMA_VERSION, DaemonConfig, StorageSection};
use crate::env::expand_env_placeholder_with;
use crate::error::{Result, ServerError};
use crate::extensions::RemoteBundleFetchPolicy;

impl DaemonConfig {
    /// Performs strict fail-fast semantic validation across every configuration section.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(ServerError::Validation(format!(
                "unsupported config schema_version {} (expected {CONFIG_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        self.validate_server()?;
        self.validate_storage()?;
        self.validate_workspace()?;
        self.validate_logging()?;
        self.validate_kernel()?;
        self.validate_oracle()?;
        self.validate_extensions()?;
        self.validate_self_ops()?;
        Ok(())
    }

    fn validate_self_ops(&self) -> Result<()> {
        if let Some(path) = &self.self_ops.ops_bin
            && path.as_os_str().is_empty()
        {
            return Err(ServerError::Validation(
                "self_ops.ops_bin must not be empty when set".to_owned(),
            ));
        }
        if let Some(path) = &self.self_ops.om_bin
            && path.as_os_str().is_empty()
        {
            return Err(ServerError::Validation(
                "self_ops.om_bin must not be empty when set".to_owned(),
            ));
        }
        Ok(())
    }

    fn validate_server(&self) -> Result<()> {
        self.server.bind.parse::<SocketAddr>().map_err(|err| {
            ServerError::Validation(format!("invalid server.bind '{}': {err}", self.server.bind))
        })?;

        let mut seen = BTreeSet::new();
        for raw in &self.server.advertised_endpoints {
            let normalized = normalize_endpoint_url(raw).map_err(|err| {
                ServerError::Validation(format!(
                    "invalid server.advertised_endpoints '{raw}': {err}"
                ))
            })?;
            if proto::is_iroh_endpoint(&normalized) {
                return Err(ServerError::Validation(format!(
                    "server.advertised_endpoints must not contain manual iroh:// entry '{raw}'; enable [server.iroh] so oms manages its signed iroh:// endpoint automatically"
                )));
            }
            if !seen.insert(normalized.clone()) {
                return Err(ServerError::Validation(format!(
                    "duplicate endpoint '{normalized}' in server.advertised_endpoints"
                )));
            }
        }
        self.validate_server_iroh()?;

        if let Some(origins) = &self.server.cors_allowed_origins {
            for origin in origins {
                if origin.trim().is_empty() {
                    return Err(ServerError::Validation(
                        "server.cors_allowed_origins must not contain empty origins".to_owned(),
                    ));
                }
            }
        }

        for raw_cidr in &self.server.trusted_proxies {
            let _ = parse_ip_net(raw_cidr).map_err(|err| {
                ServerError::Validation(format!(
                    "invalid server.trusted_proxies entry '{raw_cidr}': {err}"
                ))
            })?;
        }

        if self.server.ping_interval_secs == 0 {
            return Err(ServerError::Validation(
                "server.ping_interval_secs must be >= 1".to_owned(),
            ));
        }
        if self.server.pong_timeout_secs < self.server.ping_interval_secs.saturating_add(2) {
            return Err(ServerError::Validation(format!(
                "server.pong_timeout_secs ({}) must be at least server.ping_interval_secs + 2 ({})",
                self.server.pong_timeout_secs,
                self.server.ping_interval_secs.saturating_add(2)
            )));
        }
        if self.server.max_blob_upload_mb == 0 {
            return Err(ServerError::Validation(
                "server.max_blob_upload_mb must be >= 1".to_owned(),
            ));
        }
        if self.server.shutdown_timeout_secs == 0 {
            return Err(ServerError::Validation(
                "server.shutdown_timeout_secs must be >= 1".to_owned(),
            ));
        }
        Ok(())
    }

    fn validate_server_iroh(&self) -> Result<()> {
        let iroh = &self.server.iroh;
        if iroh.relay_urls.len() > proto::MAX_IROH_RELAY_URLS {
            return Err(ServerError::Validation(format!(
                "server.iroh.relay_urls has {} entries (maximum is {})",
                iroh.relay_urls.len(),
                proto::MAX_IROH_RELAY_URLS
            )));
        }
        let mut seen_relays = BTreeSet::new();
        for raw in &iroh.relay_urls {
            let normalized = proto::validate_iroh_relay_url(raw).map_err(|err| {
                ServerError::Validation(format!("invalid server.iroh.relay_urls '{raw}': {err}"))
            })?;
            if !seen_relays.insert(normalized.clone()) {
                return Err(ServerError::Validation(format!(
                    "duplicate relay URL '{normalized}' in server.iroh.relay_urls"
                )));
            }
        }
        match iroh.relay_mode {
            proto::IrohRelayMode::Custom if iroh.relay_urls.is_empty() => {
                return Err(ServerError::Validation(
                    "server.iroh.relay_mode = 'custom' requires at least one URL in server.iroh.relay_urls"
                        .to_owned(),
                ));
            }
            proto::IrohRelayMode::Disabled if !iroh.relay_urls.is_empty() => {
                return Err(ServerError::Validation(
                    "server.iroh.relay_urls must be empty when server.iroh.relay_mode = 'disabled'"
                        .to_owned(),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn validate_storage(&self) -> Result<()> {
        if let StorageSection::SqliteFs { read_pool_size, .. } = self.storage
            && (read_pool_size == 0 || read_pool_size > 64)
        {
            return Err(ServerError::Validation(format!(
                "storage.read_pool_size ({read_pool_size}) must be within 1..=64"
            )));
        }
        Ok(())
    }

    fn validate_workspace(&self) -> Result<()> {
        if self.workspace.dir.as_os_str().is_empty() {
            return Err(ServerError::Validation(
                "workspace.dir must not be empty".to_owned(),
            ));
        }
        if self
            .workspace
            .dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(ServerError::Validation(format!(
                "workspace.dir '{}' must not contain '..' traversal segments",
                self.workspace.dir.display()
            )));
        }
        Ok(())
    }

    fn validate_logging(&self) -> Result<()> {
        let level = self.logging.level.trim();
        if level.is_empty() {
            return Err(ServerError::Validation(
                "logging.level must not be empty".to_owned(),
            ));
        }
        level.parse::<EnvFilter>().map_err(|err| {
            ServerError::Validation(format!("invalid logging.level '{level}': {err}"))
        })?;

        let prefix = self.logging.file.file_prefix.trim();
        if prefix.is_empty() || prefix.contains('/') || prefix.contains('\\') {
            return Err(ServerError::Validation(format!(
                "invalid logging.file.file_prefix '{}' (must be non-empty filename prefix without path separators)",
                self.logging.file.file_prefix
            )));
        }
        if self.logging.file.max_files == 0 {
            return Err(ServerError::Validation(
                "logging.file.max_files must be >= 1".to_owned(),
            ));
        }
        if let Some(dir) = &self.logging.file.dir
            && dir.as_os_str().is_empty()
        {
            return Err(ServerError::Validation(
                "logging.file.dir must not be empty when set".to_owned(),
            ));
        }
        Ok(())
    }

    fn validate_kernel(&self) -> Result<()> {
        if self.kernel.default_model.trim().is_empty() {
            return Err(ServerError::Validation(
                "kernel.default_model must not be empty".to_owned(),
            ));
        }
        if let Some(bot) = &self.kernel.bot_model
            && bot.trim().is_empty()
        {
            return Err(ServerError::Validation(
                "kernel.bot_model must not be empty when set".to_owned(),
            ));
        }
        if let Some(util) = &self.kernel.utility_model
            && util.trim().is_empty()
        {
            return Err(ServerError::Validation(
                "kernel.utility_model must not be empty when set".to_owned(),
            ));
        }
        if let Some(arbiter) = &self.kernel.arbiter_model
            && arbiter.trim().is_empty()
        {
            return Err(ServerError::Validation(
                "kernel.arbiter_model must not be empty when set".to_owned(),
            ));
        }
        if !(1..=32).contains(&self.kernel.control_max_hops) {
            return Err(ServerError::Validation(format!(
                "kernel.control_max_hops ({}) must be within 1..=32",
                self.kernel.control_max_hops
            )));
        }
        if !(1..=32).contains(&self.kernel.signal_max_hops) {
            return Err(ServerError::Validation(format!(
                "kernel.signal_max_hops ({}) must be within 1..=32",
                self.kernel.signal_max_hops
            )));
        }
        if let Some(max_cost) = self.kernel.extension_inference.max_daily_cost_usd
            && (!max_cost.is_finite() || max_cost < 0.0)
        {
            return Err(ServerError::Validation(
                "kernel.extension_inference.max_daily_cost_usd must be finite and >= 0.0"
                    .to_owned(),
            ));
        }
        self.kernel
            .foreground_concurrency
            .validate()
            .map_err(|msg| ServerError::Validation(format!("kernel: {msg}")))?;
        Ok(())
    }

    fn validate_oracle(&self) -> Result<()> {
        self.oracle
            .retry
            .validate()
            .map_err(|msg| ServerError::Validation(format!("oracle.retry: {msg}")))?;
        self.oracle
            .media
            .validate()
            .map_err(|msg| ServerError::Validation(format!("oracle.media: {msg}")))?;
        for (id, entry) in &self.oracle.providers {
            if id.trim().is_empty() {
                return Err(ServerError::Validation(
                    "oracle.providers keys must not be empty".to_owned(),
                ));
            }
            let _ = normalize_endpoint_url(&entry.base_url).map_err(|err| {
                ServerError::Validation(format!(
                    "invalid oracle.providers.{id}.base_url '{}': {err}",
                    entry.base_url
                ))
            })?;
            for header_name in entry.headers.keys() {
                if header_name.trim().is_empty() {
                    return Err(ServerError::Validation(format!(
                        "oracle.providers.{id}.headers contains an empty header name"
                    )));
                }
            }
            for (model_id, ov) in &entry.models {
                if model_id.trim().is_empty() {
                    return Err(ServerError::Validation(format!(
                        "oracle.providers.{id}.models contains an empty model id"
                    )));
                }
                if let Some(pricing) = ov.pricing {
                    validate_pricing(&format!("oracle.providers.{id}.models.{model_id}"), pricing)?;
                }
            }
        }

        for (alias, targets) in &self.oracle.routes {
            if alias.trim().is_empty() {
                return Err(ServerError::Validation(
                    "oracle.routes keys must not be empty".to_owned(),
                ));
            }
            if targets.is_empty() {
                return Err(ServerError::Validation(format!(
                    "oracle.routes.{alias} must contain at least one target"
                )));
            }
            for target in targets {
                if target.provider.trim().is_empty() || target.model.trim().is_empty() {
                    return Err(ServerError::Validation(format!(
                        "oracle.routes.{alias} target must specify non-empty provider and model"
                    )));
                }
                if !self.oracle.discover_from_env
                    && !self.oracle.providers.contains_key(&target.provider)
                {
                    return Err(ServerError::Validation(format!(
                        "oracle.routes.{alias} references undefined provider '{}' (enable discover_from_env or declare [oracle.providers.{}])",
                        target.provider, target.provider
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_extensions(&self) -> Result<()> {
        if self.extensions.max_remote_bundle_mb == 0 {
            return Err(ServerError::Validation(
                "extensions.max_remote_bundle_mb must be >= 1".to_owned(),
            ));
        }
        if self.extensions.max_snapshot_mb == 0 {
            return Err(ServerError::Validation(
                "extensions.max_snapshot_mb must be >= 1".to_owned(),
            ));
        }
        for (field, hosts) in [
            (
                "extensions.allowed_install_hosts",
                &self.extensions.allowed_install_hosts,
            ),
            (
                "extensions.allow_private_registry_hosts",
                &self.extensions.allow_private_registry_hosts,
            ),
        ] {
            for host in hosts {
                let normalized = normalize_host_entry(host);
                let is_ipv6_literal = normalized.parse::<std::net::Ipv6Addr>().is_ok();
                if normalized.is_empty()
                    || normalized
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                    || normalized.contains(['/', '?', '#', '@'])
                    || (!is_ipv6_literal && normalized.contains(':'))
                {
                    return Err(ServerError::Validation(format!(
                        "invalid host '{host}' in {field} (expected bare hostname or IP without scheme/port/path)"
                    )));
                }
            }
        }
        let mut seen_inline_ids = BTreeSet::new();
        let mut seen_manifests = BTreeSet::new();
        for (idx, entry) in self.extensions.external.iter().enumerate() {
            validate_external_extension_entry(
                idx,
                entry,
                &mut seen_inline_ids,
                &mut seen_manifests,
            )?;
        }
        Ok(())
    }

    /// Converts `[extensions]` into [`RemoteBundleFetchPolicy`] for `ExtensionHost`.
    #[must_use]
    pub fn to_remote_bundle_fetch_policy(&self) -> RemoteBundleFetchPolicy {
        RemoteBundleFetchPolicy {
            allowed_install_hosts: self
                .extensions
                .allowed_install_hosts
                .iter()
                .map(|h| normalize_host_entry(h))
                .collect(),
            allow_private_registry_hosts: self
                .extensions
                .allow_private_registry_hosts
                .iter()
                .map(|h| normalize_host_entry(h))
                .collect(),
            max_bytes: u64::try_from(
                self.extensions
                    .max_remote_bundle_mb
                    .saturating_mul(1024 * 1024),
            )
            .unwrap_or(u64::MAX),
        }
    }

    /// Converts `[server]` into [`gateway::ServerConfig`] after validation.
    #[must_use]
    pub fn to_gateway_server_config(&self) -> ServerConfig {
        let trusted_proxies = self
            .server
            .trusted_proxies
            .iter()
            .filter_map(|raw| parse_ip_net(raw).ok())
            .collect();
        ServerConfig {
            ping_interval: Duration::from_secs(self.server.ping_interval_secs),
            pong_timeout: Duration::from_secs(self.server.pong_timeout_secs),
            max_blob_upload_bytes: self.server.max_blob_upload_mb.saturating_mul(1024 * 1024),
            max_ws_connections: self.server.max_ws_connections,
            cors_allowed_origins: self.server.cors_allowed_origins.clone(),
            trusted_proxies,
            rate_limit: RateLimitConfig {
                enabled: self.server.rate_limit.enabled,
                identity_per_min: self.server.rate_limit.identity_per_min,
                pair_redeem_per_min: self.server.rate_limit.pair_redeem_per_min,
                auth_failures_per_min: self.server.rate_limit.auth_failures_per_min,
                global_multiplier: self.server.rate_limit.global_multiplier,
            },
            ..ServerConfig::default()
        }
    }

    /// Converts `[kernel]` into [`kernel::KernelConfig`] baseline defaults.
    #[must_use]
    pub fn to_kernel_config(&self) -> KernelConfig {
        KernelConfig {
            default_model: self.kernel.default_model.clone(),
            bot_model: self.kernel.bot_model.clone(),
            utility_model: self.kernel.utility_model.clone(),
            arbiter_model: self.kernel.arbiter_model.clone(),
            default_reasoning_effort: self.kernel.default_reasoning_effort,
            bot_reasoning_effort: self.kernel.bot_reasoning_effort,
            utility_reasoning_effort: self.kernel.utility_reasoning_effort,
            arbiter_reasoning_effort: self.kernel.arbiter_reasoning_effort,
            capability_idle_timeout: Duration::from_secs(self.kernel.capability_idle_timeout_secs),
            media_cache_ttl: Duration::from_secs(self.kernel.media_cache_ttl_secs),
            media_keep_recent_turns: self.kernel.media_keep_recent_turns,
            telemetry_retention_days: self.kernel.telemetry_retention_days,
            control_max_hops: self.kernel.control_max_hops,
            signal_max_hops: self.kernel.signal_max_hops,
            signal_max_emits_per_minute: self.kernel.signal_max_emits_per_minute,
            extension_inference: self.kernel.extension_inference.clone(),
            foreground_concurrency: self.kernel.foreground_concurrency,
            ..KernelConfig::default()
        }
    }

    /// Builds [`OracleBaseline`] preserving `Env` vs `Config` provenance and separating
    /// potentially sensitive config headers (those referencing `${ENV}` or auth/key header names)
    /// from public static headers.
    pub fn to_oracle_baseline_with_env(
        &self,
        catalog: &ModelCatalog,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<OracleBaseline> {
        let mut baseline = OracleBaseline {
            retry_policy: self.oracle.retry,
            media_policy: self.oracle.media,
            ..OracleBaseline::default()
        };
        if self.oracle.discover_from_env {
            for (id, provider) in discover_providers_from_env(catalog, &lookup) {
                baseline.providers.insert(
                    id,
                    BaselineProvider {
                        origin: ProviderOrigin::Env,
                        config: provider,
                        public_headers: BTreeMap::new(),
                        secret_headers: BTreeMap::new(),
                    },
                );
            }
        }
        for (id, entry) in &self.oracle.providers {
            let api_key = match entry.api_key.as_deref() {
                Some(raw) => Some(expand_env_placeholder_with(raw, &lookup)?),
                None => None,
            };
            let mut provider = ProviderConfig::new(entry.protocol, &entry.base_url, api_key);
            let mut public_headers = BTreeMap::new();
            let mut secret_headers = BTreeMap::new();
            for (k, raw_v) in &entry.headers {
                let expanded = expand_env_placeholder_with(raw_v, &lookup)?;
                provider.headers.insert(k.clone(), expanded.clone());
                if is_sensitive_config_header(k, raw_v) {
                    secret_headers.insert(k.clone(), expanded);
                } else {
                    public_headers.insert(k.clone(), expanded);
                }
            }
            provider.models.clone_from(&entry.models);
            baseline.providers.insert(
                id.clone(),
                BaselineProvider {
                    origin: ProviderOrigin::Config,
                    config: provider,
                    public_headers,
                    secret_headers,
                },
            );
        }
        for (alias, targets) in &self.oracle.routes {
            let list = targets
                .iter()
                .map(|t| RouteTarget::new(&t.provider, &t.model))
                .collect();
            baseline
                .routes
                .insert(alias.clone(), RouteConfig::new(list));
        }
        Ok(baseline)
    }

    /// Builds [`OracleConfig`] using an injectable environment lookup closure (pure and testable).
    pub fn to_oracle_config_with_env(
        &self,
        catalog: &ModelCatalog,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<OracleConfig> {
        let baseline = self.to_oracle_baseline_with_env(catalog, lookup)?;
        Ok(baseline.to_oracle_config())
    }
}

fn validate_pricing(label: &str, p: oracle::ModelPricing) -> Result<()> {
    let check = |field: &str, val: f64| -> Result<()> {
        if !val.is_finite() || val < 0.0 {
            return Err(ServerError::Validation(format!(
                "{label}.pricing.{field} must be finite and >= 0.0"
            )));
        }
        Ok(())
    };
    check("input", p.input)?;
    check("output", p.output)?;
    if let Some(v) = p.reasoning {
        check("reasoning", v)?;
    }
    if let Some(v) = p.cache_read {
        check("cache_read", v)?;
    }
    if let Some(v) = p.cache_write {
        check("cache_write", v)?;
    }
    Ok(())
}

fn normalize_host_entry(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    stripped.to_ascii_lowercase()
}

fn is_sensitive_config_header(name: &str, raw_value: &str) -> bool {
    if raw_value.contains("${") {
        return true;
    }
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization" | "proxy-authorization" | "x-api-key" | "api-key" | "x-goog-api-key"
    ) || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("key")
}

fn validate_external_extension_entry(
    idx: usize,
    entry: &crate::config::ExternalExtensionEntry,
    seen_inline_ids: &mut BTreeSet<String>,
    seen_manifests: &mut BTreeSet<std::path::PathBuf>,
) -> Result<()> {
    if entry.token_file.as_os_str().is_empty() {
        return Err(ServerError::Validation(format!(
            "extensions.external[{idx}] has empty token_file"
        )));
    }
    match (
        &entry.manifest_file,
        &entry.extension_id,
        &entry.permissions,
    ) {
        (Some(manifest_path), maybe_id, None) => {
            if manifest_path.as_os_str().is_empty() {
                return Err(ServerError::Validation(format!(
                    "extensions.external[{idx}] has empty manifest_file"
                )));
            }
            if let Some(raw_id) = maybe_id {
                let ext_id = validate_unique_external_id(idx, raw_id, seen_inline_ids)?;
                let _ = ext_id;
            } else if !seen_manifests.insert(manifest_path.clone()) {
                return Err(ServerError::Validation(format!(
                    "duplicate manifest_file '{}' in extensions.external without distinct extension_id overrides",
                    manifest_path.display()
                )));
            }
        }
        (Some(_), _, Some(_)) => {
            return Err(ServerError::Validation(format!(
                "extensions.external[{idx}] cannot set both 'manifest_file' and inline 'permissions'"
            )));
        }
        (None, Some(raw_id), inline_perms) => {
            let ext_id = validate_unique_external_id(idx, raw_id, seen_inline_ids)?;
            let perms = inline_perms
                .clone()
                .unwrap_or_default()
                .bind_permissions(&ext_id)
                .map_err(|err| {
                    ServerError::Validation(format!(
                        "invalid permissions for extensions.external '{ext_id}': {err}"
                    ))
                })?;
            perms.validate().map_err(|err| {
                ServerError::Validation(format!(
                    "invalid permissions for extensions.external '{ext_id}': {err}"
                ))
            })?;
        }
        (None, None, _) => {
            return Err(ServerError::Validation(format!(
                "extensions.external[{idx}] must specify either 'manifest_file' or 'extension_id'"
            )));
        }
    }
    Ok(())
}

fn validate_unique_external_id(
    idx: usize,
    raw_id: &str,
    seen_inline_ids: &mut BTreeSet<String>,
) -> Result<proto::ExtensionId> {
    let trimmed = raw_id.trim();
    if trimmed != raw_id {
        return Err(ServerError::Validation(format!(
            "invalid extensions.external[{idx}].extension_id '{raw_id}' (must not have leading/trailing whitespace)"
        )));
    }
    let ext_id = proto::ExtensionId::new(trimmed).map_err(|err| {
        ServerError::Validation(format!(
            "invalid extensions.external[{idx}].extension_id '{raw_id}': {err}"
        ))
    })?;
    if !seen_inline_ids.insert(ext_id.as_str().to_owned()) {
        return Err(ServerError::Validation(format!(
            "duplicate extension_id '{ext_id}' in extensions.external"
        )));
    }
    Ok(ext_id)
}
