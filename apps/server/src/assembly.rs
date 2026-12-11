// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure dependency wiring (`StorageBundle`, `OracleRouter`) and startup preflight diagnostics
//! separated cleanly from process lifecycle management in [`crate::runtime`].

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use gateway::{IpNet, is_secure_or_loopback_endpoint, parse_ip_net};
use kernel::Clock;
use oracle::{
    MediaPolicy, ModelCatalog, OracleConfig, OracleRouter, ProviderConfig, RetryPolicy, RouteConfig,
};
use proto::oracle::ProviderOrigin;
use storage::{SqliteFsConfig, StorageBundle};

use crate::config::{DaemonConfig, StorageSection};
use crate::env::SecretEnvOverlay;
use crate::error::Result;
use crate::layout::ServerLayout;

/// Startup diagnostic report produced during component assembly or `oms config validate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightReport {
    /// Active persistence backend identifier (e.g. `"in_memory"`).
    pub storage_backend: &'static str,
    /// Whether runtime state (events, bots, tokens, pairings, blobs) resets on restart.
    pub storage_volatile: bool,
    /// Number of resolved LLM providers currently available.
    pub configured_providers: usize,
    /// Number of named route aliases declared in `[oracle.routes]`.
    pub route_aliases: usize,
    /// Non-fatal operator advisories surfaced at startup or validation time.
    pub warnings: Vec<String>,
}

/// Immutable startup baseline provider preserving `Env` vs `Config` provenance and redacting
/// sensitive config headers from non-secret introspection APIs.
#[derive(Clone)]
pub struct BaselineProvider {
    /// Bootstrap origin (`Env` or `Config`).
    pub origin: ProviderOrigin,
    /// Full resolved runtime [`ProviderConfig`] (including expanded credentials).
    pub config: ProviderConfig,
    /// Non-secret static headers safe to return from `oracle.provider.get`.
    pub public_headers: BTreeMap<String, String>,
    /// Expanded secret headers kept confidential (only keys reported via `secret_header_keys`).
    pub secret_headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for BaselineProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BaselineProvider")
            .field("origin", &self.origin)
            .field("config", &self.config)
            .field(
                "public_headers",
                &self.public_headers.keys().collect::<Vec<_>>(),
            )
            .field(
                "secret_headers",
                &self.secret_headers.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Immutable startup baseline assembled from `secrets.env > Process Env` and `config.toml`.
#[derive(Debug, Clone, Default)]
pub struct OracleBaseline {
    /// Bootstrap providers keyed by provider ID.
    pub providers: BTreeMap<String, BaselineProvider>,
    /// Bootstrap failover route aliases declared in `[oracle.routes]`.
    pub routes: BTreeMap<String, RouteConfig>,
    /// Bootstrap transient retry policy declared in `[oracle.retry]`.
    pub retry_policy: RetryPolicy,
    /// Bootstrap multimodal compilation and budget policy declared in `[oracle.media]`.
    pub media_policy: MediaPolicy,
}

impl OracleBaseline {
    /// Projects this baseline into an [`OracleConfig`] for router initialization.
    #[must_use]
    pub fn to_oracle_config(&self) -> OracleConfig {
        let mut cfg = OracleConfig {
            retry_policy: self.retry_policy,
            media_policy: self.media_policy,
            ..OracleConfig::default()
        };
        for (id, entry) in &self.providers {
            cfg.providers.insert(id.clone(), entry.config.clone());
        }
        cfg.routes.clone_from(&self.routes);
        cfg
    }
}

/// Assembled `OracleRouter` paired with its immutable [`OracleBaseline`] and [`PreflightReport`].
pub struct AssembledOracle {
    /// Ready-to-run multi-vendor LLM router.
    pub router: Arc<OracleRouter>,
    /// Immutable startup baseline used by [`crate::OracleHost`] for overlays and `reset`.
    pub baseline: OracleBaseline,
    /// Startup diagnostic report reflecting resolved providers, routes, and storage durability.
    pub preflight: PreflightReport,
}

/// Assembles the concrete [`StorageBundle`] selected by `[storage]` in `config.toml`.
pub async fn assemble_storage(
    section: &StorageSection,
    layout: &ServerLayout,
    clock: Arc<dyn Clock>,
) -> Result<StorageBundle> {
    match section {
        StorageSection::SqliteFs {
            sync,
            read_pool_size,
        } => {
            let cfg = SqliteFsConfig {
                db_path: layout.sqlite_db_path(),
                blobs_dir: layout.blobs_dir(),
                backup_dir: Some(layout.backups_dir().to_path_buf()),
                sync_mode: sync.to_storage_sync_mode(),
                read_pool_size: *read_pool_size,
            };
            Ok(StorageBundle::sqlite_fs_with_clock(cfg, clock).await?)
        }
        StorageSection::InMemory {} => Ok(StorageBundle::in_memory_with_clock(clock)),
    }
}

/// Builds the live [`OracleRouter`] from `config` and the host's single-track credential overlay
/// (`<data-dir>/secrets.env > ambient Process Env`), returning both router and [`PreflightReport`].
pub fn assemble_oracle(config: &DaemonConfig, layout: &ServerLayout) -> Result<AssembledOracle> {
    let secrets = SecretEnvOverlay::load(&layout.secrets_env_path())?;
    assemble_oracle_with_overlay(config, &secrets)
}

/// Builds the live [`OracleRouter`] from `config` and an explicit [`SecretEnvOverlay`]
/// (also used by onboarding connectivity probes before any files are written to disk).
pub fn assemble_oracle_with_overlay(
    config: &DaemonConfig,
    secrets: &SecretEnvOverlay,
) -> Result<AssembledOracle> {
    let catalog = ModelCatalog::builtin();
    let baseline = config.to_oracle_baseline_with_env(&catalog, |key| secrets.get(key))?;
    let oracle_cfg = baseline.to_oracle_config();
    let preflight = build_preflight_report(config, &oracle_cfg);
    let router = Arc::new(OracleRouter::with_catalog(oracle_cfg, catalog)?);
    Ok(AssembledOracle {
        router,
        baseline,
        preflight,
    })
}

/// Runs startup preflight diagnostics against `config` and the host's `secrets.env > Process Env`
/// credential overlay without opening sockets or mutating disk.
pub fn run_preflight(config: &DaemonConfig, layout: &ServerLayout) -> Result<PreflightReport> {
    let secrets = SecretEnvOverlay::load(&layout.secrets_env_path())?;
    run_preflight_with_env(config, |key| secrets.get(key))
}

/// Pure testable preflight helper accepting an injectable environment lookup closure.
pub fn run_preflight_with_env(
    config: &DaemonConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<PreflightReport> {
    let catalog = ModelCatalog::builtin();
    let oracle_cfg = config.to_oracle_config_with_env(&catalog, lookup)?;
    Ok(build_preflight_report(config, &oracle_cfg))
}

/// Builds a [`PreflightReport`] when an explicit custom `Oracle` override is injected (e.g. tests).
#[must_use]
pub fn preflight_for_custom_oracle(config: &DaemonConfig) -> PreflightReport {
    let mut warnings = Vec::new();
    if config.storage.is_volatile() {
        warnings.push(volatile_storage_warning(config.storage.backend_name()));
    }
    append_network_security_warnings(config, &mut warnings);
    PreflightReport {
        storage_backend: config.storage.backend_name(),
        storage_volatile: config.storage.is_volatile(),
        configured_providers: 1,
        route_aliases: config.oracle.routes.len(),
        warnings,
    }
}

/// Rebuilds [`PreflightReport`] against live active provider and route IDs (e.g. after
/// [`crate::OracleHost::recover`] merges persisted remote overlays).
#[must_use]
pub fn preflight_from_active_router(
    config: &DaemonConfig,
    router: &OracleRouter,
) -> PreflightReport {
    let active_providers: std::collections::BTreeSet<String> =
        router.provider_ids().into_iter().collect();
    let active_routes: std::collections::BTreeSet<String> =
        router.route_aliases().into_iter().collect();
    let mut warnings = Vec::new();
    if config.storage.is_volatile() {
        warnings.push(volatile_storage_warning(config.storage.backend_name()));
    }
    append_network_security_warnings(config, &mut warnings);
    if active_providers.is_empty() {
        warnings.push(
            "no LLM providers are currently configured; set provider API key env vars \
             (e.g. OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY), run `oms init`, \
             or add one remotely via `om model provider add`"
                .to_owned(),
        );
    }
    append_unconfigured_slot_model_warnings(
        config,
        |route| active_routes.contains(route),
        |provider| active_providers.contains(provider),
        "export its API key, save it in secrets.env, or add it via `om model provider add`",
        &mut warnings,
    );
    PreflightReport {
        storage_backend: config.storage.backend_name(),
        storage_volatile: config.storage.is_volatile(),
        configured_providers: active_providers.len(),
        route_aliases: active_routes.len(),
        warnings,
    }
}

fn build_preflight_report(config: &DaemonConfig, oracle_cfg: &OracleConfig) -> PreflightReport {
    let mut warnings = Vec::new();
    if config.storage.is_volatile() {
        warnings.push(volatile_storage_warning(config.storage.backend_name()));
    }
    append_network_security_warnings(config, &mut warnings);
    if oracle_cfg.providers.is_empty() {
        warnings.push(
            "no LLM providers are currently configured; set provider API key env vars \
             (e.g. OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY), run `oms init`, \
             or declare [oracle.providers] in config.toml"
                .to_owned(),
        );
    }
    append_unconfigured_slot_model_warnings(
        config,
        |route| config.oracle.routes.contains_key(route),
        |provider| oracle_cfg.providers.contains_key(provider),
        "export its API key or save it in secrets.env",
        &mut warnings,
    );
    for (alias, targets) in &config.oracle.routes {
        for target in targets {
            if !oracle_cfg.providers.contains_key(&target.provider) {
                warnings.push(format!(
                    "oracle route '{alias}' references provider '{}' which is not currently configured",
                    target.provider
                ));
            }
        }
    }
    PreflightReport {
        storage_backend: config.storage.backend_name(),
        storage_volatile: config.storage.is_volatile(),
        configured_providers: oracle_cfg.providers.len(),
        route_aliases: oracle_cfg.routes.len(),
        warnings,
    }
}

fn volatile_storage_warning(backend: &str) -> String {
    format!(
        "storage backend '{backend}' is volatile: events, bots, tokens, pairings, and blobs \
         reset on restart (identity keystore and config.toml persist on disk)"
    )
}

fn append_unconfigured_slot_model_warnings(
    config: &DaemonConfig,
    has_route: impl Fn(&str) -> bool,
    has_provider: impl Fn(&str) -> bool,
    hint: &str,
    warnings: &mut Vec<String>,
) {
    let mut warned = std::collections::BTreeSet::new();
    for &slot in proto::ModelSlot::ALL {
        let model = match slot {
            proto::ModelSlot::Default => Some(config.kernel.default_model.as_str()),
            proto::ModelSlot::Bot => config.kernel.bot_model.as_deref(),
            proto::ModelSlot::Utility => config.kernel.utility_model.as_deref(),
            proto::ModelSlot::Arbiter => config.kernel.arbiter_model.as_deref(),
        };
        let Some(trimmed) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some((provider_id, _)) = trimmed.split_once('/')
            && !has_route(trimmed)
            && !has_provider(provider_id)
            && warned.insert((slot.model_config_key(), trimmed))
        {
            warnings.push(format!(
                "kernel.{} '{}' references provider '{}' which is not currently configured ({hint})",
                slot.model_config_key(),
                trimmed,
                provider_id
            ));
        }
    }
}

fn append_network_security_warnings(config: &DaemonConfig, warnings: &mut Vec<String>) {
    let bind_non_loopback = config
        .server
        .bind
        .parse::<SocketAddr>()
        .is_ok_and(|addr| !addr.ip().is_loopback());

    for raw_cidr in &config.server.trusted_proxies {
        if let Ok(net) = parse_ip_net(raw_cidr) {
            let is_wildcard = matches!(
                net,
                IpNet::V4 { prefix: 0, .. } | IpNet::V6 { prefix: 0, .. }
            );
            if is_wildcard {
                warnings.push(format!(
                    "server.trusted_proxies contains wildcard CIDR '{raw_cidr}'; any remote client can spoof \
                     X-Forwarded-For and bypass per-IP rate limiting — restrict trusted_proxies to your \
                     reverse proxy IP/subnet"
                ));
            }
        }
    }

    let rl = &config.server.rate_limit;
    if bind_non_loopback
        && (!rl.enabled
            || rl.identity_per_min == 0
            || rl.pair_redeem_per_min == 0
            || rl.auth_failures_per_min == 0)
    {
        warnings.push(format!(
            "server.bind '{}' listens on a non-loopback interface while server.rate_limit is partially or \
             fully disabled; keep rate limiting enabled when exposed beyond loopback",
            config.server.bind
        ));
    }

    if config.server.advertised_endpoints.is_empty() {
        if bind_non_loopback {
            warnings.push(format!(
                "server.bind '{}' listens on a non-loopback address without server.advertised_endpoints \
                 configured to an https:// URL; place oms behind a TLS reverse proxy (Caddy/Nginx/ALB), \
                 configure https:// in server.advertised_endpoints, and set server.trusted_proxies \
                 (clients reject non-loopback plaintext http:// unless --allow-insecure-http is passed)",
                config.server.bind
            ));
        }
        return;
    }

    let mut has_https_endpoint = false;
    for ep in &config.server.advertised_endpoints {
        let lower = ep.trim().to_ascii_lowercase();
        if lower.starts_with("https://") || lower.starts_with("wss://") {
            has_https_endpoint = true;
        }
        if !is_secure_or_loopback_endpoint(ep) {
            warnings.push(format!(
                "server.advertised_endpoints contains non-loopback plaintext endpoint '{ep}'; \
                 bearer tokens sent over unencrypted HTTP can be intercepted in transit and clients \
                 reject it by default unless --allow-insecure-http is passed — terminate TLS at a \
                 reverse proxy and advertise https:// instead"
            ));
        }
    }

    if has_https_endpoint && config.server.trusted_proxies.is_empty() {
        warnings.push(
            "server.advertised_endpoints includes https:// without server.trusted_proxies configured; \
             if oms runs behind a TLS reverse proxy (Caddy/Nginx/ALB), set server.trusted_proxies \
             (e.g. [\"127.0.0.1/32\"]) so per-IP rate limiting keys on client IPs instead of the proxy IP"
                .to_owned(),
        );
    }
}
