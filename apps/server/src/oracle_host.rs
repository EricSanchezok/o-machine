// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-side [`OracleHost`] serving the reserved `"oracle"` Control Plane namespace (`oracle.*`):
//! live multi-vendor LLM provider CRUD, AEAD-encrypted `<data-dir>/secrets/oracle.vault` credential
//! isolation, failover route management, `models.dev` catalog browsing & conditional refresh, and
//! cancellable connectivity probing for both saved and unsaved draft provider configurations.
//!
//! Strictly preserves runtime `Arc` acyclicity: holds only [`Weak<SignalBus>`], never a strong
//! `Arc<Gateway>` or `Arc<Kernel>`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Read as _, Write as _};
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use gateway::protocol::normalize_endpoint_url;
use kernel::gateway::{ControlContext, ControlNamespace};
use kernel::signal::SignalBus;
use kernel::store::{SecretStore, StateStore};
use kernel::{KernelError, Result as KernelResult, StoreErrorKind};
use oracle::{
    CatalogFetchOutcome, MODELS_DEV_API_URL, ModelCatalog, OracleConfig, OracleRouter,
    ProviderConfig, RouteConfig,
};
use proto::Value;
use proto::identity::FieldPatch;
use proto::oracle::{
    CatalogModelSummary, CatalogProviderSummary, CatalogRefreshResult, DraftProviderProbe,
    ModelOverride, ModelPricing, ORACLE_CONTROL_NAMESPACE, OracleProbeRequest, ProbeReport,
    ProviderDeleteResult, ProviderDetail, ProviderOrigin, ProviderPutRequest, ProviderPutResult,
    ProviderResetResult, ProviderSummary, RouteDeleteResult, RoutePutRequest, RoutePutResult,
    RouteResetResult, RouteSummary, RouteTarget, WireProtocol, is_valid_oracle_identifier,
};
use proto::signal::{RuntimeChangeKind, Signal};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use tracing::warn;
use zeroize::Zeroize;

use crate::assembly::{BaselineProvider, OracleBaseline};
use crate::error::{Result, ServerError};

const STATE_PROVIDERS_KEY: &str = "host:oracle:providers";
const STATE_ROUTES_KEY: &str = "host:oracle:routes";
const STATE_CATALOG_KEY: &str = "host:oracle:catalog";
const DEFAULT_PROBE_TIMEOUT_MS: u64 = 15_000;
const MIN_PROBE_TIMEOUT_MS: u64 = 1_000;
const MAX_PROBE_TIMEOUT_MS: u64 = 60_000;

const RESERVED_TRANSPORT_HEADERS: &[&str] =
    &["host", "content-length", "transfer-encoding", "connection"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum StoredProviderOverlay {
    Upsert(ManagedProviderRecord),
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManagedProviderRecord {
    protocol: WireProtocol,
    base_url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    models: BTreeMap<String, ModelOverride>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    clear_baseline_api_key: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    cleared_baseline_secret_headers: BTreeSet<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum StoredRouteOverlay {
    Upsert { targets: Vec<RouteTarget> },
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredCatalogCache {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    gzip_b64: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct StoredProviderSecrets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    secret_headers: BTreeMap<String, String>,
}

impl StoredProviderSecrets {
    fn is_empty(&self) -> bool {
        self.api_key.is_none() && self.secret_headers.is_empty()
    }
}

impl Drop for StoredProviderSecrets {
    fn drop(&mut self) {
        if let Some(key) = self.api_key.as_mut() {
            key.zeroize();
        }
        for value in self.secret_headers.values_mut() {
            value.zeroize();
        }
    }
}

impl fmt::Debug for StoredProviderSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredProviderSecrets")
            .field("has_api_key", &self.api_key.is_some())
            .field(
                "secret_header_keys",
                &self.secret_headers.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Default)]
struct OracleHostCache {
    provider_overlays: BTreeMap<String, StoredProviderOverlay>,
    route_overlays: BTreeMap<String, StoredRouteOverlay>,
    /// Non-secret vault metadata snapshot (`id -> (has_vault_api_key, secret_header_keys)`).
    vault_meta: BTreeMap<String, (bool, BTreeSet<String>)>,
    catalog_etag: Option<String>,
}

/// Host manager for remote `oracle.*` Control Plane RPCs backed by `StateStore` overlays and an
/// isolated AEAD-encrypted `"oracle"` secret vault.
pub struct OracleHost {
    router: Arc<OracleRouter>,
    baseline: OracleBaseline,
    state: Arc<dyn StateStore>,
    secrets: Arc<dyn SecretStore>,
    signals: RwLock<Option<Weak<SignalBus>>>,
    op_lock: Mutex<()>,
    catalog_url: String,
    cache: RwLock<OracleHostCache>,
}

impl fmt::Debug for OracleHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cache = self.cache.read().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("OracleHost")
            .field("baseline_providers", &self.baseline.providers.len())
            .field("provider_overlays", &cache.provider_overlays.len())
            .field("baseline_routes", &self.baseline.routes.len())
            .field("route_overlays", &cache.route_overlays.len())
            .finish_non_exhaustive()
    }
}

impl OracleHost {
    /// Creates an [`OracleHost`] bound to `router`, its immutable startup `baseline`, durable
    /// `state` store, and AEAD-encrypted `secrets` store (`namespace = "oracle"`).
    pub fn new(
        router: Arc<OracleRouter>,
        baseline: OracleBaseline,
        state: Arc<dyn StateStore>,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        Self::with_catalog_url(router, baseline, state, secrets, MODELS_DEV_API_URL)
    }

    fn with_catalog_url(
        router: Arc<OracleRouter>,
        baseline: OracleBaseline,
        state: Arc<dyn StateStore>,
        secrets: Arc<dyn SecretStore>,
        catalog_url: impl Into<String>,
    ) -> Self {
        Self {
            router,
            baseline,
            state,
            secrets,
            signals: RwLock::new(None),
            op_lock: Mutex::new(()),
            catalog_url: catalog_url.into(),
            cache: RwLock::new(OracleHostCache::default()),
        }
    }

    /// Attaches a weak [`SignalBus`] handle so mutations emit `RuntimeChanged(Oracle)` without
    /// introducing any `Arc` cycle with `Kernel` or `Gateway`.
    pub fn attach_signals(&self, signals: Weak<SignalBus>) {
        *self.signals.write().unwrap_or_else(PoisonError::into_inner) = Some(signals);
    }

    /// Returns a shared handle to the live [`OracleRouter`] for read-only runtime diagnostics.
    #[must_use]
    pub(crate) fn router(&self) -> Arc<OracleRouter> {
        Arc::clone(&self.router)
    }

    /// Recovers persisted catalog cache, provider/route overlays, and encrypted vault credentials
    /// from disk and atomically applies them onto [`OracleRouter`].
    pub async fn recover(&self) -> Result<()> {
        let _guard = self.op_lock.lock().await;

        let mut catalog_etag = None;
        if let Some(stored_cat) = self
            .state
            .get_typed::<StoredCatalogCache>(STATE_CATALOG_KEY)
            .await?
        {
            match decode_gzip_catalog(&stored_cat.gzip_b64) {
                Ok(catalog) => {
                    self.router.replace_catalog(catalog);
                    catalog_etag = stored_cat.etag;
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        "cached oracle models.dev catalog is unreadable; keeping built-in baseline"
                    );
                }
            }
        }

        let provider_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredProviderOverlay>>(STATE_PROVIDERS_KEY)
            .await?
            .unwrap_or_default();
        let route_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredRouteOverlay>>(STATE_ROUTES_KEY)
            .await?
            .unwrap_or_default();

        let (vault_secrets, vault_meta) = self.load_all_vault_secrets(&provider_overlays).await?;
        self.apply_to_router(&provider_overlays, &route_overlays, &vault_secrets);

        let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
        cache.provider_overlays = provider_overlays;
        cache.route_overlays = route_overlays;
        cache.vault_meta = vault_meta;
        cache.catalog_etag = catalog_etag;
        Ok(())
    }

    fn notify_oracle_changed(&self) {
        let weak = self
            .signals
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(bus) = weak.and_then(|w| w.upgrade()) {
            bus.publish_fact_with(|| Signal::RuntimeChanged {
                kind: RuntimeChangeKind::Oracle,
            });
        }
    }

    async fn load_all_vault_secrets(
        &self,
        overlays: &BTreeMap<String, StoredProviderOverlay>,
    ) -> Result<(
        BTreeMap<String, StoredProviderSecrets>,
        BTreeMap<String, (bool, BTreeSet<String>)>,
    )> {
        let mut ids: BTreeSet<String> = overlays.keys().cloned().collect();
        ids.extend(self.baseline.providers.keys().cloned());
        let mut secrets_map = BTreeMap::new();
        let mut meta_map = BTreeMap::new();

        for id in ids {
            let loaded = self.load_provider_secrets(&id).await?;
            if !loaded.is_empty() {
                let meta = (
                    loaded.api_key.is_some(),
                    loaded.secret_headers.keys().cloned().collect(),
                );
                meta_map.insert(id.clone(), meta);
                secrets_map.insert(id, loaded);
            }
        }
        Ok((secrets_map, meta_map))
    }

    async fn load_provider_secrets(&self, id: &str) -> Result<StoredProviderSecrets> {
        let key = provider_vault_key(id);
        let Some(mut raw) = self.secrets.get(ORACLE_CONTROL_NAMESPACE, &key).await? else {
            return Ok(StoredProviderSecrets::default());
        };
        let parsed = serde_json::from_str::<StoredProviderSecrets>(&raw).map_err(|err| {
            ServerError::Kernel(KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt oracle vault secret for provider '{id}': {err}"),
            ))
        });
        raw.zeroize();
        parsed
    }

    async fn save_provider_secrets(&self, id: &str, secrets: &StoredProviderSecrets) -> Result<()> {
        let key = provider_vault_key(id);
        if secrets.is_empty() {
            let _ = self.secrets.delete(ORACLE_CONTROL_NAMESPACE, &key).await?;
            return Ok(());
        }
        let encoded = serde_json::to_string(secrets).map_err(|err| {
            ServerError::Kernel(KernelError::store(
                StoreErrorKind::Serialization,
                format!("serialize oracle vault secret failed: {err}"),
            ))
        })?;
        self.secrets
            .set(ORACLE_CONTROL_NAMESPACE, &key, encoded)
            .await?;
        Ok(())
    }

    fn apply_to_router(
        &self,
        provider_overlays: &BTreeMap<String, StoredProviderOverlay>,
        route_overlays: &BTreeMap<String, StoredRouteOverlay>,
        vault_secrets: &BTreeMap<String, StoredProviderSecrets>,
    ) {
        let mut active_providers = BTreeMap::new();
        let mut all_provider_ids: BTreeSet<&str> =
            self.baseline.providers.keys().map(String::as_str).collect();
        all_provider_ids.extend(provider_overlays.keys().map(String::as_str));

        for id in all_provider_ids {
            if let Some(cfg) = self.resolve_effective_provider_config(
                id,
                provider_overlays.get(id),
                vault_secrets.get(id),
            ) {
                active_providers.insert(id.to_owned(), cfg);
            }
        }

        let mut active_routes = BTreeMap::new();
        let mut all_route_aliases: BTreeSet<&str> =
            self.baseline.routes.keys().map(String::as_str).collect();
        all_route_aliases.extend(route_overlays.keys().map(String::as_str));

        for alias in all_route_aliases {
            match route_overlays.get(alias) {
                Some(StoredRouteOverlay::Disabled) => {}
                Some(StoredRouteOverlay::Upsert { targets }) => {
                    active_routes.insert(alias.to_owned(), RouteConfig::new(targets.clone()));
                }
                None => {
                    if let Some(base) = self.baseline.routes.get(alias) {
                        active_routes.insert(alias.to_owned(), base.clone());
                    }
                }
            }
        }

        self.router
            .replace_providers_and_routes(active_providers, active_routes);
    }

    fn resolve_effective_provider_config(
        &self,
        id: &str,
        overlay: Option<&StoredProviderOverlay>,
        vault: Option<&StoredProviderSecrets>,
    ) -> Option<ProviderConfig> {
        let baseline = self.baseline.providers.get(id);
        match overlay {
            Some(StoredProviderOverlay::Disabled) => None,
            Some(StoredProviderOverlay::Upsert(rec)) => {
                if !rec.enabled {
                    return None;
                }
                let api_key = vault.and_then(|v| v.api_key.clone()).or_else(|| {
                    if rec.clear_baseline_api_key {
                        None
                    } else {
                        baseline.and_then(|b| b.config.api_key.clone())
                    }
                });
                let mut headers = rec.headers.clone();
                if let Some(base) = baseline {
                    for (k, v) in &base.secret_headers {
                        if !rec.cleared_baseline_secret_headers.contains(k) {
                            headers.insert(k.clone(), v.clone());
                        }
                    }
                }
                if let Some(v) = vault {
                    for (k, val) in &v.secret_headers {
                        headers.insert(k.clone(), val.clone());
                    }
                }
                let mut cfg = ProviderConfig::new(rec.protocol, &rec.base_url, api_key);
                cfg.headers = headers;
                cfg.models.clone_from(&rec.models);
                Some(cfg)
            }
            None => baseline.map(|b| b.config.clone()),
        }
    }

    fn build_provider_detail_from_cache(
        &self,
        cache: &OracleHostCache,
        catalog: &ModelCatalog,
        id: &str,
    ) -> Option<ProviderDetail> {
        let baseline = self.baseline.providers.get(id);
        let overlay = cache.provider_overlays.get(id);
        if baseline.is_none() && overlay.is_none() {
            return None;
        }
        let vault_meta = cache.vault_meta.get(id);
        let catalog_model_count = catalog.provider(id).map_or(0, |p| p.models.len());

        let origin = baseline.map_or(ProviderOrigin::Managed, |b| b.origin);
        let overridden = baseline.is_some() && overlay.is_some();

        match overlay {
            Some(StoredProviderOverlay::Disabled) => {
                let base = baseline?;
                let mut header_keys: Vec<String> = base.public_headers.keys().cloned().collect();
                header_keys.sort();
                let mut secret_header_keys: Vec<String> =
                    base.secret_headers.keys().cloned().collect();
                secret_header_keys.sort();
                Some(ProviderDetail {
                    summary: ProviderSummary {
                        id: id.to_owned(),
                        protocol: base.config.protocol,
                        base_url: base.config.base_url.clone(),
                        has_api_key: base.config.api_key.is_some(),
                        header_keys,
                        secret_header_keys,
                        model_override_count: base.config.models.len(),
                        catalog_model_count,
                        origin,
                        overridden: true,
                        enabled: false,
                    },
                    headers: base.public_headers.clone(),
                    models: base.config.models.clone(),
                })
            }
            Some(StoredProviderOverlay::Upsert(rec)) => {
                let has_vault_key = vault_meta.is_some_and(|(has_key, _)| *has_key);
                let has_baseline_key = !rec.clear_baseline_api_key
                    && baseline.is_some_and(|b| b.config.api_key.is_some());
                let mut secret_keys: BTreeSet<String> = BTreeSet::new();
                if let Some(base) = baseline {
                    for k in base.secret_headers.keys() {
                        if !rec.cleared_baseline_secret_headers.contains(k) {
                            secret_keys.insert(k.clone());
                        }
                    }
                }
                if let Some((_, vkeys)) = vault_meta {
                    secret_keys.extend(vkeys.iter().cloned());
                }
                let header_keys: Vec<String> = rec.headers.keys().cloned().collect();
                let secret_header_keys: Vec<String> = secret_keys.into_iter().collect();
                Some(ProviderDetail {
                    summary: ProviderSummary {
                        id: id.to_owned(),
                        protocol: rec.protocol,
                        base_url: rec.base_url.clone(),
                        has_api_key: has_vault_key || has_baseline_key,
                        header_keys,
                        secret_header_keys,
                        model_override_count: rec.models.len(),
                        catalog_model_count,
                        origin,
                        overridden,
                        enabled: rec.enabled,
                    },
                    headers: rec.headers.clone(),
                    models: rec.models.clone(),
                })
            }
            None => {
                let base = baseline?;
                let header_keys: Vec<String> = base.public_headers.keys().cloned().collect();
                let secret_header_keys: Vec<String> = base.secret_headers.keys().cloned().collect();
                Some(ProviderDetail {
                    summary: ProviderSummary {
                        id: id.to_owned(),
                        protocol: base.config.protocol,
                        base_url: base.config.base_url.clone(),
                        has_api_key: base.config.api_key.is_some(),
                        header_keys,
                        secret_header_keys,
                        model_override_count: base.config.models.len(),
                        catalog_model_count,
                        origin,
                        overridden: false,
                        enabled: true,
                    },
                    headers: base.public_headers.clone(),
                    models: base.config.models.clone(),
                })
            }
        }
    }

    fn list_providers(&self) -> Vec<ProviderSummary> {
        let cache = self.cache.read().unwrap_or_else(PoisonError::into_inner);
        let catalog = self.router.catalog();
        let mut ids: BTreeSet<&str> = self.baseline.providers.keys().map(String::as_str).collect();
        ids.extend(cache.provider_overlays.keys().map(String::as_str));

        ids.into_iter()
            .filter_map(|id| self.build_provider_detail_from_cache(&cache, &catalog, id))
            .map(|detail| detail.summary)
            .collect()
    }

    fn get_provider(&self, id: &str) -> KernelResult<ProviderDetail> {
        validate_identifier("provider id", id)?;
        let cache = self.cache.read().unwrap_or_else(PoisonError::into_inner);
        let catalog = self.router.catalog();
        self.build_provider_detail_from_cache(&cache, &catalog, id)
            .ok_or_else(|| KernelError::NotFound(format!("oracle provider '{id}' not found")))
    }

    async fn put_provider(&self, req: ProviderPutRequest) -> KernelResult<ProviderPutResult> {
        let base_url = validate_provider_put(&req)?;
        let _guard = self.op_lock.lock().await;

        let mut provider_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredProviderOverlay>>(STATE_PROVIDERS_KEY)
            .await?
            .unwrap_or_default();
        let route_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredRouteOverlay>>(STATE_ROUTES_KEY)
            .await?
            .unwrap_or_default();

        let baseline = self.baseline.providers.get(&req.id);
        let existed_before = baseline.is_some() || provider_overlays.contains_key(&req.id);
        let existing_record = match provider_overlays.get(&req.id) {
            Some(StoredProviderOverlay::Upsert(rec)) => Some(rec.clone()),
            _ => None,
        };
        let mut vault_entry = self
            .load_provider_secrets(&req.id)
            .await
            .map_err(map_oracle_host_err)?;

        let record = merge_provider_put(
            &req,
            base_url,
            baseline,
            existing_record.as_ref(),
            &mut vault_entry,
        )?;

        self.save_provider_secrets(&req.id, &vault_entry)
            .await
            .map_err(map_oracle_host_err)?;
        provider_overlays.insert(req.id.clone(), StoredProviderOverlay::Upsert(record));
        self.state
            .set_typed(STATE_PROVIDERS_KEY, &provider_overlays)
            .await?;

        let (all_vault, vault_meta) = self
            .load_all_vault_secrets(&provider_overlays)
            .await
            .map_err(map_oracle_host_err)?;
        self.apply_to_router(&provider_overlays, &route_overlays, &all_vault);

        let detail = {
            let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
            cache.provider_overlays = provider_overlays;
            cache.route_overlays = route_overlays;
            cache.vault_meta = vault_meta;
            let catalog = self.router.catalog();
            self.build_provider_detail_from_cache(&cache, &catalog, &req.id)
                .ok_or_else(|| {
                    KernelError::NotFound(format!("oracle provider '{}' not found", req.id))
                })?
        };
        self.notify_oracle_changed();
        Ok(ProviderPutResult {
            provider: detail,
            created: !existed_before,
        })
    }

    async fn delete_provider(&self, id: &str) -> KernelResult<ProviderDeleteResult> {
        validate_identifier("provider id", id)?;
        let _guard = self.op_lock.lock().await;

        let mut provider_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredProviderOverlay>>(STATE_PROVIDERS_KEY)
            .await?
            .unwrap_or_default();
        let route_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredRouteOverlay>>(STATE_ROUTES_KEY)
            .await?
            .unwrap_or_default();

        let has_baseline = self.baseline.providers.contains_key(id);
        let has_overlay = provider_overlays.contains_key(id);
        if !has_baseline && !has_overlay {
            return Err(KernelError::NotFound(format!(
                "oracle provider '{id}' not found"
            )));
        }

        let _ = self
            .secrets
            .delete(ORACLE_CONTROL_NAMESPACE, &provider_vault_key(id))
            .await?;

        let disabled_bootstrap = if has_baseline {
            provider_overlays.insert(id.to_owned(), StoredProviderOverlay::Disabled);
            true
        } else {
            provider_overlays.remove(id);
            false
        };

        self.state
            .set_typed(STATE_PROVIDERS_KEY, &provider_overlays)
            .await?;

        let (all_vault, vault_meta) = self
            .load_all_vault_secrets(&provider_overlays)
            .await
            .map_err(map_oracle_host_err)?;
        self.apply_to_router(&provider_overlays, &route_overlays, &all_vault);

        {
            let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
            cache.provider_overlays = provider_overlays;
            cache.route_overlays = route_overlays;
            cache.vault_meta = vault_meta;
        }
        self.notify_oracle_changed();

        Ok(ProviderDeleteResult {
            id: id.to_owned(),
            removed: true,
            disabled_bootstrap,
        })
    }

    async fn reset_provider(&self, id: &str) -> KernelResult<ProviderResetResult> {
        validate_identifier("provider id", id)?;
        let _guard = self.op_lock.lock().await;

        let mut provider_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredProviderOverlay>>(STATE_PROVIDERS_KEY)
            .await?
            .unwrap_or_default();
        let route_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredRouteOverlay>>(STATE_ROUTES_KEY)
            .await?
            .unwrap_or_default();

        let has_baseline = self.baseline.providers.contains_key(id);
        let has_overlay = provider_overlays.contains_key(id);
        if !has_baseline && !has_overlay {
            return Err(KernelError::NotFound(format!(
                "oracle provider '{id}' not found"
            )));
        }

        let cleared_secret = self
            .secrets
            .delete(ORACLE_CONTROL_NAMESPACE, &provider_vault_key(id))
            .await?;
        let cleared_overlay = provider_overlays.remove(id).is_some();
        self.state
            .set_typed(STATE_PROVIDERS_KEY, &provider_overlays)
            .await?;

        let (all_vault, vault_meta) = self
            .load_all_vault_secrets(&provider_overlays)
            .await
            .map_err(map_oracle_host_err)?;
        self.apply_to_router(&provider_overlays, &route_overlays, &all_vault);

        let provider = {
            let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
            cache.provider_overlays = provider_overlays;
            cache.route_overlays = route_overlays;
            cache.vault_meta = vault_meta;
            let catalog = self.router.catalog();
            self.build_provider_detail_from_cache(&cache, &catalog, id)
        };
        if cleared_overlay || cleared_secret {
            self.notify_oracle_changed();
        }

        Ok(ProviderResetResult {
            id: id.to_owned(),
            cleared_override: cleared_overlay || cleared_secret,
            provider,
        })
    }

    fn build_route_summary_from_cache(
        &self,
        cache: &OracleHostCache,
        alias: &str,
    ) -> Option<RouteSummary> {
        let baseline = self.baseline.routes.get(alias);
        let overlay = cache.route_overlays.get(alias);
        let origin = if baseline.is_some() {
            ProviderOrigin::Config
        } else {
            ProviderOrigin::Managed
        };
        match overlay {
            Some(StoredRouteOverlay::Disabled) => baseline.map(|base| RouteSummary {
                alias: alias.to_owned(),
                targets: base.targets.clone(),
                origin,
                overridden: true,
                enabled: false,
            }),
            Some(StoredRouteOverlay::Upsert { targets }) => Some(RouteSummary {
                alias: alias.to_owned(),
                targets: targets.clone(),
                origin,
                overridden: baseline.is_some(),
                enabled: true,
            }),
            None => baseline.map(|base| RouteSummary {
                alias: alias.to_owned(),
                targets: base.targets.clone(),
                origin,
                overridden: false,
                enabled: true,
            }),
        }
    }

    fn list_routes(&self) -> Vec<RouteSummary> {
        let cache = self.cache.read().unwrap_or_else(PoisonError::into_inner);
        let mut aliases: BTreeSet<&str> = self.baseline.routes.keys().map(String::as_str).collect();
        aliases.extend(cache.route_overlays.keys().map(String::as_str));

        aliases
            .into_iter()
            .filter_map(|alias| self.build_route_summary_from_cache(&cache, alias))
            .collect()
    }

    async fn put_route(&self, req: RoutePutRequest) -> KernelResult<RoutePutResult> {
        validate_identifier("route alias", &req.alias)?;
        if req.targets.is_empty() {
            return Err(KernelError::InvalidArgument(
                "route targets must contain at least one target".to_owned(),
            ));
        }
        let mut clean_targets = Vec::with_capacity(req.targets.len());
        for target in req.targets {
            validate_identifier("route target provider", &target.provider)?;
            let model = target.model.trim();
            if model.is_empty() {
                return Err(KernelError::InvalidArgument(
                    "route target model must not be empty".to_owned(),
                ));
            }
            clean_targets.push(RouteTarget::new(target.provider, model));
        }

        let _guard = self.op_lock.lock().await;
        let provider_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredProviderOverlay>>(STATE_PROVIDERS_KEY)
            .await?
            .unwrap_or_default();
        let mut route_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredRouteOverlay>>(STATE_ROUTES_KEY)
            .await?
            .unwrap_or_default();

        let existed_before = self.baseline.routes.contains_key(&req.alias)
            || route_overlays.contains_key(&req.alias);
        route_overlays.insert(
            req.alias.clone(),
            StoredRouteOverlay::Upsert {
                targets: clean_targets,
            },
        );
        self.state
            .set_typed(STATE_ROUTES_KEY, &route_overlays)
            .await?;

        let (all_vault, vault_meta) = self
            .load_all_vault_secrets(&provider_overlays)
            .await
            .map_err(map_oracle_host_err)?;
        self.apply_to_router(&provider_overlays, &route_overlays, &all_vault);

        let route = {
            let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
            cache.provider_overlays = provider_overlays;
            cache.route_overlays = route_overlays;
            cache.vault_meta = vault_meta;
            self.build_route_summary_from_cache(&cache, &req.alias)
                .ok_or_else(|| {
                    KernelError::NotFound(format!("oracle route '{}' not found", req.alias))
                })?
        };
        self.notify_oracle_changed();
        Ok(RoutePutResult {
            route,
            created: !existed_before,
        })
    }

    async fn delete_route(&self, alias: &str) -> KernelResult<RouteDeleteResult> {
        validate_identifier("route alias", alias)?;
        let _guard = self.op_lock.lock().await;

        let provider_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredProviderOverlay>>(STATE_PROVIDERS_KEY)
            .await?
            .unwrap_or_default();
        let mut route_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredRouteOverlay>>(STATE_ROUTES_KEY)
            .await?
            .unwrap_or_default();

        let has_baseline = self.baseline.routes.contains_key(alias);
        let has_overlay = route_overlays.contains_key(alias);
        if !has_baseline && !has_overlay {
            return Err(KernelError::NotFound(format!(
                "oracle route '{alias}' not found"
            )));
        }

        let disabled_bootstrap = if has_baseline {
            route_overlays.insert(alias.to_owned(), StoredRouteOverlay::Disabled);
            true
        } else {
            route_overlays.remove(alias);
            false
        };
        self.state
            .set_typed(STATE_ROUTES_KEY, &route_overlays)
            .await?;

        let (all_vault, vault_meta) = self
            .load_all_vault_secrets(&provider_overlays)
            .await
            .map_err(map_oracle_host_err)?;
        self.apply_to_router(&provider_overlays, &route_overlays, &all_vault);

        {
            let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
            cache.provider_overlays = provider_overlays;
            cache.route_overlays = route_overlays;
            cache.vault_meta = vault_meta;
        }
        self.notify_oracle_changed();

        Ok(RouteDeleteResult {
            alias: alias.to_owned(),
            removed: true,
            disabled_bootstrap,
        })
    }

    async fn reset_route(&self, alias: &str) -> KernelResult<RouteResetResult> {
        validate_identifier("route alias", alias)?;
        let _guard = self.op_lock.lock().await;

        let provider_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredProviderOverlay>>(STATE_PROVIDERS_KEY)
            .await?
            .unwrap_or_default();
        let mut route_overlays = self
            .state
            .get_typed::<BTreeMap<String, StoredRouteOverlay>>(STATE_ROUTES_KEY)
            .await?
            .unwrap_or_default();

        let has_baseline = self.baseline.routes.contains_key(alias);
        let has_overlay = route_overlays.contains_key(alias);
        if !has_baseline && !has_overlay {
            return Err(KernelError::NotFound(format!(
                "oracle route '{alias}' not found"
            )));
        }

        let cleared_override = route_overlays.remove(alias).is_some();
        self.state
            .set_typed(STATE_ROUTES_KEY, &route_overlays)
            .await?;

        let (all_vault, vault_meta) = self
            .load_all_vault_secrets(&provider_overlays)
            .await
            .map_err(map_oracle_host_err)?;
        self.apply_to_router(&provider_overlays, &route_overlays, &all_vault);

        let route = {
            let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
            cache.provider_overlays = provider_overlays;
            cache.route_overlays = route_overlays;
            cache.vault_meta = vault_meta;
            self.build_route_summary_from_cache(&cache, alias)
        };
        if cleared_override {
            self.notify_oracle_changed();
        }

        Ok(RouteResetResult {
            alias: alias.to_owned(),
            cleared_override,
            route,
        })
    }

    fn catalog_providers(&self, query: Option<&str>) -> Vec<CatalogProviderSummary> {
        let catalog = self.router.catalog();
        let active: BTreeSet<String> = self.router.provider_ids().into_iter().collect();
        let needle = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        catalog
            .providers()
            .filter(|p| match &needle {
                None => true,
                Some(q) => {
                    p.id.to_ascii_lowercase().contains(q) || p.name.to_ascii_lowercase().contains(q)
                }
            })
            .map(|p| CatalogProviderSummary {
                id: p.id.clone(),
                name: p.name.clone(),
                protocol: p.protocol,
                base_url: p.base_url.clone(),
                env_vars: p.env.clone(),
                model_count: p.models.len(),
                configured: active.contains(&p.id),
            })
            .collect()
    }

    fn catalog_models(
        &self,
        provider_id: &str,
        query: Option<&str>,
        include_deprecated: bool,
    ) -> KernelResult<Vec<CatalogModelSummary>> {
        let catalog = self.router.catalog();
        let Some(provider) = catalog.provider(provider_id.trim()) else {
            return Err(KernelError::NotFound(format!(
                "catalog provider '{}' not found",
                provider_id.trim()
            )));
        };
        let needle = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        Ok(provider
            .models
            .values()
            .filter(|m| include_deprecated || !m.deprecated)
            .filter(|m| match &needle {
                None => true,
                Some(q) => m.spec.id.to_ascii_lowercase().contains(q),
            })
            .map(|m| CatalogModelSummary {
                id: m.spec.id.clone(),
                vendor: provider.id.clone(),
                supported_mimes: m.spec.supported_mimes.clone(),
                max_context_tokens: m.spec.max_context_tokens,
                max_output_tokens: m.spec.max_output_tokens,
                pricing: m.pricing,
                supports_reasoning: m.supports_reasoning,
                supports_tool_call: m.supports_tool_call,
                deprecated: m.deprecated,
            })
            .collect())
    }

    async fn refresh_catalog(&self, ctx: &ControlContext) -> KernelResult<CatalogRefreshResult> {
        let _guard = self.op_lock.lock().await;
        let current_etag = self
            .cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .catalog_etag
            .clone();

        let fetch_fut = ModelCatalog::fetch_models_dev(
            self.router.http_client(),
            &self.catalog_url,
            current_etag.as_deref(),
        );
        let outcome = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return Err(KernelError::Cancelled),
            res = fetch_fut => res?,
        };

        match outcome {
            CatalogFetchOutcome::NotModified => {
                let cat = self.router.catalog();
                let (provider_count, model_count) = catalog_counts(&cat);
                Ok(CatalogRefreshResult {
                    updated: false,
                    provider_count,
                    model_count,
                    etag: current_etag,
                })
            }
            CatalogFetchOutcome::Updated {
                catalog,
                etag,
                raw_json,
            } => {
                let gzip_b64 = encode_gzip_catalog(&raw_json)?;
                let cached = StoredCatalogCache {
                    etag: etag.clone(),
                    gzip_b64,
                };
                self.state.set_typed(STATE_CATALOG_KEY, &cached).await?;
                let (provider_count, model_count) = catalog_counts(&catalog);
                self.router.replace_catalog(catalog);
                self.cache
                    .write()
                    .unwrap_or_else(PoisonError::into_inner)
                    .catalog_etag
                    .clone_from(&etag);
                self.notify_oracle_changed();
                Ok(CatalogRefreshResult {
                    updated: true,
                    provider_count,
                    model_count,
                    etag,
                })
            }
        }
    }

    async fn probe(
        &self,
        req: OracleProbeRequest,
        ctx: &ControlContext,
    ) -> KernelResult<ProbeReport> {
        let model = req.model.trim();
        if model.is_empty() {
            return Err(KernelError::InvalidArgument(
                "probe model must not be empty".to_owned(),
            ));
        }
        let timeout_ms = req
            .timeout_ms
            .unwrap_or(DEFAULT_PROBE_TIMEOUT_MS)
            .clamp(MIN_PROBE_TIMEOUT_MS, MAX_PROBE_TIMEOUT_MS);
        let timeout = Duration::from_millis(timeout_ms);

        let Some(draft) = req.draft_provider.as_ref() else {
            return self
                .router
                .probe_model_with_cancel(model, timeout, &ctx.cancel)
                .await;
        };

        let (ephemeral_provider, target_provider_id) =
            self.build_draft_provider_config(draft, model).await?;
        let probe_target = if model.contains('/') {
            model.to_owned()
        } else {
            format!("{target_provider_id}/{model}")
        };

        let mut cfg = OracleConfig::default();
        cfg.providers.insert(target_provider_id, ephemeral_provider);
        let ephemeral = OracleRouter::with_client(
            cfg,
            self.router.catalog(),
            self.router.http_client().clone(),
        );
        ephemeral
            .probe_model_with_cancel(&probe_target, timeout, &ctx.cancel)
            .await
    }

    async fn build_draft_provider_config(
        &self,
        draft: &DraftProviderProbe,
        model: &str,
    ) -> KernelResult<(ProviderConfig, String)> {
        let base_url = validate_http_base_url(&draft.base_url)?;
        validate_headers("draft_provider.headers", &draft.headers)?;
        validate_headers("draft_provider.secret_headers", &draft.secret_headers)?;
        if let FieldPatch::Set(ref key) = draft.api_key
            && key.trim().is_empty()
        {
            return Err(KernelError::InvalidArgument(
                "draft_provider.api_key cannot be empty; use clear to omit it".to_owned(),
            ));
        }

        let mut reused_api_key: Option<String> = None;
        let mut reused_secret_headers: BTreeMap<String, String> = BTreeMap::new();
        let mut reused_models: BTreeMap<String, ModelOverride> = BTreeMap::new();

        if let Some(src_id) = draft.reuse_secrets_from_provider.as_deref() {
            validate_identifier("reuse_secrets_from_provider", src_id)?;
            let overlay_snapshot = {
                let cache = self.cache.read().unwrap_or_else(PoisonError::into_inner);
                let exists = self.baseline.providers.contains_key(src_id)
                    || cache.provider_overlays.contains_key(src_id);
                if !exists {
                    return Err(KernelError::NotFound(format!(
                        "oracle provider '{src_id}' not found for secret reuse"
                    )));
                }
                cache.provider_overlays.get(src_id).cloned()
            };
            let vault = self
                .load_provider_secrets(src_id)
                .await
                .map_err(map_oracle_host_err)?;
            let base = self.baseline.providers.get(src_id);

            match overlay_snapshot {
                Some(StoredProviderOverlay::Upsert(rec)) => {
                    reused_api_key = vault.api_key.clone().or_else(|| {
                        if rec.clear_baseline_api_key {
                            None
                        } else {
                            base.and_then(|b| b.config.api_key.clone())
                        }
                    });
                    if let Some(b) = base {
                        for (k, v) in &b.secret_headers {
                            if !rec.cleared_baseline_secret_headers.contains(k) {
                                reused_secret_headers.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    for (k, v) in &vault.secret_headers {
                        reused_secret_headers.insert(k.clone(), v.clone());
                    }
                    reused_models = rec.models;
                }
                Some(StoredProviderOverlay::Disabled) | None => {
                    if let Some(b) = base {
                        reused_api_key.clone_from(&b.config.api_key);
                        reused_secret_headers.clone_from(&b.secret_headers);
                        reused_models.clone_from(&b.config.models);
                    }
                }
            }
        }

        let api_key = match &draft.api_key {
            FieldPatch::Unchanged => reused_api_key,
            FieldPatch::Set(v) => Some(v.trim().to_owned()),
            FieldPatch::Clear => None,
        };

        for (k, v) in &draft.secret_headers {
            reused_secret_headers.insert(k.clone(), v.clone());
        }

        let mut combined_headers = draft.headers.clone();
        for (k, v) in reused_secret_headers {
            combined_headers.insert(k, v);
        }

        let target_provider_id = if let Some((prefix, _)) = model.split_once('/') {
            let trimmed_prefix = prefix.trim();
            if is_valid_oracle_identifier(trimmed_prefix) {
                trimmed_prefix.to_owned()
            } else {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid provider prefix '{trimmed_prefix}' in probe model '{model}'"
                )));
            }
        } else {
            draft
                .reuse_secrets_from_provider
                .clone()
                .unwrap_or_else(|| "draft".to_owned())
        };

        let mut provider = ProviderConfig::new(draft.protocol, base_url, api_key);
        provider.headers = combined_headers;
        provider.models = reused_models;
        Ok((provider, target_provider_id))
    }

    /// Returns the declarative [`proto::ControlServiceSpec`] describing all 13 `oracle.*` actions
    /// for public `control.list` introspection.
    #[must_use]
    pub fn control_service_spec() -> proto::ControlServiceSpec {
        use proto::{ContractVersion, ControlActionSpec, InterfaceContract};
        let mut spec = proto::ControlServiceSpec::new(ORACLE_CONTROL_NAMESPACE)
            .with_description("Host LLM provider, failover route, catalog, and probe control");
        if let Ok(iface) =
            InterfaceContract::new(ORACLE_CONTROL_NAMESPACE, ContractVersion::new(1, 0))
        {
            spec = spec.with_interface(iface);
        }
        spec.with_actions(vec![
            ControlActionSpec::new(
                "provider.list",
                "List configured and discovered LLM providers",
            ),
            ControlActionSpec::new(
                "provider.get",
                "Inspect a single provider including non-secret headers and models",
            ),
            ControlActionSpec::new(
                "provider.put",
                "Create or update a provider and its AEAD-encrypted credentials",
            ),
            ControlActionSpec::new(
                "provider.delete",
                "Delete or disable a configured LLM provider",
            ),
            ControlActionSpec::new(
                "provider.reset",
                "Reset a provider overlay back to config/env baseline",
            ),
            ControlActionSpec::new("route.list", "List configured failover model routes"),
            ControlActionSpec::new("route.put", "Create or update a failover route alias"),
            ControlActionSpec::new("route.delete", "Delete or disable a model route alias"),
            ControlActionSpec::new(
                "route.reset",
                "Reset a route overlay back to config baseline",
            ),
            ControlActionSpec::new(
                "catalog.providers",
                "Search known provider entries in the models.dev catalog",
            ),
            ControlActionSpec::new("catalog.models", "List catalog models for a given provider"),
            ControlActionSpec::new(
                "catalog.refresh",
                "Conditionally refresh the cached models.dev catalog via ETag",
            ),
            ControlActionSpec::new(
                "probe",
                "Run a live cancellable inference probe against a saved or draft provider",
            ),
        ])
    }
}

#[derive(Deserialize)]
struct IdPayload {
    id: String,
}

#[derive(Deserialize)]
struct AliasPayload {
    alias: String,
}

#[derive(Default, Deserialize)]
struct CatalogProvidersPayload {
    #[serde(default)]
    query: Option<String>,
}

#[derive(Deserialize)]
struct CatalogModelsPayload {
    provider: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    include_deprecated: bool,
}

#[async_trait]
impl ControlNamespace for OracleHost {
    async fn handle(
        &self,
        action: &str,
        payload: Value,
        ctx: ControlContext,
    ) -> KernelResult<Value> {
        match action {
            "provider.list" => Ok(json!({ "providers": self.list_providers() })),
            "provider.get" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let detail = self.get_provider(&req.id)?;
                Ok(json!({ "provider": detail }))
            }
            "provider.put" => {
                let req: ProviderPutRequest = decode_payload(action, payload)?;
                let res = self.put_provider(req).await?;
                to_json_value(res)
            }
            "provider.delete" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let res = self.delete_provider(&req.id).await?;
                to_json_value(res)
            }
            "provider.reset" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let res = self.reset_provider(&req.id).await?;
                to_json_value(res)
            }
            "route.list" => Ok(json!({ "routes": self.list_routes() })),
            "route.put" => {
                let req: RoutePutRequest = decode_payload(action, payload)?;
                let res = self.put_route(req).await?;
                to_json_value(res)
            }
            "route.delete" => {
                let req: AliasPayload = decode_payload(action, payload)?;
                let res = self.delete_route(&req.alias).await?;
                to_json_value(res)
            }
            "route.reset" => {
                let req: AliasPayload = decode_payload(action, payload)?;
                let res = self.reset_route(&req.alias).await?;
                to_json_value(res)
            }
            "catalog.providers" => {
                let req: CatalogProvidersPayload = decode_payload(action, payload)?;
                let providers = self.catalog_providers(req.query.as_deref());
                Ok(json!({ "providers": providers }))
            }
            "catalog.models" => {
                let req: CatalogModelsPayload = decode_payload(action, payload)?;
                let models = self.catalog_models(
                    &req.provider,
                    req.query.as_deref(),
                    req.include_deprecated,
                )?;
                Ok(json!({ "models": models }))
            }
            "catalog.refresh" => {
                let res = self.refresh_catalog(&ctx).await?;
                to_json_value(res)
            }
            "probe" => {
                let req: OracleProbeRequest = decode_payload(action, payload)?;
                let report = self.probe(req, &ctx).await?;
                to_json_value(report)
            }
            other => Err(KernelError::InvalidArgument(format!(
                "unknown oracle control action '{other}'"
            ))),
        }
    }
}

fn validate_provider_put(req: &ProviderPutRequest) -> KernelResult<String> {
    validate_identifier("provider id", &req.id)?;
    let base_url = validate_http_base_url(&req.base_url)?;
    if let Some(headers) = req.headers.as_ref() {
        validate_headers("headers", headers)?;
    }
    if let Some(secret_patches) = req.secret_headers.as_ref() {
        validate_secret_header_patches(secret_patches)?;
    }
    if let Some(models) = req.models.as_ref() {
        validate_model_overrides(models)?;
    }
    if let FieldPatch::Set(ref key) = req.api_key
        && key.trim().is_empty()
    {
        return Err(KernelError::InvalidArgument(
            "api_key cannot be empty; use clear to remove it".to_owned(),
        ));
    }
    Ok(base_url)
}

fn merge_provider_put(
    req: &ProviderPutRequest,
    base_url: String,
    baseline: Option<&BaselineProvider>,
    existing_record: Option<&ManagedProviderRecord>,
    vault_entry: &mut StoredProviderSecrets,
) -> KernelResult<ManagedProviderRecord> {
    let mut clear_baseline_api_key = existing_record.is_some_and(|r| r.clear_baseline_api_key);
    match &req.api_key {
        FieldPatch::Unchanged => {}
        FieldPatch::Set(raw) => {
            vault_entry.api_key = Some(raw.trim().to_owned());
            clear_baseline_api_key = false;
        }
        FieldPatch::Clear => {
            vault_entry.api_key = None;
            clear_baseline_api_key = true;
        }
    }

    let headers = match &req.headers {
        Some(h) => h.clone(),
        None => existing_record
            .map(|r| r.headers.clone())
            .or_else(|| baseline.map(|b| b.public_headers.clone()))
            .unwrap_or_default(),
    };

    let mut cleared_baseline_secret_headers =
        existing_record.map_or_default(|r| r.cleared_baseline_secret_headers.clone());

    if let Some(patches) = &req.secret_headers {
        for (k, patch) in patches {
            match patch {
                FieldPatch::Unchanged => {}
                FieldPatch::Set(v) => {
                    vault_entry.secret_headers.insert(k.clone(), v.clone());
                    cleared_baseline_secret_headers.remove(k);
                }
                FieldPatch::Clear => {
                    vault_entry.secret_headers.remove(k);
                    if baseline.is_some_and(|b| b.secret_headers.contains_key(k)) {
                        cleared_baseline_secret_headers.insert(k.clone());
                    }
                }
            }
        }
    }

    let mut active_secret_keys: BTreeSet<String> = vault_entry
        .secret_headers
        .keys()
        .map(|k| k.to_ascii_lowercase())
        .collect();
    if let Some(base) = baseline {
        for k in base.secret_headers.keys() {
            if !cleared_baseline_secret_headers.contains(k) {
                active_secret_keys.insert(k.to_ascii_lowercase());
            }
        }
    }
    for pub_key in headers.keys() {
        if active_secret_keys.contains(&pub_key.to_ascii_lowercase()) {
            return Err(KernelError::InvalidArgument(format!(
                "header '{pub_key}' cannot appear in both headers and secret_headers"
            )));
        }
    }

    let models = match &req.models {
        Some(m) => m.clone(),
        None => existing_record
            .map(|r| r.models.clone())
            .or_else(|| baseline.map(|b| b.config.models.clone()))
            .unwrap_or_default(),
    };
    let enabled = req
        .enabled
        .unwrap_or_else(|| existing_record.is_none_or(|r| r.enabled));

    Ok(ManagedProviderRecord {
        protocol: req.protocol,
        base_url,
        headers,
        models,
        enabled,
        clear_baseline_api_key,
        cleared_baseline_secret_headers,
    })
}

fn provider_vault_key(id: &str) -> String {
    format!("provider:{id}")
}

fn validate_identifier(label: &str, raw: &str) -> KernelResult<()> {
    if !is_valid_oracle_identifier(raw) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid {label} '{raw}' (expected 1..=64 ASCII [a-zA-Z0-9._-], no '/' or '__')"
        )));
    }
    Ok(())
}

fn validate_http_base_url(raw: &str) -> KernelResult<String> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(KernelError::InvalidArgument(format!(
            "base_url must begin with http:// or https:// (got '{raw}')"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(KernelError::InvalidArgument(
            "base_url must not contain control characters".to_owned(),
        ));
    }
    normalize_endpoint_url(trimmed).map_err(|err| KernelError::InvalidArgument(err.to_string()))
}

fn validate_header_name(field: &str, name: &str) -> KernelResult<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name {
        return Err(KernelError::InvalidArgument(format!(
            "{field} header name '{name}' must be non-empty without surrounding whitespace"
        )));
    }
    if !trimmed.bytes().all(is_http_token_byte) {
        return Err(KernelError::InvalidArgument(format!(
            "{field} contains invalid HTTP header name '{name}'"
        )));
    }
    let lower = trimmed.to_ascii_lowercase();
    if RESERVED_TRANSPORT_HEADERS.contains(&lower.as_str()) {
        return Err(KernelError::InvalidArgument(format!(
            "{field} must not override reserved HTTP transport header '{name}'"
        )));
    }
    Ok(())
}

fn validate_header_value(field: &str, name: &str, value: &str) -> KernelResult<()> {
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err(KernelError::InvalidArgument(format!(
            "{field} header '{name}' contains invalid control characters"
        )));
    }
    Ok(())
}

fn validate_headers(field: &str, headers: &BTreeMap<String, String>) -> KernelResult<()> {
    let mut seen_lower = BTreeSet::new();
    for (k, v) in headers {
        validate_header_name(field, k)?;
        validate_header_value(field, k, v)?;
        if !seen_lower.insert(k.to_ascii_lowercase()) {
            return Err(KernelError::InvalidArgument(format!(
                "{field} contains duplicate header name '{k}' (case-insensitive)"
            )));
        }
    }
    Ok(())
}

fn validate_secret_header_patches(
    patches: &BTreeMap<String, FieldPatch<String>>,
) -> KernelResult<()> {
    let mut seen_lower = BTreeSet::new();
    for (k, patch) in patches {
        validate_header_name("secret_headers", k)?;
        if !seen_lower.insert(k.to_ascii_lowercase()) {
            return Err(KernelError::InvalidArgument(format!(
                "secret_headers contains duplicate header name '{k}' (case-insensitive)"
            )));
        }
        if let FieldPatch::Set(v) = patch {
            validate_header_value("secret_headers", k, v)?;
        }
    }
    Ok(())
}

fn validate_model_overrides(models: &BTreeMap<String, ModelOverride>) -> KernelResult<()> {
    for (model_id, ov) in models {
        if model_id.trim().is_empty() {
            return Err(KernelError::InvalidArgument(
                "models override map contains an empty model id".to_owned(),
            ));
        }
        if let Some(pricing) = ov.pricing {
            validate_pricing(model_id, pricing)?;
        }
    }
    Ok(())
}

fn validate_pricing(model_id: &str, p: ModelPricing) -> KernelResult<()> {
    let check = |field: &str, val: f64| -> KernelResult<()> {
        if !val.is_finite() || val < 0.0 {
            return Err(KernelError::InvalidArgument(format!(
                "models.{model_id}.pricing.{field} must be finite and >= 0.0"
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

const fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn catalog_counts(catalog: &ModelCatalog) -> (usize, usize) {
    let mut providers = 0usize;
    let mut models = 0usize;
    for p in catalog.providers() {
        providers += 1;
        models += p.models.len();
    }
    (providers, models)
}

fn encode_gzip_catalog(raw_json: &str) -> KernelResult<String> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(raw_json.as_bytes()).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("compress oracle catalog failed: {err}"),
        )
    })?;
    let bytes = encoder.finish().map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("finalize compressed oracle catalog failed: {err}"),
        )
    })?;
    Ok(BASE64.encode(bytes))
}

fn decode_gzip_catalog(gzip_b64: &str) -> KernelResult<ModelCatalog> {
    const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
    let compressed = BASE64.decode(gzip_b64).map_err(|err| {
        KernelError::InvalidArgument(format!("decode cached oracle catalog base64 failed: {err}"))
    })?;
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut raw = Vec::new();
    let mut limited = (&mut decoder).take((MAX_DECOMPRESSED_BYTES as u64) + 1);
    limited.read_to_end(&mut raw).map_err(|err| {
        KernelError::InvalidArgument(format!("decompress cached oracle catalog failed: {err}"))
    })?;
    if raw.len() > MAX_DECOMPRESSED_BYTES {
        return Err(KernelError::InvalidArgument(
            "cached oracle catalog exceeded safety limit".to_owned(),
        ));
    }
    let json = String::from_utf8(raw).map_err(|err| {
        KernelError::InvalidArgument(format!("cached oracle catalog is not UTF-8: {err}"))
    })?;
    ModelCatalog::from_models_dev_json(&json)
}

fn decode_payload<T: serde::de::DeserializeOwned>(action: &str, payload: Value) -> KernelResult<T> {
    serde_json::from_value(payload).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid 'oracle.{action}' payload: {err}"))
    })
}

fn to_json_value<T: serde::Serialize>(val: T) -> KernelResult<Value> {
    serde_json::to_value(val).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("serialize oracle response failed: {err}"),
        )
    })
}

fn map_oracle_host_err(err: ServerError) -> KernelError {
    match err {
        ServerError::Kernel(k) => k,
        ServerError::InvalidArgument(msg) | ServerError::Validation(msg) => {
            KernelError::InvalidArgument(msg)
        }
        other => KernelError::ControlFailed {
            namespace: ORACLE_CONTROL_NAMESPACE.to_owned(),
            action: "internal".to_owned(),
            message: other.to_string(),
        },
    }
}
