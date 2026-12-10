// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! External Body registry (`BodyRegistry`):
//! - Persists [`BodySpec`] entries in `oms` scoped `StateStore` (`body:<id>`).
//! - Manages Reverse-WS Bearer token hashes in `EmbodiedVault`.
//! - Supervises `StdioTransport` and `ForwardWsTransport` child connectors.
//! - Buffers recent zero-Base64 `OMBF` binary media frames per Body for `frame_id` resolution.
//! - Dynamically registers and maintains Option-A per-Body [`CapabilityGroup`]s (`b_<slug>` ->
//!   `ext_embodied_b_<slug>__*`) with a configurable disconnect grace window (`300s` default)
//!   that preserves Bot Prompt KV-Caches during brief disconnects.
//! - Mounts Body-declared operational manual [`RemoteSkillSpec`]s via `UpcallKind::Skill`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use proto::capability::{
    AgentExposure, CapabilityGroup, encode_remote_capability_name, namespace_remote_group,
};
use proto::event::Part;
use proto::identity::FieldPatch;
use proto::skill::{RemoteSkillSpec, SKILL_ENTRY_FILE, SkillPutFile};
use proto::{CapabilityOutput, SourceId, Value};
use sdk::CancelToken;
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::{info, warn};
use zeroize::Zeroizing;

use crate::blob_bridge::UploadedBlob;
use crate::body::transport::frame::DecodedMediaFrame;
use crate::body::transport::stdio::{StdioLaunchSpec, StdioTransport};
use crate::body::transport::ws_client::ForwardWsTransport;
use crate::body::transport::{BodyConnectionHandle, BodyTransportEvent};
use crate::cerebellum::CerebellumRegistry;
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{
    BodyHandshake, BodyInvokeToolCommand, BodyPatchRequest, BodyPerceptionFrame, BodySenseRequest,
    BodySpec, BodyStopCommand, BodyStopMode, BodyToolCancelCommand, BodyToolPart, BodyToolProgress,
    BodyToolResult, BodyTransportSpec, BodyUpsertRequest, CerebellumMediaFrame,
    DEFAULT_EMBODIED_GROUP, EmbodiedBodyOfflineSignal, EmbodiedBodyOnlineSignal, EmbodiedError,
    EmbodiedRegistryAction, EmbodiedRegistryChangedSignal, EmbodiedRegistryEntity, MediaFrameRef,
    Result, SIGNAL_SUFFIX_BODY_OFFLINE, SIGNAL_SUFFIX_BODY_ONLINE, SIGNAL_SUFFIX_REGISTRY_CHANGED,
    STATE_PREFIX_BODY, TOOL_ATTACH, body_dynamic_group_name, sanitize_untrusted_text,
    validate_env_key, validate_env_map, validate_identifier, wrap_untrusted_body_telemetry,
};
use crate::host_port::{EmbodiedHostPort, emit_typed_signal};
use crate::vault::EmbodiedVault;

const MAX_CACHED_MEDIA_FRAMES_PER_BODY: usize = 32;
const DEFAULT_SENSE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_TOOL_TIMEOUT_MS: u64 = 60_000;

static NEXT_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_req_id(prefix: &str) -> String {
    let n = NEXT_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{n}")
}

/// Callback invoked for `body.tool_progress` notifications during an active `body.invoke_tool`.
pub(crate) type ToolProgressSender = mpsc::UnboundedSender<Option<String>>;

#[derive(Debug)]
struct LiveBodySlot {
    connection_id: u64,
    handle: BodyConnectionHandle,
    handshake: BodyHandshake,
}

#[derive(Debug, Clone)]
struct MountedGroupEntry {
    raw_group_name: String,
    group: CapabilityGroup,
    handshake: BodyHandshake,
    grace_expires_at_ms: Option<i64>,
}

enum SupervisedConnector {
    Stdio(StdioTransport),
    ForwardWs(ForwardWsTransport),
}

impl SupervisedConnector {
    async fn shutdown(self) {
        match self {
            Self::Stdio(t) => t.shutdown().await,
            Self::ForwardWs(t) => t.shutdown().await,
        }
    }
}

struct PendingToolCall {
    tx: oneshot::Sender<BodyToolResult>,
    progress_tx: Option<ToolProgressSender>,
}

/// Registry and dynamic capability manager for external Body Adapters.
pub(crate) struct BodyRegistry {
    host: Arc<dyn EmbodiedHostPort>,
    vault: Arc<EmbodiedVault>,
    cerebellums: Arc<CerebellumRegistry>,
    runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
    transport_event_tx: mpsc::Sender<BodyTransportEvent>,
    lifecycle_cancel: CancelToken,
    specs: RwLock<BTreeMap<String, BodySpec>>,
    live: RwLock<BTreeMap<String, LiveBodySlot>>,
    mounted_groups: RwLock<BTreeMap<String, MountedGroupEntry>>,
    group_to_body: RwLock<BTreeMap<String, String>>,
    media_frames: RwLock<BTreeMap<String, VecDeque<DecodedMediaFrame>>>,
    pending_senses: Mutex<BTreeMap<String, oneshot::Sender<BodyPerceptionFrame>>>,
    pending_tools: Mutex<BTreeMap<String, PendingToolCall>>,
    connectors: Mutex<BTreeMap<String, SupervisedConnector>>,
    cached_skills: Mutex<BTreeMap<String, Vec<RemoteSkillSpec>>>,
}

impl std::fmt::Debug for BodyRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let specs = self
            .specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        let live = self
            .live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("BodyRegistry")
            .field("body_count", &specs)
            .field("online_body_count", &live)
            .finish_non_exhaustive()
    }
}

impl BodyRegistry {
    #[must_use]
    pub(crate) fn new(
        host: Arc<dyn EmbodiedHostPort>,
        vault: Arc<EmbodiedVault>,
        cerebellums: Arc<CerebellumRegistry>,
        runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
        transport_event_tx: mpsc::Sender<BodyTransportEvent>,
        lifecycle_cancel: CancelToken,
    ) -> Self {
        Self {
            host,
            vault,
            cerebellums,
            runtime_config,
            transport_event_tx,
            lifecycle_cancel,
            specs: RwLock::new(BTreeMap::new()),
            live: RwLock::new(BTreeMap::new()),
            mounted_groups: RwLock::new(BTreeMap::new()),
            group_to_body: RwLock::new(BTreeMap::new()),
            media_frames: RwLock::new(BTreeMap::new()),
            pending_senses: Mutex::new(BTreeMap::new()),
            pending_tools: Mutex::new(BTreeMap::new()),
            connectors: Mutex::new(BTreeMap::new()),
            cached_skills: Mutex::new(BTreeMap::new()),
        }
    }

    /// Hydrates persisted `BodySpec` records from `oms` scoped `StateStore` and starts managed
    /// `Stdio` / `ForwardWs` connectors.
    pub(crate) async fn hydrate_from_state(&self) -> Result<()> {
        let rows = self.host.state_scan(STATE_PREFIX_BODY).await?;
        let mut loaded = BTreeMap::new();
        for (key, value) in rows {
            match serde_json::from_value::<BodySpec>(value) {
                Ok(spec) => {
                    loaded.insert(spec.id.clone(), spec);
                }
                Err(err) => {
                    warn!(key = %key, error = %err, "skipping malformed persisted BodySpec");
                }
            }
        }
        let specs_to_start: Vec<BodySpec> = loaded.values().cloned().collect();
        *self
            .specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded;

        for spec in specs_to_start {
            self.reconcile_connector(&spec).await;
        }
        Ok(())
    }

    /// Returns total registered Body count.
    #[must_use]
    pub(crate) fn body_count(&self) -> usize {
        self.specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns count of currently connected Bodies.
    #[must_use]
    pub(crate) fn online_body_count(&self) -> usize {
        self.live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns count of currently mounted dynamic per-Body `CapabilityGroup`s.
    #[must_use]
    pub(crate) fn dynamic_group_count(&self) -> usize {
        self.mounted_groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Lists all persisted [`BodySpec`] entries.
    #[must_use]
    pub(crate) fn list_specs(&self) -> Vec<BodySpec> {
        self.specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Gets one persisted [`BodySpec`] by `body_id`.
    #[must_use]
    pub(crate) fn get_spec(&self, body_id: &str) -> Option<BodySpec> {
        self.specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .cloned()
    }

    /// Returns `true` when `body_id` is registered and enabled (`spec.enabled == true`).
    #[must_use]
    pub(crate) fn is_enabled(&self, body_id: &str) -> bool {
        self.specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .is_some_and(|spec| spec.enabled)
    }

    /// Returns `true` when `body_id` has a live active transport connection.
    #[must_use]
    pub(crate) fn is_online(&self, body_id: &str) -> bool {
        self.live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(body_id)
    }

    /// Returns the live [`BodyConnectionHandle`] for `body_id`, if connected.
    #[must_use]
    pub(crate) fn connection_handle(&self, body_id: &str) -> Option<BodyConnectionHandle> {
        self.live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .map(|slot| slot.handle.clone())
    }

    /// Returns the live (or grace-retained) [`BodyHandshake`] for `body_id`.
    #[must_use]
    pub(crate) fn handshake(&self, body_id: &str) -> Option<BodyHandshake> {
        if let Some(slot) = self
            .live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
        {
            return Some(slot.handshake.clone());
        }
        self.mounted_groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .map(|m| m.handshake.clone())
    }

    /// Returns the raw dynamic group name (`b_<slug>`) and grace expiry timestamp if mounted.
    #[must_use]
    pub(crate) fn mounted_group_info(&self, body_id: &str) -> (Option<String>, Option<i64>) {
        self.mounted_groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .map_or((None, None), |m| {
                (Some(m.raw_group_name.clone()), m.grace_expires_at_ms)
            })
    }

    /// Resolves a dynamic capability group name (raw `b_<slug>` or namespaced `ext_embodied_b_<slug>`)
    /// back to its owning `body_id`.
    #[must_use]
    pub(crate) fn body_id_for_group(&self, group_name: &str) -> Option<String> {
        let map = self
            .group_to_body
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(id) = map.get(group_name) {
            return Some(id.clone());
        }
        let source_id = self.host.source_id();
        for (raw, body_id) in map.iter() {
            if namespace_remote_group(source_id, raw) == group_name {
                return Some(body_id.clone());
            }
        }
        None
    }

    /// Returns all currently mounted dynamic per-Body [`CapabilityGroup`]s (in deterministic order).
    #[must_use]
    pub(crate) fn dynamic_capability_groups(&self) -> Vec<CapabilityGroup> {
        self.mounted_groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|entry| entry.group.clone())
            .collect()
    }

    /// Returns all currently cached [`RemoteSkillSpec`] trees across connected Bodies.
    pub(crate) async fn all_remote_skills(&self) -> Vec<RemoteSkillSpec> {
        self.cached_skills
            .lock()
            .await
            .values()
            .flat_map(|skills| skills.iter().cloned())
            .collect()
    }

    /// Upserts a validated Body registry entry into `StateStore`, updates `EmbodiedVault` `stdio`
    /// `secret_env` (if supplied or cleared), and reconciles any managed `Stdio` / `ForwardWs`
    /// connector. Returns `(spec, caps_changed, skills_changed)`.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn upsert(&self, req: BodyUpsertRequest) -> Result<(BodySpec, bool, bool)> {
        validate_identifier(&req.body_id, "body")?;
        validate_transport_spec(&req.transport)?;
        validate_secret_env_update(
            &req.transport,
            req.secret_env.as_ref(),
            &[],
            req.clear_secret_env,
        )?;

        if let Some(ref cereb_id) = req.default_cerebellum_id {
            validate_identifier(cereb_id, "cerebellum")?;
            if self.cerebellums.get_spec(cereb_id).is_none() {
                return Err(EmbodiedError::NotFound(format!(
                    "default_cerebellum_id '{cereb_id}' is not registered"
                )));
            }
            if let Some(hs) = self.handshake(&req.body_id) {
                let _ = self.cerebellums.validate_binding(&hs, cereb_id)?;
            }
        }

        let now_ms = self.host.now_ms();
        let existing = self.get_spec(&req.body_id);
        let default_cerebellum_id = if req.cerebellum_disabled {
            None
        } else {
            req.default_cerebellum_id.or_else(|| {
                existing
                    .as_ref()
                    .and_then(|e| e.default_cerebellum_id.clone())
            })
        };

        let spec = BodySpec {
            id: req.body_id.clone(),
            display_name: req
                .display_name
                .or_else(|| existing.as_ref().and_then(|e| e.display_name.clone())),
            transport: req.transport,
            enabled: req.enabled,
            default_cerebellum_id,
            cerebellum_disabled: req.cerebellum_disabled,
            force_require_safety_unlock: req.force_require_safety_unlock,
            hysteresis_override: req.hysteresis_override,
            max_rate_hz_override: req.max_rate_hz_override,
            created_at_ms: existing.as_ref().map_or(now_ms, |e| e.created_at_ms),
            updated_at_ms: now_ms,
        };

        if !matches!(spec.transport, BodyTransportSpec::Stdio { .. }) || req.clear_secret_env {
            let _ = self.vault.delete_body_secret_env(&spec.id)?;
        } else if let Some(secret_env) = req.secret_env {
            self.vault.set_body_secret_env(&spec.id, secret_env)?;
        }

        let val = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize BodySpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_BODY}{}", spec.id), val)
            .await?;
        self.specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.id.clone(), spec.clone());

        let (caps_changed, skills_changed) = if spec.enabled {
            self.reconcile_connector(&spec).await;
            (false, false)
        } else {
            self.disconnect_and_unmount(&spec.id, "body disabled by operator")
                .await
        };
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_REGISTRY_CHANGED,
            &EmbodiedRegistryChangedSignal {
                entity: EmbodiedRegistryEntity::Body,
                id: spec.id.clone(),
                action: EmbodiedRegistryAction::Upserted,
                changed_at_ms: now_ms,
            },
        )
        .await;
        Ok((spec, caps_changed, skills_changed))
    }

    /// Partially updates an existing Body registry entry while preserving omitted fields.
    /// Returns `(spec, caps_changed, skills_changed)`.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn patch(&self, req: BodyPatchRequest) -> Result<(BodySpec, bool, bool)> {
        validate_identifier(&req.body_id, "body")?;
        let mut spec = self
            .get_spec(&req.body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{}'", req.body_id)))?;
        let prev_enabled = spec.enabled;

        match req.display_name {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.display_name = None,
            FieldPatch::Set(name) => {
                let trimmed = name.trim().to_owned();
                spec.display_name = (!trimmed.is_empty()).then_some(trimmed);
            }
        }
        let transport_changed = if let Some(transport) = req.transport {
            validate_transport_spec(&transport)?;
            let changed = spec.transport != transport;
            spec.transport = transport;
            changed
        } else {
            false
        };
        validate_secret_env_update(
            &spec.transport,
            req.secret_env.as_ref(),
            &req.unset_secret_env,
            req.clear_secret_env,
        )?;
        if let Some(enabled) = req.enabled {
            spec.enabled = enabled;
        }
        let enabled_changed = spec.enabled != prev_enabled;
        self.apply_cerebellum_binding_patch(
            &mut spec,
            req.cerebellum_disabled,
            req.default_cerebellum_id,
        )?;
        if let Some(force) = req.force_require_safety_unlock {
            spec.force_require_safety_unlock = force;
        }
        match req.hysteresis_override {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.hysteresis_override = None,
            FieldPatch::Set(hint) => spec.hysteresis_override = Some(hint),
        }
        match req.max_rate_hz_override {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.max_rate_hz_override = None,
            FieldPatch::Set(hz) => {
                if hz == 0 {
                    return Err(EmbodiedError::InvalidArgument(
                        "max_rate_hz_override must be >= 1".to_owned(),
                    ));
                }
                spec.max_rate_hz_override = Some(hz);
            }
        }

        let secret_env_changed = if !matches!(spec.transport, BodyTransportSpec::Stdio { .. }) {
            self.vault.delete_body_secret_env(&spec.id)?
        } else if req.clear_secret_env
            || req.secret_env.is_some()
            || !req.unset_secret_env.is_empty()
        {
            self.vault.patch_body_secret_env(
                &spec.id,
                req.secret_env.as_ref(),
                &req.unset_secret_env,
                req.clear_secret_env,
            )?
        } else {
            false
        };

        let now_ms = self.host.now_ms();
        spec.updated_at_ms = now_ms;
        let val = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize BodySpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_BODY}{}", spec.id), val)
            .await?;
        self.specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.id.clone(), spec.clone());
        let (caps_changed, skills_changed) = if spec.enabled {
            if enabled_changed || transport_changed || secret_env_changed {
                self.reconcile_connector(&spec).await;
            }
            (false, false)
        } else {
            self.disconnect_and_unmount(&spec.id, "body disabled by operator")
                .await
        };
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_REGISTRY_CHANGED,
            &EmbodiedRegistryChangedSignal {
                entity: EmbodiedRegistryEntity::Body,
                id: spec.id.clone(),
                action: EmbodiedRegistryAction::Patched,
                changed_at_ms: now_ms,
            },
        )
        .await;
        Ok((spec, caps_changed, skills_changed))
    }

    /// Hot-enables or disables an existing Body without deleting its config, Reverse-WS token,
    /// or `stdio` vault secrets. Returns `(spec, caps_changed, skills_changed)`.
    pub(crate) async fn set_enabled(
        &self,
        body_id: &str,
        enabled: bool,
    ) -> Result<(BodySpec, bool, bool)> {
        validate_identifier(body_id, "body")?;
        let mut spec = self
            .get_spec(body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{body_id}'")))?;
        if spec.enabled == enabled {
            return Ok((spec, false, false));
        }

        let now_ms = self.host.now_ms();
        spec.enabled = enabled;
        spec.updated_at_ms = now_ms;
        let val = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize BodySpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_BODY}{}", spec.id), val)
            .await?;
        self.specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.id.clone(), spec.clone());

        let (caps_changed, skills_changed) = if enabled {
            self.reconcile_connector(&spec).await;
            (false, false)
        } else {
            self.disconnect_and_unmount(body_id, "body disabled by operator")
                .await
        };

        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_REGISTRY_CHANGED,
            &EmbodiedRegistryChangedSignal {
                entity: EmbodiedRegistryEntity::Body,
                id: spec.id.clone(),
                action: if enabled {
                    EmbodiedRegistryAction::Enabled
                } else {
                    EmbodiedRegistryAction::Disabled
                },
                changed_at_ms: now_ms,
            },
        )
        .await;
        Ok((spec, caps_changed, skills_changed))
    }

    fn apply_cerebellum_binding_patch(
        &self,
        spec: &mut BodySpec,
        cerebellum_disabled: Option<bool>,
        default_cerebellum_id: FieldPatch<String>,
    ) -> Result<()> {
        if cerebellum_disabled == Some(true)
            && let FieldPatch::Set(ref cid) = default_cerebellum_id
        {
            let trimmed = cid.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none") {
                return Err(EmbodiedError::InvalidArgument(
                    "cannot set 'cerebellum_disabled=true' together with a non-empty 'default_cerebellum_id'"
                        .to_owned(),
                ));
            }
        }
        if let Some(disabled) = cerebellum_disabled {
            spec.cerebellum_disabled = disabled;
            if disabled {
                spec.default_cerebellum_id = None;
            }
        }
        match default_cerebellum_id {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => spec.default_cerebellum_id = None,
            FieldPatch::Set(cid) => {
                let trimmed = cid.trim().to_owned();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                    spec.default_cerebellum_id = None;
                    spec.cerebellum_disabled = true;
                } else {
                    validate_identifier(&trimmed, "cerebellum")?;
                    if self.cerebellums.get_spec(&trimmed).is_none() {
                        return Err(EmbodiedError::NotFound(format!(
                            "default_cerebellum_id '{trimmed}' is not registered"
                        )));
                    }
                    if let Some(hs) = self.handshake(&spec.id) {
                        let _ = self.cerebellums.validate_binding(&hs, &trimmed)?;
                    }
                    spec.default_cerebellum_id = Some(trimmed);
                    spec.cerebellum_disabled = false;
                }
            }
        }
        Ok(())
    }

    /// Binds (or clears to Brain-only `none`) the default remote Cerebellum for `body_id`,
    /// performing eager compatibility verification whenever the Body's handshake is known.
    pub(crate) async fn bind_cerebellum(
        &self,
        body_id: &str,
        cerebellum_id: Option<String>,
    ) -> Result<BodySpec> {
        validate_identifier(body_id, "body")?;
        let mut spec = self
            .get_spec(body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{body_id}'")))?;

        let normalized = cerebellum_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));

        if let Some(ref cid) = normalized {
            validate_identifier(cid, "cerebellum")?;
            if self.cerebellums.get_spec(cid).is_none() {
                return Err(EmbodiedError::NotFound(format!(
                    "unknown cerebellum '{cid}'"
                )));
            }
            if let Some(hs) = self.handshake(body_id) {
                let _ = self.cerebellums.validate_binding(&hs, cid)?;
            }
            spec.default_cerebellum_id = Some(cid.clone());
            spec.cerebellum_disabled = false;
        } else {
            spec.default_cerebellum_id = None;
            spec.cerebellum_disabled = true;
        }
        spec.updated_at_ms = self.host.now_ms();

        let val = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize BodySpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_BODY}{}", spec.id), val)
            .await?;
        self.specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.id.clone(), spec.clone());
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_REGISTRY_CHANGED,
            &EmbodiedRegistryChangedSignal {
                entity: EmbodiedRegistryEntity::Body,
                id: spec.id.clone(),
                action: EmbodiedRegistryAction::Bound,
                changed_at_ms: spec.updated_at_ms,
            },
        )
        .await;
        Ok(spec)
    }

    /// Removes a Body completely: stops supervised connector, closes live socket, revokes token,
    /// deletes `stdio` vault secrets, unregisters its dynamic `CapabilityGroup` & remote `Skill`s,
    /// and deletes `StateStore` row.
    pub(crate) async fn remove(&self, body_id: &str) -> Result<(bool, bool)> {
        validate_identifier(body_id, "body")?;
        let existed = self
            .specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id)
            .is_some();

        let (group_removed, _skills_removed) = self
            .disconnect_and_unmount(body_id, "body removed by operator")
            .await;
        let _ = self.vault.revoke_body_token(body_id);
        let _ = self.vault.delete_body_secret_env(body_id);

        if existed {
            self.host
                .state_delete(&format!("{STATE_PREFIX_BODY}{body_id}"))
                .await?;
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_REGISTRY_CHANGED,
                &EmbodiedRegistryChangedSignal {
                    entity: EmbodiedRegistryEntity::Body,
                    id: body_id.to_owned(),
                    action: EmbodiedRegistryAction::Removed,
                    changed_at_ms: self.host.now_ms(),
                },
            )
            .await;
        }
        Ok((existed, group_removed))
    }

    async fn disconnect_and_unmount(&self, body_id: &str, reason: &str) -> (bool, bool) {
        self.stop_connector(body_id).await;
        let removed_slot = self
            .live
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id);
        if let Some(slot) = removed_slot {
            let _ = slot
                .handle
                .stop(BodyStopCommand {
                    mode: BodyStopMode::SoftPause,
                    directive_revision: 0,
                    reason: reason.to_owned(),
                })
                .await;
            slot.handle.close();
        }
        self.media_frames
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id);
        let skills_removed = self.cached_skills.lock().await.remove(body_id).is_some();
        let group_removed = self.unmount_dynamic_group(body_id);
        (group_removed, skills_removed)
    }

    /// Mints a fresh Reverse-WS Bearer token for a registered Body.
    pub(crate) async fn create_token(&self, body_id: &str) -> Result<Zeroizing<String>> {
        validate_identifier(body_id, "body")?;
        if self.get_spec(body_id).is_none() {
            return Err(EmbodiedError::NotFound(format!(
                "body '{body_id}' must be registered via body.upsert before creating a token"
            )));
        }
        let token = self.vault.create_body_token(body_id)?;
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_REGISTRY_CHANGED,
            &EmbodiedRegistryChangedSignal {
                entity: EmbodiedRegistryEntity::Body,
                id: body_id.to_owned(),
                action: EmbodiedRegistryAction::TokenCreated,
                changed_at_ms: self.host.now_ms(),
            },
        )
        .await;
        Ok(token)
    }

    /// Revokes a Body's Bearer token and immediately closes any live connection.
    pub(crate) async fn revoke_token(&self, body_id: &str) -> Result<bool> {
        validate_identifier(body_id, "body")?;
        let revoked = self.vault.revoke_body_token(body_id)?;
        let live_handle = self
            .live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .map(|s| s.handle.clone());
        if let Some(slot) = live_handle {
            let _ = slot
                .stop(BodyStopCommand {
                    mode: BodyStopMode::SoftPause,
                    directive_revision: 0,
                    reason: "body token revoked".to_owned(),
                })
                .await;
            slot.close();
        }
        if revoked {
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_REGISTRY_CHANGED,
                &EmbodiedRegistryChangedSignal {
                    entity: EmbodiedRegistryEntity::Body,
                    id: body_id.to_owned(),
                    action: EmbodiedRegistryAction::TokenRevoked,
                    changed_at_ms: self.host.now_ms(),
                },
            )
            .await;
        }
        Ok(revoked)
    }

    /// Handles a new authenticated Body connection, updating live state, mounting Option-A
    /// dynamic `CapabilityGroup` and remote `Skill`s, and returning whether capability/skill sync
    /// is needed.
    pub(crate) async fn on_connected(
        &self,
        body_id: &str,
        connection_id: u64,
        handshake: BodyHandshake,
        handle: BodyConnectionHandle,
    ) -> (bool, bool) {
        let now_ms = self.host.now_ms();
        // Replace any superseded live connection cleanly.
        let prev = self
            .live
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                body_id.to_owned(),
                LiveBodySlot {
                    connection_id,
                    handle,
                    handshake: handshake.clone(),
                },
            );
        if let Some(old) = prev
            && old.connection_id != connection_id
        {
            old.handle.close();
        }

        // Update or mount dynamic per-Body CapabilityGroup (Option A).
        let caps_changed = if handshake.domain_tools.is_empty() {
            self.unmount_dynamic_group(body_id)
        } else {
            let raw_group_name = body_dynamic_group_name(body_id);
            let group = build_dynamic_body_group(
                self.host.source_id(),
                body_id,
                &raw_group_name,
                &handshake,
            );
            let mut groups = self
                .mounted_groups
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = groups
                .get(body_id)
                .is_none_or(|prev_m| prev_m.group != group);
            groups.insert(
                body_id.to_owned(),
                MountedGroupEntry {
                    raw_group_name: raw_group_name.clone(),
                    group,
                    handshake: handshake.clone(),
                    grace_expires_at_ms: None,
                },
            );
            self.group_to_body
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(raw_group_name, body_id.to_owned());
            changed
        };

        // Upload and mount Body-declared remote skills via UpcallKind::Skill.
        let skills_changed = self.refresh_body_skills(body_id, &handshake).await;

        let media_stream_ids: Vec<String> = handshake
            .media_streams
            .iter()
            .map(|m| m.stream_id.clone())
            .collect();
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_BODY_ONLINE,
            &EmbodiedBodyOnlineSignal {
                body_id: body_id.to_owned(),
                display_name: handshake.display_name,
                kind_label: handshake.kind_label,
                require_safety_unlock: handshake.require_safety_unlock,
                domain_tool_count: handshake.domain_tools.len(),
                media_stream_ids,
                connected_at_ms: now_ms,
            },
        )
        .await;

        (caps_changed, skills_changed)
    }

    /// Handles Body disconnection. Returns `(is_current_connection, caps_changed, skills_changed)`.
    pub(crate) async fn on_disconnected(
        &self,
        body_id: &str,
        connection_id: u64,
        reason: &str,
    ) -> (bool, bool, bool) {
        let removed_current = {
            let mut live = self
                .live
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if live
                .get(body_id)
                .is_some_and(|slot| slot.connection_id == connection_id)
            {
                live.remove(body_id);
                true
            } else {
                false
            }
        };
        if !removed_current {
            return (false, false, false);
        }

        let grace_secs = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .disconnect_grace_secs;
        let now_ms = self.host.now_ms();

        let caps_changed = if grace_secs == 0 {
            self.unmount_dynamic_group(body_id)
        } else {
            let mut groups = self
                .mounted_groups
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = groups.get_mut(body_id) {
                let deadline = now_ms.saturating_add(
                    i64::try_from(grace_secs.saturating_mul(1_000)).unwrap_or(i64::MAX),
                );
                entry.grace_expires_at_ms = Some(deadline);
            }
            false
        };

        let skills_changed = self.cached_skills.lock().await.remove(body_id).is_some();

        info!(
            body_id = %body_id,
            connection_id,
            grace_secs,
            reason = %reason,
            "Body disconnected"
        );
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_BODY_OFFLINE,
            &EmbodiedBodyOfflineSignal {
                body_id: body_id.to_owned(),
                reason: reason.to_owned(),
                grace_secs,
                disconnected_at_ms: now_ms,
            },
        )
        .await;

        (true, caps_changed, skills_changed)
    }

    /// Sweeps any offline dynamic `CapabilityGroup`s whose disconnect grace window has expired.
    /// Returns `true` if any group was unregistered (requiring `CapabilitiesSync`).
    pub(crate) fn sweep_expired_grace(&self) -> bool {
        let now_ms = self.host.now_ms();
        let expired: Vec<String> = {
            let groups = self
                .mounted_groups
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            groups
                .iter()
                .filter_map(|(body_id, entry)| {
                    entry
                        .grace_expires_at_ms
                        .filter(|&deadline| now_ms >= deadline)
                        .map(|_| body_id.clone())
                })
                .collect()
        };
        let mut changed = false;
        for body_id in expired {
            if self.unmount_dynamic_group(&body_id) {
                info!(body_id = %body_id, "disconnect grace window expired; unmounted dynamic CapabilityGroup");
                changed = true;
            }
        }
        changed
    }

    /// Records a decoded zero-Base64 `OMBF` binary frame in the Body's bounded media cache.
    pub(crate) fn store_media_frame(&self, body_id: &str, frame: DecodedMediaFrame) {
        let mut map = self
            .media_frames
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ring = map.entry(body_id.to_owned()).or_default();
        if ring.len() >= MAX_CACHED_MEDIA_FRAMES_PER_BODY {
            ring.pop_front();
        }
        ring.push_back(frame);
    }

    /// Looks up a cached binary `OMBF` frame by `(body_id, frame_id)`.
    #[must_use]
    pub(crate) fn take_or_get_media_frame(
        &self,
        body_id: &str,
        frame_id: &str,
    ) -> Option<DecodedMediaFrame> {
        let map = self
            .media_frames
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(body_id)?
            .iter()
            .rev()
            .find(|f| f.header.frame_id == frame_id)
            .cloned()
    }

    /// Resolves `MediaFrameRef` entries into base64-encoded [`CerebellumMediaFrame`]s for remote
    /// vision-capable Cerebellums.
    #[must_use]
    pub(crate) fn resolve_cerebellum_frames(
        &self,
        body_id: &str,
        refs: &[MediaFrameRef],
    ) -> Vec<CerebellumMediaFrame> {
        let mut out = Vec::new();
        for fref in refs {
            if let Some(ref b64) = fref.data_base64 {
                out.push(CerebellumMediaFrame {
                    stream_id: fref.stream_id.clone(),
                    mime: fref.mime.clone(),
                    width: fref.width,
                    height: fref.height,
                    data_base64: b64.clone(),
                });
            } else if let Some(decoded) = self.take_or_get_media_frame(body_id, &fref.frame_id) {
                out.push(CerebellumMediaFrame {
                    stream_id: fref.stream_id.clone(),
                    mime: decoded.header.mime,
                    width: decoded.header.width.or(fref.width),
                    height: decoded.header.height.or(fref.height),
                    data_base64: BASE64_STANDARD.encode(&decoded.payload),
                });
            }
        }
        out
    }

    /// Uploads a referenced `MediaFrameRef` (binary `OMBF` cache or inline base64) to `/v1/blobs`
    /// and returns `(UploadedBlob, width, height)` for shared use by Bot `observe` and client `body.sense`.
    pub(crate) async fn upload_media_ref_to_blob(
        &self,
        body_id: &str,
        fref: &MediaFrameRef,
        cancel: &CancelToken,
    ) -> Result<(UploadedBlob, Option<u32>, Option<u32>)> {
        let (bytes, mime, width, height) =
            if let Some(decoded) = self.take_or_get_media_frame(body_id, &fref.frame_id) {
                (
                    decoded.payload,
                    decoded.header.mime,
                    decoded.header.width.or(fref.width),
                    decoded.header.height.or(fref.height),
                )
            } else if let Some(ref b64) = fref.data_base64 {
                let raw = BASE64_STANDARD.decode(b64).map_err(|err| {
                    EmbodiedError::InvalidArgument(format!(
                        "invalid inline base64 media frame '{}': {err}",
                        fref.frame_id
                    ))
                })?;
                (Bytes::from(raw), fref.mime.clone(), fref.width, fref.height)
            } else {
                return Err(EmbodiedError::NotFound(format!(
                    "media frame '{}' not found in Body '{}' binary buffer",
                    fref.frame_id, body_id
                )));
            };

        let ext = mime_extension(&mime);
        let name = Some(format!("{}_{}.{ext}", fref.stream_id, fref.frame_id));
        let uploaded = self.host.upload_blob(bytes, mime, name, cancel).await?;
        Ok((uploaded, width, height))
    }

    /// Uploads a raw `frame_id` (e.g. attached to a `BodyEvent::Emergency`) to `/v1/blobs` if present.
    pub(crate) async fn upload_frame_id_if_cached(
        &self,
        body_id: &str,
        frame_id: &str,
        cancel: &CancelToken,
    ) -> Option<Part> {
        let decoded = self.take_or_get_media_frame(body_id, frame_id)?;
        let ext = mime_extension(&decoded.header.mime);
        let name = Some(format!("{}_{}.{ext}", decoded.header.stream_id, frame_id));
        self.host
            .upload_blob(decoded.payload, decoded.header.mime, name, cancel)
            .await
            .ok()
            .map(|u| u.part)
    }

    /// Sends an on-demand `body.sense` request and awaits the correlated `body.sense_result`.
    pub(crate) async fn sense(
        &self,
        body_id: &str,
        include_media: bool,
        stream_ids: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<BodyPerceptionFrame> {
        let handle = self.connection_handle(body_id).ok_or_else(|| {
            EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' is offline, waiting for reconnect"
            ))
        })?;
        let request_id = next_req_id("sense");
        let (tx, rx) = oneshot::channel();
        self.pending_senses
            .lock()
            .await
            .insert(request_id.clone(), tx);

        if let Err(err) = handle
            .sense(BodySenseRequest {
                request_id: request_id.clone(),
                include_media,
                stream_ids,
            })
            .await
        {
            self.pending_senses.lock().await.remove(&request_id);
            return Err(err);
        }

        let timed = tokio::time::timeout(DEFAULT_SENSE_TIMEOUT, rx);
        match cancel.run_until_cancelled(timed).await {
            None => {
                self.pending_senses.lock().await.remove(&request_id);
                Err(EmbodiedError::Cancelled)
            }
            Some(Err(_)) => {
                self.pending_senses.lock().await.remove(&request_id);
                Err(EmbodiedError::Timeout(format!(
                    "body.sense on '{body_id}' timed out"
                )))
            }
            Some(Ok(Err(_))) => Err(EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' disconnected during body.sense"
            ))),
            Some(Ok(Ok(frame))) => Ok(frame),
        }
    }

    /// Completes a pending `body.sense` correlation slot.
    pub(crate) async fn complete_sense(&self, request_id: &str, frame: BodyPerceptionFrame) {
        if let Some(tx) = self.pending_senses.lock().await.remove(request_id) {
            let _ = tx.send(frame);
        }
    }

    /// Invokes a Body-declared System-2 domain tool via `body.invoke_tool`, relaying progress and
    /// cooperative `body.tool_cancel` on `cancel`, and converting media parts via `/v1/blobs`.
    pub(crate) async fn invoke_domain_tool(
        &self,
        body_id: &str,
        tool_name: &str,
        args: Value,
        progress_tx: Option<ToolProgressSender>,
        cancel: &CancelToken,
    ) -> Result<CapabilityOutput> {
        let Some(handle) = self.connection_handle(body_id) else {
            return Err(EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' is offline, waiting for reconnect"
            )));
        };

        let call_id = next_req_id("btool");
        let (tx, rx) = oneshot::channel();
        self.pending_tools
            .lock()
            .await
            .insert(call_id.clone(), PendingToolCall { tx, progress_tx });

        if let Err(err) = handle
            .invoke_tool(BodyInvokeToolCommand {
                call_id: call_id.clone(),
                tool_name: tool_name.to_owned(),
                args,
                timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
            })
            .await
        {
            self.pending_tools.lock().await.remove(&call_id);
            return Err(err);
        }

        let timed = tokio::time::timeout(Duration::from_millis(DEFAULT_TOOL_TIMEOUT_MS), rx);
        let raw_result = match cancel.run_until_cancelled(timed).await {
            None => {
                self.pending_tools.lock().await.remove(&call_id);
                let _ = handle
                    .cancel_tool(BodyToolCancelCommand {
                        call_id,
                        reason: "cancelled by brain or emergency preemption".to_owned(),
                    })
                    .await;
                return Err(EmbodiedError::Cancelled);
            }
            Some(Err(_)) => {
                self.pending_tools.lock().await.remove(&call_id);
                let _ = handle
                    .cancel_tool(BodyToolCancelCommand {
                        call_id,
                        reason: "tool invocation timeout".to_owned(),
                    })
                    .await;
                return Err(EmbodiedError::Timeout(format!(
                    "body domain tool '{body_id}.{tool_name}' timed out"
                )));
            }
            Some(Ok(Err(_))) => {
                return Err(EmbodiedError::TemporarilyUnavailable(format!(
                    "body '{body_id}' disconnected while executing tool '{tool_name}'"
                )));
            }
            Some(Ok(Ok(res))) => res,
        };

        let mut parts = Vec::with_capacity(raw_result.parts.len());
        for part in raw_result.parts {
            match part {
                BodyToolPart::Text { text } => {
                    parts.push(Part::text(wrap_untrusted_body_telemetry(
                        body_id, &text, 8_192,
                    )));
                }
                BodyToolPart::Json { value } => {
                    let rendered = serde_json::to_string(&value).unwrap_or_default();
                    parts.push(Part::text(wrap_untrusted_body_telemetry(
                        body_id, &rendered, 8_192,
                    )));
                }
                BodyToolPart::Media { frame } => {
                    match self.upload_media_ref_to_blob(body_id, &frame, cancel).await {
                        Ok((uploaded, _, _)) => parts.push(uploaded.part),
                        Err(err) => {
                            parts.push(Part::text(format!(
                                "[media frame '{}' unavailable: {err}]",
                                frame.frame_id
                            )));
                        }
                    }
                }
            }
        }
        if parts.is_empty() {
            parts.push(Part::text("ok"));
        }

        if raw_result.is_error {
            Ok(CapabilityOutput::error(parts))
        } else {
            Ok(CapabilityOutput::ok(parts))
        }
    }

    /// Relays a `body.tool_progress` heartbeat to the active caller.
    pub(crate) async fn handle_tool_progress(&self, progress: BodyToolProgress) {
        let guard = self.pending_tools.lock().await;
        if let Some(pending) = guard.get(&progress.call_id)
            && let Some(ref tx) = pending.progress_tx
        {
            let _ = tx.send(progress.message);
        }
    }

    /// Completes a pending `body.invoke_tool` call.
    pub(crate) async fn complete_tool_result(&self, result: BodyToolResult) {
        if let Some(pending) = self.pending_tools.lock().await.remove(&result.call_id) {
            let _ = pending.tx.send(result);
        }
    }

    /// Shuts down all managed `Stdio` / `ForwardWs` connectors and live connections cleanly.
    pub(crate) async fn shutdown_all(&self) {
        let connectors: Vec<SupervisedConnector> = {
            let mut guard = self.connectors.lock().await;
            std::mem::take(&mut *guard).into_values().collect()
        };
        for c in connectors {
            c.shutdown().await;
        }
        let handles: Vec<BodyConnectionHandle> = {
            let mut guard = self
                .live
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
                .into_values()
                .map(|slot| slot.handle)
                .collect()
        };
        for handle in handles {
            handle.close();
        }
    }

    fn unmount_dynamic_group(&self, body_id: &str) -> bool {
        let removed = self
            .mounted_groups
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id);
        if let Some(entry) = removed {
            self.group_to_body
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&entry.raw_group_name);
            true
        } else {
            false
        }
    }

    async fn refresh_body_skills(&self, body_id: &str, handshake: &BodyHandshake) -> bool {
        if handshake.skills.is_empty() {
            return self.cached_skills.lock().await.remove(body_id).is_some();
        }
        let mut uploaded = Vec::with_capacity(handshake.skills.len());
        for skill in &handshake.skills {
            match self
                .host
                .upload_skill_blob(&skill.content, SKILL_ENTRY_FILE)
                .await
            {
                Ok(blob_id) => {
                    uploaded.push(RemoteSkillSpec {
                        name: skill.name.clone(),
                        description: skill.description.clone(),
                        files: vec![SkillPutFile {
                            path: SKILL_ENTRY_FILE.to_owned(),
                            blob_id,
                            executable: false,
                        }],
                    });
                }
                Err(err) => {
                    warn!(
                        body_id = %body_id,
                        skill = %skill.name,
                        error = %err,
                        "failed to upload Body remote skill blob"
                    );
                }
            }
        }
        let mut cache = self.cached_skills.lock().await;
        let changed = cache.get(body_id) != Some(&uploaded);
        if uploaded.is_empty() {
            cache.remove(body_id);
        } else {
            cache.insert(body_id.to_owned(), uploaded);
        }
        changed
    }

    async fn reconcile_connector(&self, spec: &BodySpec) {
        self.stop_connector(&spec.id).await;
        if !spec.enabled {
            return;
        }
        match &spec.transport {
            BodyTransportSpec::ReverseWs => {}
            BodyTransportSpec::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                let secret_env = self.vault.get_body_secret_env(&spec.id);
                let transport = StdioTransport::spawn(
                    spec.id.clone(),
                    StdioLaunchSpec {
                        command: command.clone(),
                        args: args.clone(),
                        cwd: cwd.clone(),
                        env: env.clone(),
                        secret_env,
                    },
                    Arc::clone(&self.runtime_config),
                    self.transport_event_tx.clone(),
                    &self.lifecycle_cancel,
                );
                self.connectors
                    .lock()
                    .await
                    .insert(spec.id.clone(), SupervisedConnector::Stdio(transport));
            }
            BodyTransportSpec::ForwardWs { url } => {
                let transport = ForwardWsTransport::spawn(
                    spec.id.clone(),
                    url.clone(),
                    Arc::clone(&self.runtime_config),
                    self.transport_event_tx.clone(),
                    &self.lifecycle_cancel,
                );
                self.connectors
                    .lock()
                    .await
                    .insert(spec.id.clone(), SupervisedConnector::ForwardWs(transport));
            }
        }
    }

    async fn stop_connector(&self, body_id: &str) {
        let prev = self.connectors.lock().await.remove(body_id);
        if let Some(c) = prev {
            c.shutdown().await;
        }
    }
}

fn build_dynamic_body_group(
    source_id: &SourceId,
    body_id: &str,
    raw_group_name: &str,
    handshake: &BodyHandshake,
) -> CapabilityGroup {
    let safe_display = sanitize_untrusted_text(&handshake.display_name, 120);
    let safe_desc = handshake
        .description
        .as_deref()
        .map(|d| sanitize_untrusted_text(d, 240));
    let claim = match safe_desc {
        Some(desc) if !desc.is_empty() => {
            format!("Embodied domain tools for Body '{body_id}' ({safe_display}): {desc}")
        }
        _ => format!(
            "Embodied System-2 domain tools for Body '{body_id}' ({safe_display}; {} tools)",
            handshake.domain_tools.len()
        ),
    };
    let attach_tool = encode_remote_capability_name(source_id, DEFAULT_EMBODIED_GROUP, TOOL_ATTACH);
    let instructions = format!(
        "These System-2 domain tools execute directly on embodied Body '{body_id}'. \
         You MUST hold an active lease on '{body_id}' (via `{attach_tool}`) and the Body must be unlocked before calling these tools. \
         While a domain tool runs, normal System-1 Cerebellum actions pause automatically while emergency monitoring stays active."
    );
    CapabilityGroup {
        name: raw_group_name.to_owned(),
        exposure: AgentExposure::Bot,
        claim: Some(claim),
        instructions: Some(instructions),
        entries: handshake.domain_tools.clone(),
    }
}

fn validate_transport_spec(transport: &BodyTransportSpec) -> Result<()> {
    match transport {
        BodyTransportSpec::ReverseWs => Ok(()),
        BodyTransportSpec::Stdio { command, env, .. } => {
            if command.trim().is_empty() {
                return Err(EmbodiedError::InvalidArgument(
                    "stdio transport requires non-empty command".to_owned(),
                ));
            }
            validate_env_map(env)?;
            Ok(())
        }
        BodyTransportSpec::ForwardWs { url } => {
            let trimmed = url.trim();
            if !(trimmed.starts_with("ws://") || trimmed.starts_with("wss://")) {
                return Err(EmbodiedError::InvalidArgument(format!(
                    "forward_ws transport url '{url}' must start with ws:// or wss://"
                )));
            }
            Ok(())
        }
    }
}

fn validate_secret_env_update(
    transport: &BodyTransportSpec,
    secret_env: Option<&BTreeMap<String, String>>,
    unset_secret_env: &[String],
    clear_secret_env: bool,
) -> Result<()> {
    if clear_secret_env && secret_env.is_some_and(|m| !m.is_empty()) {
        return Err(EmbodiedError::InvalidArgument(
            "cannot set both 'secret_env' and 'clear_secret_env=true'".to_owned(),
        ));
    }
    if secret_env.is_some_and(|m| !m.is_empty())
        && !matches!(transport, BodyTransportSpec::Stdio { .. })
    {
        return Err(EmbodiedError::InvalidArgument(
            "'secret_env' is only supported for stdio transport".to_owned(),
        ));
    }
    if let Some(map) = secret_env {
        validate_env_map(map)?;
    }
    for key in unset_secret_env {
        validate_env_key(key)?;
    }
    Ok(())
}

fn mime_extension(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "audio/wav" => "wav",
        "audio/ogg" => "ogg",
        "application/json" => "json",
        _ => "bin",
    }
}
