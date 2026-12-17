// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hot-reloadable multi-vendor [`OracleRouter`] implementing [`kernel::oracle::Oracle`] with
//! Day-0 passthrough, pre-first-delta route failover, and runtime provider/catalog mutations.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use kernel::oracle::{InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::{CancelToken, KernelError, OracleErrorKind, RecoveryClass};

use crate::catalog::{CatalogModel, ModelCatalog};
use crate::config::{
    MediaPolicy, ModelOverride, ModelPricing, OracleConfig, ProviderConfig, RetryPolicy,
    RouteConfig,
};
use crate::media::CompiledMediaCache;
use crate::protocol::{DispatchTarget, execute_protocol_stream};
use crate::retry::{CandidateSchedule, NextDispatch};

struct RouterState {
    providers: BTreeMap<String, ProviderConfig>,
    routes: BTreeMap<String, RouteConfig>,
    catalog: ModelCatalog,
    request_timeout: Duration,
    media_policy: MediaPolicy,
    retry_policy: RetryPolicy,
}

#[derive(Clone)]
struct ResolvedCandidate {
    provider_id: String,
    provider: ProviderConfig,
    model_id: String,
    model_spec: ModelSpec,
    pricing: Option<ModelPricing>,
    interleaved_reasoning_field: Option<String>,
}

/// Multi-vendor streaming LLM router implementing [`kernel::oracle::Oracle`].
///
/// Supports live, zero-restart updates to providers, API keys, failover routes, and the
/// `models.dev`-compatible [`ModelCatalog`] while preserving HTTP/2 connection pooling.
pub struct OracleRouter {
    loopback_client: reqwest::Client,
    client: reqwest::Client,
    state: RwLock<RouterState>,
    media_cache: CompiledMediaCache,
}

impl OracleRouter {
    /// Constructs an [`OracleRouter`] seeded with [`ModelCatalog::builtin`].
    pub fn new(config: OracleConfig) -> kernel::Result<Self> {
        Self::with_catalog(config, ModelCatalog::builtin())
    }

    /// Constructs an [`OracleRouter`] with an explicit [`ModelCatalog`].
    pub fn with_catalog(config: OracleConfig, catalog: ModelCatalog) -> kernel::Result<Self> {
        config
            .retry_policy
            .validate()
            .map_err(KernelError::InvalidArgument)?;
        config
            .media_policy
            .validate()
            .map_err(KernelError::InvalidArgument)?;
        let build_client = |no_proxy: bool| {
            let mut builder = reqwest::Client::builder()
                .connect_timeout(config.connect_timeout)
                .read_timeout(config.request_timeout)
                .tcp_nodelay(true);
            if no_proxy {
                builder = builder.no_proxy();
            }
            builder.build().map_err(|err| {
                KernelError::oracle(
                    OracleErrorKind::Unavailable,
                    format!("build oracle HTTP client failed: {err}"),
                )
            })
        };
        let loopback_client = build_client(true)?;
        let client = build_client(false)?;
        Ok(Self {
            loopback_client,
            client,
            state: RwLock::new(RouterState {
                providers: config.providers,
                routes: config.routes,
                catalog,
                request_timeout: config.request_timeout,
                media_policy: config.media_policy,
                retry_policy: config.retry_policy,
            }),
            media_cache: CompiledMediaCache::default(),
        })
    }

    /// Constructs an [`OracleRouter`] using a caller-supplied [`reqwest::Client`].
    pub fn with_client(
        config: OracleConfig,
        catalog: ModelCatalog,
        client: reqwest::Client,
    ) -> Self {
        Self {
            loopback_client: client.clone(),
            client,
            state: RwLock::new(RouterState {
                providers: config.providers,
                routes: config.routes,
                catalog,
                request_timeout: config.request_timeout,
                media_policy: config.media_policy,
                retry_policy: config.retry_policy,
            }),
            media_cache: CompiledMediaCache::default(),
        }
    }

    fn client_for_endpoint(&self, endpoint: &str) -> &reqwest::Client {
        if is_loopback_url(endpoint) {
            &self.loopback_client
        } else {
            &self.client
        }
    }

    /// Borrows the underlying pooled HTTP client (e.g. for background [`ModelCatalog::fetch_models_dev`]).
    #[inline]
    pub fn http_client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Inserts or replaces a provider configuration live without restarting the router.
    pub fn upsert_provider(&self, id: impl Into<String>, config: ProviderConfig) {
        write_lock(&self.state).providers.insert(id.into(), config);
    }

    /// Removes a provider configuration live, returning `true` if it existed.
    pub fn remove_provider(&self, id: &str) -> bool {
        write_lock(&self.state).providers.remove(id).is_some()
    }

    /// Inserts or replaces a logical failover route live without restarting the router.
    pub fn upsert_route(&self, alias: impl Into<String>, route: RouteConfig) {
        write_lock(&self.state).routes.insert(alias.into(), route);
    }

    /// Removes a logical failover route live, returning `true` if it existed.
    pub fn remove_route(&self, alias: &str) -> bool {
        write_lock(&self.state).routes.remove(alias).is_some()
    }

    /// Atomically replaces the active provider and route maps under a single write lock.
    pub fn replace_providers_and_routes(
        &self,
        providers: BTreeMap<String, ProviderConfig>,
        routes: BTreeMap<String, RouteConfig>,
    ) {
        let mut guard = write_lock(&self.state);
        guard.providers = providers;
        guard.routes = routes;
    }

    /// Atomically hot-swaps the active [`ModelCatalog`] (e.g. after a background `models.dev` refresh).
    pub fn replace_catalog(&self, catalog: ModelCatalog) {
        write_lock(&self.state).catalog = catalog;
    }

    /// Returns a cloned snapshot of the active [`ModelCatalog`].
    pub fn catalog(&self) -> ModelCatalog {
        read_lock(&self.state).catalog.clone()
    }

    /// Lists all currently registered provider IDs in deterministic lexicographical order.
    pub fn provider_ids(&self) -> Vec<String> {
        read_lock(&self.state).providers.keys().cloned().collect()
    }

    /// Lists all currently registered route aliases in deterministic lexicographical order.
    pub fn route_aliases(&self) -> Vec<String> {
        read_lock(&self.state).routes.keys().cloned().collect()
    }

    /// Returns the active transient [`RetryPolicy`].
    pub fn retry_policy(&self) -> RetryPolicy {
        read_lock(&self.state).retry_policy
    }

    /// Updates the active transient [`RetryPolicy`] live after validating its bounds.
    pub fn set_retry_policy(&self, policy: RetryPolicy) -> kernel::Result<()> {
        policy.validate().map_err(KernelError::InvalidArgument)?;
        write_lock(&self.state).retry_policy = policy;
        Ok(())
    }

    /// Returns the active cross-provider [`MediaPolicy`].
    pub fn media_policy(&self) -> MediaPolicy {
        read_lock(&self.state).media_policy
    }

    /// Updates the active cross-provider [`MediaPolicy`] live after validating its bounds.
    pub fn set_media_policy(&self, policy: MediaPolicy) -> kernel::Result<()> {
        policy.validate().map_err(KernelError::InvalidArgument)?;
        write_lock(&self.state).media_policy = policy;
        Ok(())
    }

    fn resolve_for_infer(
        &self,
        requested: &str,
    ) -> kernel::Result<(Vec<ResolvedCandidate>, MediaPolicy, Duration, RetryPolicy)> {
        let state = read_lock(&self.state);
        let candidates = resolve_candidates(&state, requested);
        if candidates.is_empty() {
            return Err(KernelError::ModelNotFound(requested.to_owned()));
        }
        Ok((
            candidates,
            state.media_policy,
            state.request_timeout,
            state.retry_policy,
        ))
    }

    pub(crate) async fn infer_with_retry_policy(
        &self,
        req: InferRequest<'_>,
        blobs: &dyn BlobStore,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
        policy_override: Option<RetryPolicy>,
    ) -> kernel::Result<InferOutcome> {
        let (candidates, media_policy, request_timeout, configured_policy) =
            self.resolve_for_infer(req.model)?;
        let retry_policy = policy_override.unwrap_or(configured_policy);

        let mut schedule = CandidateSchedule::new(candidates.len(), retry_policy, Instant::now());
        let mut last_err: Option<KernelError> = None;

        loop {
            if cancel.is_cancelled() {
                return Err(KernelError::Cancelled);
            }
            let now = Instant::now();
            let idx = match schedule.next_dispatch(now) {
                NextDispatch::Ready(idx) => idx,
                NextDispatch::SleepUntil { idx, wake_at } => {
                    let delay = wake_at.saturating_duration_since(now);
                    let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
                    let target = &candidates[idx];
                    tracing::warn!(
                        route = %req.model,
                        provider = %target.provider_id,
                        model = %target.model_id,
                        attempt = schedule.attempts_for(idx) + 1,
                        delay_ms,
                        "oracle backing off before retrying candidate"
                    );
                    if cancel
                        .run_until_cancelled(tokio::time::sleep_until(wake_at.into()))
                        .await
                        .is_none()
                    {
                        return Err(KernelError::Cancelled);
                    }
                    idx
                }
                NextDispatch::Exhausted => {
                    return Err(last_err
                        .unwrap_or_else(|| KernelError::ModelNotFound(req.model.to_owned())));
                }
            };

            let candidate = &candidates[idx];
            let emitted_any_delta = AtomicBool::new(false);
            let dispatch = DispatchTarget {
                provider_id: &candidate.provider_id,
                provider: &candidate.provider,
                model_id: &candidate.model_id,
                model_spec: &candidate.model_spec,
                pricing: candidate.pricing,
                interleaved_reasoning_field: candidate.interleaved_reasoning_field.as_deref(),
                media_policy,
                media_cache: &self.media_cache,
                request_timeout,
            };

            let http = self.client_for_endpoint(&candidate.provider.base_url);
            match execute_protocol_stream(
                http,
                &dispatch,
                req,
                blobs,
                cancel,
                on_delta,
                &emitted_any_delta,
            )
            .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(KernelError::Cancelled) => return Err(KernelError::Cancelled),
                Err(err) => {
                    let is_transient_pre_delta = !emitted_any_delta.load(Ordering::Acquire)
                        && err.oracle_recovery_class() == Some(RecoveryClass::Transient)
                        && !cancel.is_cancelled();
                    if !is_transient_pre_delta {
                        tracing::warn!(
                            route = %req.model,
                            provider = %candidate.provider_id,
                            model = %candidate.model_id,
                            error = %err,
                            "oracle inference failed"
                        );
                        return Err(err);
                    }

                    let fail_now = Instant::now();
                    let jitter: f64 = rand::random();
                    let cooldown = schedule.record_transient_failure(idx, &err, fail_now, jitter);
                    log_transient_failure(
                        req.model,
                        &candidates,
                        idx,
                        &schedule,
                        fail_now,
                        cooldown,
                        &err,
                    );
                    last_err = Some(err);
                }
            }
        }
    }
}

fn log_transient_failure(
    route: &str,
    candidates: &[ResolvedCandidate],
    idx: usize,
    schedule: &CandidateSchedule,
    now: Instant,
    cooldown: Option<Duration>,
    err: &KernelError,
) {
    let candidate = &candidates[idx];
    if let NextDispatch::Ready(next_idx) = schedule.next_dispatch(now) {
        let next = &candidates[next_idx];
        tracing::warn!(
            route = %route,
            provider = %candidate.provider_id,
            model = %candidate.model_id,
            next_provider = %next.provider_id,
            next_model = %next.model_id,
            error = %err,
            "oracle inference failed transiently before first delta; failing over"
        );
    } else if let Some(wait) = cooldown {
        let delay_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        tracing::warn!(
            route = %route,
            provider = %candidate.provider_id,
            model = %candidate.model_id,
            attempt = schedule.attempts_for(idx),
            delay_ms,
            error = %err,
            "oracle inference failed transiently before first delta; scheduling retry"
        );
    } else {
        tracing::warn!(
            route = %route,
            provider = %candidate.provider_id,
            model = %candidate.model_id,
            attempt = schedule.attempts_for(idx),
            error = %err,
            "oracle inference exhausted transient retries"
        );
    }
}

impl fmt::Debug for OracleRouter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = read_lock(&self.state);
        f.debug_struct("OracleRouter")
            .field("providers", &state.providers.len())
            .field("routes", &state.routes.len())
            .field("catalog_providers", &state.catalog.provider_count())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Oracle for OracleRouter {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        let state = read_lock(&self.state);
        resolve_candidates(&state, name)
            .into_iter()
            .next()
            .map(|candidate| candidate.model_spec)
    }

    fn models(&self) -> Vec<ModelSpec> {
        let state = read_lock(&self.state);
        let mut specs = Vec::new();
        for (provider_id, provider_cfg) in &state.providers {
            let mut model_ids = BTreeSet::new();
            if let Some(cat_provider) = state.catalog.provider(provider_id) {
                model_ids.extend(cat_provider.models.keys().cloned());
            }
            model_ids.extend(provider_cfg.models.keys().cloned());

            for model_id in model_ids {
                let candidate = build_candidate(
                    provider_id,
                    provider_cfg,
                    &model_id,
                    state.catalog.model(provider_id, &model_id),
                );
                specs.push(candidate.model_spec);
            }
        }
        specs
    }

    fn route_aliases(&self) -> Vec<String> {
        Self::route_aliases(self)
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        blobs: &dyn BlobStore,
        cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        self.infer_with_retry_policy(req, blobs, cancel, on_delta, None)
            .await
    }
}

fn resolve_candidates(state: &RouterState, requested: &str) -> Vec<ResolvedCandidate> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    // 1. Explicit logical route alias (ordered failover chain).
    if let Some(route) = state.routes.get(trimmed) {
        let mut out = Vec::with_capacity(route.targets.len());
        for target in &route.targets {
            if let Some(provider_cfg) = state.providers.get(&target.provider) {
                out.push(build_candidate(
                    &target.provider,
                    provider_cfg,
                    &target.model,
                    state.catalog.model(&target.provider, &target.model),
                ));
            }
        }
        return out;
    }

    // 2. Qualified "<provider>/<model_id>" via `split_once('/')` (preserves OpenRouter sub-slashes)
    //    with Day-0 passthrough via `ModelSpec::fallback` for brand-new uncataloged models.
    if let Some((provider_id, raw_model)) = trimmed.split_once('/') {
        let model_id = raw_model.trim();
        if !model_id.is_empty()
            && let Some(provider_cfg) = state.providers.get(provider_id)
        {
            return vec![build_candidate(
                provider_id,
                provider_cfg,
                model_id,
                state.catalog.model(provider_id, model_id),
            )];
        }
        return Vec::new();
    }

    // 3. Unqualified bare model ID: prefer explicit user override, then catalog match on active providers.
    for (provider_id, provider_cfg) in &state.providers {
        if provider_cfg.models.contains_key(trimmed) {
            return vec![build_candidate(
                provider_id,
                provider_cfg,
                trimmed,
                state.catalog.model(provider_id, trimmed),
            )];
        }
    }
    for (provider_id, provider_cfg) in &state.providers {
        if let Some(cat_model) = state.catalog.model(provider_id, trimmed) {
            return vec![build_candidate(
                provider_id,
                provider_cfg,
                trimmed,
                Some(cat_model),
            )];
        }
    }
    Vec::new()
}

fn build_candidate(
    provider_id: &str,
    provider_cfg: &ProviderConfig,
    model_id: &str,
    catalog_model: Option<&CatalogModel>,
) -> ResolvedCandidate {
    let mut spec = catalog_model.map_or_else(
        || {
            let mut fallback = ModelSpec::fallback(model_id);
            provider_id.clone_into(&mut fallback.vendor);
            fallback
        },
        |entry| entry.spec.clone(),
    );
    let mut pricing = catalog_model.and_then(|entry| entry.pricing);
    let mut interleaved = catalog_model.and_then(|entry| entry.interleaved_reasoning_field.clone());

    if let Some(ov) = provider_cfg.models.get(model_id) {
        apply_model_override(&mut spec, &mut pricing, &mut interleaved, ov);
    }

    ResolvedCandidate {
        provider_id: provider_id.to_owned(),
        provider: provider_cfg.clone(),
        model_id: model_id.to_owned(),
        model_spec: spec,
        pricing,
        interleaved_reasoning_field: interleaved,
    }
}

fn apply_model_override(
    spec: &mut ModelSpec,
    pricing: &mut Option<ModelPricing>,
    interleaved: &mut Option<String>,
    ov: &ModelOverride,
) {
    if let Some(mimes) = ov.supported_mimes.as_ref() {
        spec.supported_mimes.clone_from(mimes);
    }
    if let Some(ctx) = ov.max_context_tokens {
        spec.max_context_tokens = ctx;
    }
    if let Some(out) = ov.max_output_tokens {
        spec.max_output_tokens = out;
    }
    if let Some(cost) = ov.pricing {
        *pricing = Some(cost);
    }
    if let Some(field) = ov.interleaved_reasoning_field.as_ref() {
        *interleaved = Some(field.clone());
    }
    if let Some(supports) = ov.supports_reasoning {
        spec.supports_reasoning = Some(supports);
    }
}

#[inline]
fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

#[inline]
fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}
