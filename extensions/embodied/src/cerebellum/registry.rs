// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Extension-internal multi-model remote [`CerebellumRegistry`] managing persistence in scoped
//! `StateStore` (`cerebellum:*`), vault secret binding, Body compatibility checks, operator-owned
//! routing precedence (`Body binding -> mode default -> fallback_id`), circuit-breaker failover,
//! saved/draft connectivity probing, live catalog discovery, and stateful session resets.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::identity::FieldPatch;
use sdk::CancelToken;
use serde_json::Value;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::cerebellum::catalog::ModelDiscoveryCache;
use crate::cerebellum::driver::build_driver;
use crate::contract::{
    ActionMode, BodyHandshake, BodySpec, CerebellumChunkSpec, CerebellumDiscoverModelsRequest,
    CerebellumDiscoverModelsResponse, CerebellumDraftSpec, CerebellumListRequest,
    CerebellumListResponse, CerebellumPatchRequest, CerebellumSpec, CerebellumStepRequest,
    CerebellumStepResponse, CerebellumSummary, CerebellumTestReport, CerebellumTestRequest,
    CerebellumUpsertRequest, EmbodiedError, EmbodiedRegistryAction, EmbodiedRegistryChangedSignal,
    EmbodiedRegistryEntity, Result, SIGNAL_SUFFIX_REGISTRY_CHANGED, STATE_PREFIX_CEREBELLUM,
    STATE_PREFIX_MODE_DEFAULT, resolve_cerebellum_endpoint, resolve_compatible_action_mode,
    validate_cerebellum_spec, validate_identifier,
};
use crate::host_port::{EmbodiedHostPort, emit_typed_signal};
use crate::vault::EmbodiedVault;

/// Cooldown before a tripped Cerebellum circuit breaker transitions to half-open recovery
/// and permits a single probe attempt.
const DEFAULT_CIRCUIT_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Default, Clone)]
struct CerebellumHealth {
    consecutive_failures: u32,
    circuit_open: bool,
    circuit_opened_at: Option<Instant>,
    half_open_in_flight: bool,
    last_latency_ms: Option<u64>,
    last_error: Option<String>,
}

impl CerebellumHealth {
    fn is_blocking(&self, cooldown: Duration, now: Instant) -> bool {
        if !self.circuit_open {
            return false;
        }
        if self.half_open_in_flight {
            return true;
        }
        self.circuit_opened_at
            .is_none_or(|opened_at| now.saturating_duration_since(opened_at) < cooldown)
    }
}

/// RAII guard clearing `half_open_in_flight` even if a half-open probe is cancelled or fails.
struct HalfOpenAttemptGuard<'a> {
    health: &'a RwLock<BTreeMap<String, CerebellumHealth>>,
    id: String,
    armed: bool,
}

impl Drop for HalfOpenAttemptGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut guard = self
            .health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get_mut(&self.id) {
            entry.half_open_in_flight = false;
        }
    }
}

/// Resolved remote Cerebellum and negotiated [`ActionMode`] ready for step execution.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedCerebellum {
    pub(crate) spec: CerebellumSpec,
    pub(crate) action_mode: ActionMode,
}

/// Failure outcome from [`CerebellumRegistry::execute_step`], carrying the actual last attempted
/// `cerebellum_id` and whether all available candidates (including failover) were exhausted.
#[derive(Debug)]
pub(crate) struct StepExecutionError {
    pub(crate) error: EmbodiedError,
    pub(crate) cerebellum_id: String,
    pub(crate) exhausted: bool,
}

/// Multi-model remote Cerebellum registry (`100%` remote API-driven).
pub(crate) struct CerebellumRegistry {
    host: Arc<dyn EmbodiedHostPort>,
    vault: Arc<EmbodiedVault>,
    loopback_http: reqwest::Client,
    remote_http: reqwest::Client,
    discovery_cache: ModelDiscoveryCache,
    circuit_cooldown: Duration,
    specs: RwLock<BTreeMap<String, CerebellumSpec>>,
    mode_defaults: RwLock<BTreeMap<ActionMode, String>>,
    health: RwLock<BTreeMap<String, CerebellumHealth>>,
}

impl std::fmt::Debug for CerebellumRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("CerebellumRegistry")
            .field("cerebellum_count", &count)
            .finish_non_exhaustive()
    }
}

impl CerebellumRegistry {
    /// Creates an empty registry backed by `host` (`StateStore`) and `vault` (`EmbodiedVault`).
    #[must_use]
    pub(crate) fn new(host: Arc<dyn EmbodiedHostPort>, vault: Arc<EmbodiedVault>) -> Self {
        let build_http = |no_proxy: bool| {
            let mut builder = reqwest::Client::builder()
                .pool_idle_timeout(Duration::from_secs(60))
                .tcp_nodelay(true);
            if no_proxy {
                builder = builder.no_proxy();
            }
            builder.build().unwrap_or_else(|_| reqwest::Client::new())
        };
        Self {
            host,
            vault,
            loopback_http: build_http(true),
            remote_http: build_http(false),
            discovery_cache: ModelDiscoveryCache::new(),
            circuit_cooldown: DEFAULT_CIRCUIT_COOLDOWN,
            specs: RwLock::new(BTreeMap::new()),
            mode_defaults: RwLock::new(BTreeMap::new()),
            health: RwLock::new(BTreeMap::new()),
        }
    }

    fn http_for(&self, endpoint: &str) -> &reqwest::Client {
        if is_loopback_url(endpoint) {
            &self.loopback_http
        } else {
            &self.remote_http
        }
    }

    /// Hydrates persisted Cerebellum specs and mode defaults from `oms` scoped `StateStore`.
    pub(crate) async fn hydrate_from_state(&self) -> Result<()> {
        let rows = self.host.state_scan(STATE_PREFIX_CEREBELLUM).await?;
        let mut loaded = BTreeMap::new();
        for (key, value) in rows {
            match serde_json::from_value::<CerebellumSpec>(value) {
                Ok(spec) => {
                    loaded.insert(spec.id.clone(), spec);
                }
                Err(err) => {
                    warn!(key = %key, error = %err, "skipping malformed persisted CerebellumSpec");
                }
            }
        }

        let default_rows = self.host.state_scan(STATE_PREFIX_MODE_DEFAULT).await?;
        let mut defaults = BTreeMap::new();
        for (key, value) in default_rows {
            let suffix = key.strip_prefix(STATE_PREFIX_MODE_DEFAULT).unwrap_or(&key);
            let mode = match suffix {
                "discrete_choice" => Some(ActionMode::DiscreteChoice),
                "structured_command" => Some(ActionMode::StructuredCommand),
                "action_chunk" => Some(ActionMode::ActionChunk),
                _ => None,
            };
            if let (Some(mode), Some(id)) = (mode, value.as_str())
                && loaded.contains_key(id)
            {
                defaults.insert(mode, id.to_owned());
            }
        }

        *self
            .specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded;
        *self
            .mode_defaults
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = defaults;
        Ok(())
    }

    /// Returns total registered Cerebellum count.
    #[must_use]
    pub(crate) fn count(&self) -> usize {
        self.specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns a copy of mode-level default bindings.
    #[must_use]
    pub(crate) fn mode_defaults(&self) -> BTreeMap<ActionMode, String> {
        self.mode_defaults
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Lists registered Cerebellums matching optional filters with live redacted health summaries.
    #[must_use]
    pub(crate) fn list(&self, req: &CerebellumListRequest) -> CerebellumListResponse {
        let specs = self
            .specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let health = self
            .health
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cerebellums = specs
            .values()
            .filter(|spec| req.protocol.is_none_or(|p| spec.protocol == p))
            .filter(|spec| {
                req.action_mode
                    .is_none_or(|m| spec.supported_action_modes.contains(&m))
            })
            .map(|spec| self.to_summary(spec, health.get(&spec.id)))
            .collect();
        CerebellumListResponse {
            cerebellums,
            mode_defaults: self.mode_defaults(),
        }
    }

    /// Fetches one Cerebellum summary by `id`.
    pub(crate) fn get(&self, id: &str) -> Result<CerebellumSummary> {
        let specs = self
            .specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let spec = specs
            .get(id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown cerebellum '{id}'")))?;
        let health = self
            .health
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(self.to_summary(spec, health.get(id)))
    }

    /// Fetches the raw persisted [`CerebellumSpec`] if present.
    #[must_use]
    pub(crate) fn get_spec(&self, id: &str) -> Option<CerebellumSpec> {
        self.specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Discovers live decision models from a supported multi-model gateway (e.g. `OpenRouter`).
    pub(crate) async fn discover_models(
        &self,
        req: &CerebellumDiscoverModelsRequest,
        cancel: &CancelToken,
    ) -> Result<CerebellumDiscoverModelsResponse> {
        let http = req
            .endpoint
            .as_deref()
            .map_or(&self.remote_http, |ep| self.http_for(ep));
        self.discovery_cache
            .discover(http, req, self.host.now_ms(), cancel)
            .await
    }

    /// Upserts a validated remote Cerebellum specification, updating `EmbodiedVault` and `StateStore`.
    pub(crate) async fn upsert(&self, req: CerebellumUpsertRequest) -> Result<CerebellumSummary> {
        validate_identifier(&req.id, "cerebellum")?;
        let now_ms = self.host.now_ms();
        let existing = self.get_spec(&req.id);
        let endpoint = resolve_cerebellum_endpoint(req.protocol, req.endpoint.as_deref())?;

        let supported_modes = if req.supported_action_modes.is_empty() {
            req.protocol.default_action_modes()
        } else {
            req.supported_action_modes
        };

        if let Some(ref fb) = req.fallback_id
            && fb != &req.id
            && !self
                .specs
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(fb)
        {
            return Err(EmbodiedError::NotFound(format!(
                "fallback_id '{fb}' does not reference a registered cerebellum"
            )));
        }

        let spec = CerebellumSpec {
            id: req.id.clone(),
            display_name: req.display_name,
            protocol: req.protocol,
            endpoint,
            model: req
                .model
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty()),
            supported_action_modes: supported_modes,
            supports_vision: req.supports_vision,
            action_space_id: req.action_space_id,
            stateful_session: req.stateful_session,
            timeout_ms: req.timeout_ms,
            max_tokens: req.max_tokens,
            reasoning_effort: req.reasoning_effort,
            fallback_id: req.fallback_id,
            auth_secret_ref: None,
            auth_header_name: req.auth_header_name,
            extra: req.extra,
            created_at_ms: existing.as_ref().map_or(now_ms, |e| e.created_at_ms),
            updated_at_ms: now_ms,
        };
        self.commit_validated_spec(
            spec,
            req.api_key,
            req.clear_api_key,
            req.set_default_for_mode,
            None,
            EmbodiedRegistryAction::Upserted,
        )
        .await
    }

    async fn commit_validated_spec(
        &self,
        mut spec: CerebellumSpec,
        api_key: Option<String>,
        clear_api_key: bool,
        set_default_for_mode: Option<ActionMode>,
        clear_default_for_mode: Option<ActionMode>,
        action: EmbodiedRegistryAction,
    ) -> Result<CerebellumSummary> {
        if clear_api_key && api_key.is_some() {
            return Err(EmbodiedError::InvalidArgument(
                "cannot specify both 'api_key' and 'clear_api_key=true'".to_owned(),
            ));
        }
        if let (Some(set_mode), Some(clear_mode)) = (set_default_for_mode, clear_default_for_mode)
            && set_mode == clear_mode
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "cannot set and clear global default for the same mode '{set_mode}'"
            )));
        }
        let next_has_secret = if clear_api_key {
            false
        } else if api_key.is_some() {
            true
        } else {
            self.vault.has_cerebellum_secret(&spec.id)
        };
        spec.auth_secret_ref = next_has_secret.then(|| format!("cerebellum:{}", spec.id));
        validate_cerebellum_spec(&spec)?;
        if let Some(mode) = set_default_for_mode
            && !spec.supported_action_modes.contains(&mode)
        {
            return Err(EmbodiedError::Incompatible(format!(
                "cerebellum '{}' does not support mode '{mode}'",
                spec.id
            )));
        }

        // Mutate vault secret only after all spec and mode validations pass.
        if clear_api_key {
            let _ = self.vault.delete_cerebellum_secret(&spec.id)?;
        } else if let Some(secret) = api_key {
            self.vault.set_cerebellum_secret(&spec.id, secret)?;
        }

        let serialized = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize CerebellumSpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_CEREBELLUM}{}", spec.id), serialized)
            .await?;

        if let Some(mode) = clear_default_for_mode {
            let _ = self
                .host
                .state_delete(&format!("{STATE_PREFIX_MODE_DEFAULT}{}", mode.as_str()))
                .await;
            self.mode_defaults
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&mode);
        }
        if let Some(mode) = set_default_for_mode {
            self.host
                .state_set(
                    &format!("{STATE_PREFIX_MODE_DEFAULT}{}", mode.as_str()),
                    Value::String(spec.id.clone()),
                )
                .await?;
            self.mode_defaults
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(mode, spec.id.clone());
        }

        self.specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.id.clone(), spec.clone());
        // Reset circuit breaker upon explicit reconfiguration.
        self.health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.id.clone(), CerebellumHealth::default());

        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_REGISTRY_CHANGED,
            &EmbodiedRegistryChangedSignal {
                entity: EmbodiedRegistryEntity::Cerebellum,
                id: spec.id.clone(),
                action,
                changed_at_ms: spec.updated_at_ms,
            },
        )
        .await;
        Ok(self.to_summary(&spec, None))
    }

    /// Partially updates an existing Cerebellum specification while preserving omitted fields.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn patch(&self, req: CerebellumPatchRequest) -> Result<CerebellumSummary> {
        validate_identifier(&req.id, "cerebellum")?;
        let mut spec = self
            .get_spec(&req.id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown cerebellum '{}'", req.id)))?;

        let protocol_changed = req.protocol.is_some_and(|p| p != spec.protocol);
        if let Some(next_proto) = req.protocol {
            spec.protocol = next_proto;
        }
        match req.display_name {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.display_name = None,
            FieldPatch::Set(v) => {
                let trimmed = v.trim().to_owned();
                spec.display_name = (!trimmed.is_empty()).then_some(trimmed);
            }
        }
        if let Some(ep) = req.endpoint {
            ep.trim().clone_into(&mut spec.endpoint);
        } else if protocol_changed && let Some(default_ep) = spec.protocol.default_endpoint() {
            default_ep.clone_into(&mut spec.endpoint);
        }
        match req.model {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.model = None,
            FieldPatch::Set(v) => {
                let trimmed = v.trim().to_owned();
                spec.model = (!trimmed.is_empty()).then_some(trimmed);
            }
        }
        if let Some(modes) = req.supported_action_modes {
            spec.supported_action_modes = if modes.is_empty() {
                spec.protocol.default_action_modes()
            } else {
                modes
            };
        } else if protocol_changed {
            spec.supported_action_modes = spec.protocol.default_action_modes();
        }
        if let Some(v) = req.supports_vision {
            spec.supports_vision = v;
        }
        match req.action_space_id {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.action_space_id = None,
            FieldPatch::Set(v) => spec.action_space_id = Some(v),
        }
        if let Some(s) = req.stateful_session {
            spec.stateful_session = s;
        }
        match req.timeout_ms {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.timeout_ms = None,
            FieldPatch::Set(ms) => spec.timeout_ms = Some(ms),
        }
        match req.max_tokens {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.max_tokens = None,
            FieldPatch::Set(toks) => spec.max_tokens = Some(toks),
        }
        match req.reasoning_effort {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.reasoning_effort = None,
            FieldPatch::Set(effort) => spec.reasoning_effort = Some(effort),
        }
        match req.fallback_id {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.fallback_id = None,
            FieldPatch::Set(fb) => {
                if fb != spec.id
                    && !self
                        .specs
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains_key(&fb)
                {
                    return Err(EmbodiedError::NotFound(format!(
                        "fallback_id '{fb}' does not reference a registered cerebellum"
                    )));
                }
                spec.fallback_id = Some(fb);
            }
        }
        match req.auth_header_name {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.auth_header_name = None,
            FieldPatch::Set(h) => spec.auth_header_name = Some(h),
        }
        for (k, maybe_v) in req.extra {
            if let Some(v) = maybe_v {
                spec.extra.insert(k, v);
            } else {
                spec.extra.remove(&k);
            }
        }

        spec.updated_at_ms = self.host.now_ms();
        self.commit_validated_spec(
            spec,
            req.api_key,
            req.clear_api_key,
            req.set_default_for_mode,
            req.clear_default_for_mode,
            EmbodiedRegistryAction::Patched,
        )
        .await
    }

    /// Removes a Cerebellum from `StateStore`, `EmbodiedVault`, and mode defaults.
    pub(crate) async fn remove(&self, id: &str) -> Result<bool> {
        validate_identifier(id, "cerebellum")?;
        let existed = self
            .specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id)
            .is_some();
        if !existed {
            return Ok(false);
        }

        self.host
            .state_delete(&format!("{STATE_PREFIX_CEREBELLUM}{id}"))
            .await?;
        let _ = self.vault.delete_cerebellum_secret(id);
        self.health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);

        let cleared_modes: Vec<ActionMode> = {
            let mut defaults = self
                .mode_defaults
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let matching: Vec<ActionMode> = defaults
                .iter()
                .filter_map(|(&mode, val)| (val == id).then_some(mode))
                .collect();
            for mode in &matching {
                defaults.remove(mode);
            }
            matching
        };
        for mode in cleared_modes {
            let _ = self
                .host
                .state_delete(&format!("{STATE_PREFIX_MODE_DEFAULT}{}", mode.as_str()))
                .await;
        }
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_REGISTRY_CHANGED,
            &EmbodiedRegistryChangedSignal {
                entity: EmbodiedRegistryEntity::Cerebellum,
                id: id.to_owned(),
                action: EmbodiedRegistryAction::Removed,
                changed_at_ms: self.host.now_ms(),
            },
        )
        .await;
        Ok(true)
    }

    /// Probes connectivity to either a registered Cerebellum (`req.id`) or an unsaved draft
    /// configuration (`req.draft`).
    ///
    /// When probing a saved ID and the live probe succeeds (`report.ok`), resets any open circuit
    /// breaker and clears `consecutive_failures`. Draft probes never mutate `StateStore`,
    /// `EmbodiedVault`, or circuit-breaker metrics.
    pub(crate) async fn test_request(
        &self,
        req: CerebellumTestRequest,
        default_timeout_ms: u64,
        cancel: &CancelToken,
    ) -> Result<CerebellumTestReport> {
        match (req.id, req.draft) {
            (Some(id), None) => {
                let spec = self
                    .get_spec(&id)
                    .ok_or_else(|| EmbodiedError::NotFound(format!("unknown cerebellum '{id}'")))?;
                let api_key = self.vault.get_cerebellum_secret(&id);
                let timeout =
                    Duration::from_millis(spec.timeout_ms.unwrap_or(default_timeout_ms).max(1_000));
                let driver = build_driver(spec.protocol, self.http_for(&spec.endpoint).clone());
                let report = driver
                    .probe(
                        &spec,
                        api_key.as_deref().map(String::as_str),
                        timeout,
                        cancel,
                    )
                    .await?;
                if report.ok && self.record_success(&id, report.latency_ms) {
                    info!(
                        cerebellum_id = %id,
                        latency_ms = report.latency_ms,
                        "cerebellum live probe succeeded; closed tripped circuit breaker"
                    );
                }
                Ok(report)
            }
            (None, Some(draft)) => self.probe_draft(draft, default_timeout_ms, cancel).await,
            (Some(_), Some(_)) => Err(EmbodiedError::InvalidArgument(
                "cerebellum.test accepts either 'id' or 'draft', not both".to_owned(),
            )),
            (None, None) => Err(EmbodiedError::InvalidArgument(
                "cerebellum.test requires either 'id' or 'draft'".to_owned(),
            )),
        }
    }

    async fn probe_draft(
        &self,
        draft: CerebellumDraftSpec,
        default_timeout_ms: u64,
        cancel: &CancelToken,
    ) -> Result<CerebellumTestReport> {
        if draft.api_key.is_some() && draft.reuse_secret_from_id.is_some() {
            return Err(EmbodiedError::InvalidArgument(
                "draft probe cannot specify both 'api_key' and 'reuse_secret_from_id'".to_owned(),
            ));
        }
        let api_key_owned = if let Some(key) = draft.api_key {
            let trimmed = key.trim().to_owned();
            if trimmed.is_empty() {
                return Err(EmbodiedError::InvalidArgument(
                    "draft 'api_key' must not be empty; omit it for unauthenticated probes"
                        .to_owned(),
                ));
            }
            Some(trimmed)
        } else if let Some(ref src_id) = draft.reuse_secret_from_id {
            validate_identifier(src_id, "reuse_secret_from_id")?;
            if self.get_spec(src_id).is_none() {
                return Err(EmbodiedError::NotFound(format!(
                    "reuse_secret_from_id '{src_id}' does not reference a registered cerebellum"
                )));
            }
            self.vault
                .get_cerebellum_secret(src_id)
                .map(|z| (*z).clone())
        } else {
            None
        };

        let endpoint = resolve_cerebellum_endpoint(draft.protocol, draft.endpoint.as_deref())?;
        let supported_action_modes = if draft.supported_action_modes.is_empty() {
            draft.protocol.default_action_modes()
        } else {
            draft.supported_action_modes
        };
        let mut ephemeral = CerebellumSpec {
            id: "draft_probe".to_owned(),
            display_name: None,
            protocol: draft.protocol,
            endpoint,
            model: draft
                .model
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty()),
            supported_action_modes,
            supports_vision: draft.supports_vision,
            action_space_id: draft.action_space_id,
            stateful_session: draft.stateful_session,
            timeout_ms: draft.timeout_ms,
            max_tokens: draft.max_tokens,
            reasoning_effort: draft.reasoning_effort,
            fallback_id: None,
            auth_secret_ref: None,
            auth_header_name: draft.auth_header_name,
            extra: draft.extra,
            created_at_ms: 0,
            updated_at_ms: 0,
        };
        validate_cerebellum_spec(&ephemeral)?;
        ephemeral.id.clear();

        let timeout = Duration::from_millis(
            ephemeral
                .timeout_ms
                .unwrap_or(default_timeout_ms)
                .max(1_000),
        );
        let driver = build_driver(
            ephemeral.protocol,
            self.http_for(&ephemeral.endpoint).clone(),
        );
        let mut report = driver
            .probe(&ephemeral, api_key_owned.as_deref(), timeout, cancel)
            .await?;
        report.cerebellum_id = None;
        Ok(report)
    }

    /// Validates compatibility between a Body handshake and a named Cerebellum ID.
    pub(crate) fn validate_binding(
        &self,
        handshake: &BodyHandshake,
        cerebellum_id: &str,
    ) -> Result<ActionMode> {
        let spec = self.get_spec(cerebellum_id).ok_or_else(|| {
            EmbodiedError::NotFound(format!("unknown cerebellum '{cerebellum_id}'"))
        })?;
        resolve_compatible_action_mode(handshake, &spec)
    }

    /// Resolves the active Cerebellum following operator-authoritative routing precedence:
    /// `BodySpec.cerebellum_disabled` -> `BodySpec.default_cerebellum_id` -> global `mode_defaults`
    /// -> `None` (Brain-only mode).
    ///
    /// Automatically walks `fallback_id` (cycle-safe) when the primary Cerebellum's circuit breaker
    /// is open.
    pub(crate) fn resolve_for_session(
        &self,
        body_spec: &BodySpec,
        handshake: &BodyHandshake,
    ) -> Result<Option<ResolvedCerebellum>> {
        let primary_id = if body_spec.cerebellum_disabled {
            return Ok(None);
        } else if let Some(ref bound) = body_spec.default_cerebellum_id {
            Some(bound.clone())
        } else {
            let defaults = self
                .mode_defaults
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            handshake
                .supported_action_modes
                .iter()
                .find_map(|mode| defaults.get(mode).cloned())
        };

        let Some(start_id) = primary_id else {
            return Ok(None);
        };

        // Walk primary -> fallback_id chain skipping open-circuit entries whose half-open
        // recovery cooldown has not yet elapsed.
        let now = Instant::now();
        let specs = self
            .specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let health = self
            .health
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut visited = BTreeSet::new();
        let mut cursor = Some(start_id.as_str());

        while let Some(id) = cursor {
            if !visited.insert(id.to_owned()) {
                break;
            }
            let spec = specs.get(id).ok_or_else(|| {
                EmbodiedError::NotFound(format!("configured cerebellum '{id}' is not registered"))
            })?;
            let action_mode = resolve_compatible_action_mode(handshake, spec)?;
            let is_blocking = health
                .get(id)
                .is_some_and(|h| h.is_blocking(self.circuit_cooldown, now));
            let candidate = ResolvedCerebellum {
                spec: spec.clone(),
                action_mode,
            };
            if !is_blocking {
                return Ok(Some(candidate));
            }
            cursor = spec.fallback_id.as_deref();
        }

        // All candidates in the chain had open circuits; surface error so loop halts & escalates.
        Err(EmbodiedError::TemporarilyUnavailable(format!(
            "all candidate cerebellums starting at '{start_id}' have open circuit breakers"
        )))
    }

    /// Executes one remote Cerebellum step with automatic circuit-breaker accounting, half-open
    /// probe tracking, and cycle-safe failover along `fallback_id` when the primary trips.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(crate) async fn execute_step(
        &self,
        resolved: &ResolvedCerebellum,
        handshake: &BodyHandshake,
        req: &CerebellumStepRequest,
        remote_session_id: &str,
        default_timeout_ms: u64,
        circuit_breaker_threshold: u32,
        cancel: &CancelToken,
    ) -> std::result::Result<CerebellumStepResponse, StepExecutionError> {
        let primary_res = {
            let _half_open_guard = self.begin_half_open_attempt(&resolved.spec.id);
            self.invoke_once(&resolved.spec, req, default_timeout_ms, cancel)
                .await
        };
        match primary_res {
            Ok(mut resp) => {
                resp.cerebellum_id.clone_from(&resolved.spec.id);
                self.record_success(&resolved.spec.id, resp.latency_ms);
                Ok(resp)
            }
            Err(EmbodiedError::Cancelled) => Err(StepExecutionError {
                error: EmbodiedError::Cancelled,
                cerebellum_id: resolved.spec.id.clone(),
                exhausted: false,
            }),
            Err(EmbodiedError::InvalidArgument(msg)) => Err(StepExecutionError {
                error: EmbodiedError::InvalidArgument(msg),
                cerebellum_id: resolved.spec.id.clone(),
                exhausted: false,
            }),
            Err(primary_err) => {
                let tripped = self.record_failure(
                    &resolved.spec.id,
                    &primary_err.to_string(),
                    circuit_breaker_threshold,
                );
                if !tripped {
                    return Err(StepExecutionError {
                        error: primary_err,
                        cerebellum_id: resolved.spec.id.clone(),
                        exhausted: false,
                    });
                }

                let mut visited = BTreeSet::new();
                visited.insert(resolved.spec.id.clone());
                let mut cursor = resolved.spec.fallback_id.clone();
                let mut last_err = primary_err;
                let mut last_id = resolved.spec.id.clone();

                while let Some(fb_id) = cursor.take() {
                    if !visited.insert(fb_id.clone()) {
                        break;
                    }
                    let Some(fb_spec) = self.get_spec(&fb_id) else {
                        break;
                    };
                    cursor.clone_from(&fb_spec.fallback_id);

                    let Ok(fb_mode) = resolve_compatible_action_mode(handshake, &fb_spec) else {
                        continue;
                    };
                    if self.is_circuit_blocking(&fb_spec.id) {
                        warn!(
                            primary = %resolved.spec.id,
                            fallback = %fb_spec.id,
                            "skipping failover cerebellum whose circuit breaker is open"
                        );
                        continue;
                    }

                    warn!(
                        primary = %resolved.spec.id,
                        fallback = %fb_spec.id,
                        error = %last_err,
                        "cerebellum circuit tripped; failing over to fallback_id"
                    );
                    let fb_req = build_failover_request(
                        req,
                        &fb_spec,
                        fb_mode,
                        handshake,
                        remote_session_id,
                        default_timeout_ms,
                    );
                    let fb_outcome = {
                        let _fb_half_open_guard = self.begin_half_open_attempt(&fb_spec.id);
                        self.invoke_once(&fb_spec, &fb_req, default_timeout_ms, cancel)
                            .await
                    };
                    match fb_outcome {
                        Ok(mut fb_resp) => {
                            fb_resp.cerebellum_id.clone_from(&fb_spec.id);
                            self.record_success(&fb_spec.id, fb_resp.latency_ms);
                            return Ok(fb_resp);
                        }
                        Err(EmbodiedError::Cancelled) => {
                            return Err(StepExecutionError {
                                error: EmbodiedError::Cancelled,
                                cerebellum_id: fb_spec.id,
                                exhausted: false,
                            });
                        }
                        Err(fb_err) => {
                            let _ = self.record_failure(
                                &fb_spec.id,
                                &fb_err.to_string(),
                                circuit_breaker_threshold,
                            );
                            last_err = fb_err;
                            last_id = fb_spec.id;
                        }
                    }
                }

                // Primary tripped and no fallback candidate succeeded (either none configured,
                // fallback circuits were already open/incompatible, or fallback also failed).
                Err(StepExecutionError {
                    error: last_err,
                    cerebellum_id: last_id,
                    exhausted: true,
                })
            }
        }
    }

    fn is_circuit_blocking(&self, id: &str) -> bool {
        let now = Instant::now();
        self.health
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .is_some_and(|h| h.is_blocking(self.circuit_cooldown, now))
    }

    fn begin_half_open_attempt(&self, id: &str) -> HalfOpenAttemptGuard<'_> {
        let mut health = self
            .health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let armed = health.get_mut(id).is_some_and(|entry| {
            if entry.circuit_open && !entry.half_open_in_flight {
                entry.half_open_in_flight = true;
                true
            } else {
                false
            }
        });
        HalfOpenAttemptGuard {
            health: &self.health,
            id: id.to_owned(),
            armed,
        }
    }

    /// Sends a best-effort stateful session reset (`POST /reset`) if the Cerebellum declares
    /// `stateful_session = true`.
    pub(crate) async fn reset_session(&self, cerebellum_id: &str, session_id: &str) {
        let Some(spec) = self.get_spec(cerebellum_id) else {
            return;
        };
        if !spec.stateful_session {
            return;
        }
        let api_key = self.vault.get_cerebellum_secret(cerebellum_id);
        let driver = build_driver(spec.protocol, self.http_for(&spec.endpoint).clone());
        let timeout = Duration::from_millis(spec.timeout_ms.unwrap_or(2_000));
        if let Err(err) = driver
            .reset_session(
                &spec,
                api_key.as_deref().map(String::as_str),
                session_id,
                timeout,
            )
            .await
        {
            warn!(
                cerebellum_id = %cerebellum_id,
                session_id = %session_id,
                error = %err,
                "failed to reset stateful remote cerebellum session"
            );
        }
    }

    async fn invoke_once(
        &self,
        spec: &CerebellumSpec,
        req: &CerebellumStepRequest,
        default_timeout_ms: u64,
        cancel: &CancelToken,
    ) -> Result<CerebellumStepResponse> {
        let api_key = self.vault.get_cerebellum_secret(&spec.id);
        let timeout = Duration::from_millis(spec.timeout_ms.unwrap_or(default_timeout_ms));
        let driver = build_driver(spec.protocol, self.http_for(&spec.endpoint).clone());
        driver
            .step(
                spec,
                api_key.as_deref().map(String::as_str),
                req,
                timeout,
                cancel,
            )
            .await
    }

    /// Records a successful inference or live health probe. Returns `true` if a previously open
    /// circuit breaker was closed. Ignores entries removed concurrently while a probe was in flight.
    fn record_success(&self, id: &str, latency_ms: u64) -> bool {
        let still_registered = self
            .specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id);
        if !still_registered {
            return false;
        }
        let mut health = self
            .health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = health.entry(id.to_owned()).or_default();
        let was_open = entry.circuit_open;
        entry.consecutive_failures = 0;
        entry.circuit_open = false;
        entry.circuit_opened_at = None;
        entry.half_open_in_flight = false;
        entry.last_latency_ms = Some(latency_ms);
        entry.last_error = None;
        was_open
    }

    fn record_failure(&self, id: &str, err: &str, threshold: u32) -> bool {
        let mut health = self
            .health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = health.entry(id.to_owned()).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_error = Some(err.to_owned());
        entry.half_open_in_flight = false;
        if entry.consecutive_failures >= threshold.max(1) {
            entry.circuit_open = true;
            entry.circuit_opened_at = Some(Instant::now());
            true
        } else {
            false
        }
    }

    fn to_summary(
        &self,
        spec: &CerebellumSpec,
        health: Option<&CerebellumHealth>,
    ) -> CerebellumSummary {
        let h = health.cloned().unwrap_or_default();
        CerebellumSummary {
            spec: spec.clone(),
            has_secret: self.vault.has_cerebellum_secret(&spec.id),
            consecutive_failures: h.consecutive_failures,
            circuit_open: h.circuit_open,
            last_latency_ms: h.last_latency_ms,
            last_error: h.last_error,
        }
    }
}

fn build_failover_request(
    primary_req: &CerebellumStepRequest,
    fb_spec: &CerebellumSpec,
    fb_mode: ActionMode,
    handshake: &BodyHandshake,
    remote_session_id: &str,
    default_timeout_ms: u64,
) -> CerebellumStepRequest {
    let mut fb_req = primary_req.clone();
    fb_req.session_id = fb_spec
        .stateful_session
        .then(|| remote_session_id.to_owned());
    fb_req.budget_ms = fb_spec.timeout_ms.unwrap_or(default_timeout_ms);
    fb_req.action_request.mode = fb_mode;
    if fb_mode != ActionMode::ActionChunk {
        fb_req.action_request.chunk_spec = None;
    } else if fb_req.action_request.chunk_spec.is_none() {
        fb_req.action_request.chunk_spec =
            handshake
                .action_space_spec
                .as_ref()
                .map(|space| CerebellumChunkSpec {
                    action_space_id: space.action_space_id.clone(),
                    dt_ms: space.dt_ms,
                    horizon: space.horizon,
                    rtc_frozen_prefix: Vec::new(),
                });
    }
    if !fb_spec.supports_vision {
        fb_req.perception.frames.clear();
    }
    fb_req
}

fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(v4)) => v4.is_loopback(),
        Some(url::Host::Ipv6(v6)) => std::net::IpAddr::V6(v6).to_canonical().is_loopback(),
        None => false,
    }
}
