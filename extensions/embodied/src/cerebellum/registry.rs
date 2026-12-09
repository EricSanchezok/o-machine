// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Extension-internal multi-model remote [`CerebellumRegistry`] managing persistence in scoped
//! `StateStore` (`cerebellum:*`), vault secret binding, Body compatibility checks, routing
//! precedence (`Directive.cerebellum_override -> Body binding -> mode default -> fallback_id`),
//! circuit-breaker failover, and stateful session resets.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::identity::FieldPatch;
use sdk::CancelToken;
use serde_json::Value;
use tracing::warn;

use crate::cerebellum::driver::build_driver;
use crate::contract::{
    ActionMode, BodyHandshake, BodySpec, CerebellumListRequest, CerebellumListResponse,
    CerebellumPatchRequest, CerebellumSpec, CerebellumStepRequest, CerebellumStepResponse,
    CerebellumSummary, CerebellumTestReport, CerebellumUpsertRequest, Directive, EmbodiedError,
    EmbodiedRegistryAction, EmbodiedRegistryChangedSignal, EmbodiedRegistryEntity, Result,
    SIGNAL_SUFFIX_REGISTRY_CHANGED, STATE_PREFIX_CEREBELLUM, STATE_PREFIX_MODE_DEFAULT,
    default_modes_for_protocol, resolve_compatible_action_mode, validate_cerebellum_spec,
    validate_identifier,
};
use crate::host_port::{EmbodiedHostPort, emit_typed_signal};
use crate::vault::EmbodiedVault;

#[derive(Debug, Default, Clone)]
struct CerebellumHealth {
    consecutive_failures: u32,
    circuit_open: bool,
    last_latency_ms: Option<u64>,
    last_error: Option<String>,
}

/// Resolved remote Cerebellum and negotiated [`ActionMode`] ready for step execution.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedCerebellum {
    pub(crate) spec: CerebellumSpec,
    pub(crate) action_mode: ActionMode,
}

/// Multi-model remote Cerebellum registry (`100%` remote API-driven).
pub(crate) struct CerebellumRegistry {
    host: Arc<dyn EmbodiedHostPort>,
    vault: Arc<EmbodiedVault>,
    http: reqwest::Client,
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
        let http = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            host,
            vault,
            http,
            specs: RwLock::new(BTreeMap::new()),
            mode_defaults: RwLock::new(BTreeMap::new()),
            health: RwLock::new(BTreeMap::new()),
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

    /// Upserts a validated remote Cerebellum specification, updating `EmbodiedVault` and `StateStore`.
    pub(crate) async fn upsert(&self, req: CerebellumUpsertRequest) -> Result<CerebellumSummary> {
        validate_identifier(&req.id, "cerebellum")?;
        let now_ms = self.host.now_ms();
        let existing = self.get_spec(&req.id);

        let supported_modes = if req.supported_action_modes.is_empty() {
            default_modes_for_protocol(req.protocol)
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
            // Allow setting fallback_id only to an already-registered cerebellum.
            return Err(EmbodiedError::NotFound(format!(
                "fallback_id '{fb}' does not reference a registered cerebellum"
            )));
        }

        // Update vault secret atomically before persisting metadata.
        if req.clear_api_key {
            let _ = self.vault.delete_cerebellum_secret(&req.id)?;
        } else if let Some(api_key) = req.api_key {
            self.vault.set_cerebellum_secret(&req.id, api_key)?;
        }
        let has_secret = self.vault.has_cerebellum_secret(&req.id);

        let spec = CerebellumSpec {
            id: req.id.clone(),
            display_name: req.display_name,
            protocol: req.protocol,
            endpoint: req.endpoint.trim().to_owned(),
            model: req
                .model
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty()),
            supported_action_modes: supported_modes,
            supports_vision: req.supports_vision,
            action_space_id: req.action_space_id,
            observation_space_id: req.observation_space_id,
            stateful_session: req.stateful_session,
            timeout_ms: req.timeout_ms,
            max_tokens: req.max_tokens,
            reasoning_effort: req.reasoning_effort,
            fallback_id: req.fallback_id,
            auth_secret_ref: has_secret.then(|| format!("cerebellum:{}", req.id)),
            auth_header_name: req.auth_header_name,
            extra: req.extra,
            created_at_ms: existing.as_ref().map_or(now_ms, |e| e.created_at_ms),
            updated_at_ms: now_ms,
        };
        validate_cerebellum_spec(&spec)?;

        let serialized = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize CerebellumSpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_CEREBELLUM}{}", spec.id), serialized)
            .await?;

        if let Some(mode) = req.set_default_for_mode {
            if !spec.supported_action_modes.contains(&mode) {
                return Err(EmbodiedError::Incompatible(format!(
                    "cerebellum '{}' does not support mode '{mode}'",
                    spec.id
                )));
            }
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
                action: EmbodiedRegistryAction::Upserted,
                changed_at_ms: now_ms,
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
                default_modes_for_protocol(spec.protocol)
            } else {
                modes
            };
        }
        if let Some(v) = req.supports_vision {
            spec.supports_vision = v;
        }
        match req.action_space_id {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.action_space_id = None,
            FieldPatch::Set(v) => spec.action_space_id = Some(v),
        }
        match req.observation_space_id {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.observation_space_id = None,
            FieldPatch::Set(v) => spec.observation_space_id = Some(v),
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

        if req.clear_api_key {
            let _ = self.vault.delete_cerebellum_secret(&spec.id)?;
        } else if let Some(api_key) = req.api_key {
            self.vault.set_cerebellum_secret(&spec.id, api_key)?;
        }
        let has_secret = self.vault.has_cerebellum_secret(&spec.id);
        spec.auth_secret_ref = has_secret.then(|| format!("cerebellum:{}", spec.id));
        let now_ms = self.host.now_ms();
        spec.updated_at_ms = now_ms;
        validate_cerebellum_spec(&spec)?;

        if let Some(mode) = req.set_default_for_mode
            && !spec.supported_action_modes.contains(&mode)
        {
            return Err(EmbodiedError::Incompatible(format!(
                "cerebellum '{}' does not support mode '{mode}'",
                spec.id
            )));
        }

        let serialized = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize CerebellumSpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_CEREBELLUM}{}", spec.id), serialized)
            .await?;

        if let Some(mode) = req.set_default_for_mode {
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
                action: EmbodiedRegistryAction::Patched,
                changed_at_ms: now_ms,
            },
        )
        .await;
        Ok(self.to_summary(&spec, None))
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

    /// Probes connectivity to registered Cerebellum `id`.
    pub(crate) async fn test_endpoint(
        &self,
        id: &str,
        default_timeout_ms: u64,
    ) -> Result<CerebellumTestReport> {
        let spec = self
            .get_spec(id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown cerebellum '{id}'")))?;
        let api_key = self.vault.get_cerebellum_secret(id);
        let timeout =
            Duration::from_millis(spec.timeout_ms.unwrap_or(default_timeout_ms).max(1_000));
        let driver = build_driver(spec.protocol, self.http.clone());
        let report = driver
            .probe(&spec, api_key.as_deref().map(String::as_str), timeout)
            .await?;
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

    /// Resolves the active Cerebellum following strict routing precedence:
    /// `Directive.cerebellum_override` -> `session_cerebellum_id` -> `BodySpec.default_cerebellum_id`
    /// -> global `mode_defaults` -> `None` (Brain-only mode).
    ///
    /// Automatically walks `fallback_id` (cycle-safe) when the primary Cerebellum's circuit breaker
    /// is open.
    pub(crate) fn resolve_for_session(
        &self,
        body_spec: &BodySpec,
        handshake: &BodyHandshake,
        session_override: Option<&str>,
        directive: Option<&Directive>,
    ) -> Result<Option<ResolvedCerebellum>> {
        let explicit = directive
            .and_then(|d| d.cerebellum_override.as_deref())
            .or(session_override);

        let primary_id = if let Some(raw) = explicit {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                return Ok(None);
            }
            Some(trimmed.to_owned())
        } else if body_spec.cerebellum_disabled {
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

        // Walk primary -> fallback_id chain skipping open-circuit entries.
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
        let mut first_candidate: Option<ResolvedCerebellum> = None;

        while let Some(id) = cursor {
            if !visited.insert(id.to_owned()) {
                break;
            }
            let spec = specs.get(id).ok_or_else(|| {
                EmbodiedError::NotFound(format!("configured cerebellum '{id}' is not registered"))
            })?;
            let action_mode = resolve_compatible_action_mode(handshake, spec)?;
            let is_open = health.get(id).is_some_and(|h| h.circuit_open);
            let candidate = ResolvedCerebellum {
                spec: spec.clone(),
                action_mode,
            };
            if first_candidate.is_none() {
                first_candidate = Some(candidate.clone());
            }
            if !is_open {
                return Ok(Some(candidate));
            }
            cursor = spec.fallback_id.as_deref();
        }

        // All candidates in the chain had open circuits; surface error so loop halts & escalates.
        Err(EmbodiedError::TemporarilyUnavailable(format!(
            "all candidate cerebellums starting at '{start_id}' have open circuit breakers"
        )))
    }

    /// Executes one remote Cerebellum step with automatic circuit-breaker accounting and single-hop
    /// failover to `fallback_id` when the primary trips the threshold.
    pub(crate) async fn execute_step(
        &self,
        resolved: &ResolvedCerebellum,
        handshake: &BodyHandshake,
        req: &CerebellumStepRequest,
        default_timeout_ms: u64,
        circuit_breaker_threshold: u32,
        cancel: &CancelToken,
    ) -> Result<CerebellumStepResponse> {
        match self
            .invoke_once(&resolved.spec, req, default_timeout_ms, cancel)
            .await
        {
            Ok(resp) => {
                self.record_success(&resolved.spec.id, resp.latency_ms);
                Ok(resp)
            }
            Err(EmbodiedError::Cancelled) => Err(EmbodiedError::Cancelled),
            Err(primary_err) => {
                let tripped = self.record_failure(
                    &resolved.spec.id,
                    &primary_err.to_string(),
                    circuit_breaker_threshold,
                );
                if tripped
                    && let Some(ref fb_id) = resolved.spec.fallback_id
                    && let Some(fb_spec) = self.get_spec(fb_id)
                    && resolve_compatible_action_mode(handshake, &fb_spec).is_ok()
                {
                    warn!(
                        primary = %resolved.spec.id,
                        fallback = %fb_spec.id,
                        error = %primary_err,
                        "cerebellum circuit tripped; failing over to fallback_id"
                    );
                    match self
                        .invoke_once(&fb_spec, req, default_timeout_ms, cancel)
                        .await
                    {
                        Ok(fb_resp) => {
                            self.record_success(&fb_spec.id, fb_resp.latency_ms);
                            return Ok(fb_resp);
                        }
                        Err(fb_err) => {
                            let _ = self.record_failure(
                                &fb_spec.id,
                                &fb_err.to_string(),
                                circuit_breaker_threshold,
                            );
                            return Err(fb_err);
                        }
                    }
                }
                Err(primary_err)
            }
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
        let driver = build_driver(spec.protocol, self.http.clone());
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
        let driver = build_driver(spec.protocol, self.http.clone());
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

    fn record_success(&self, id: &str, latency_ms: u64) {
        let mut health = self
            .health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = health.entry(id.to_owned()).or_default();
        entry.consecutive_failures = 0;
        entry.circuit_open = false;
        entry.last_latency_ms = Some(latency_ms);
        entry.last_error = None;
    }

    fn record_failure(&self, id: &str, err: &str, threshold: u32) -> bool {
        let mut health = self
            .health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = health.entry(id.to_owned()).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_error = Some(err.to_owned());
        if entry.consecutive_failures >= threshold.max(1) {
            entry.circuit_open = true;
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
