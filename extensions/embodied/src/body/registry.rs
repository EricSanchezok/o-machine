// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! External Body registry (`BodyRegistry`):
//! - Persists [`BodySpec`] entries in `oms` scoped `StateStore` (`body:<id>`).
//! - Manages Reverse-WS Bearer token hashes in `EmbodiedVault`.
//! - Supervises `StdioTransport` and `ForwardWsTransport` child connectors.
//! - Dynamically registers and maintains Option-A per-Body [`CapabilityGroup`]s (`b_<slug>` ->
//!   `ext_embodied_b_<slug>__*`) and remote `Skill`s with a unified disconnect grace window.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, RwLock};

use proto::capability::{CapabilityGroup, namespace_remote_group};
use proto::identity::FieldPatch;
use proto::skill::RemoteSkillSpec;
use sdk::CancelToken;
use tokio::sync::{Mutex, mpsc};
use tracing::{info, warn};
use zeroize::Zeroizing;

use crate::body::rpc::{PendingSenseCall, PendingToolCall};
use crate::body::skills_sync::{build_dynamic_body_group, validate_transport_spec};
use crate::body::transport::frame::DecodedMediaFrame;
use crate::body::transport::stdio::{StdioLaunchSpec, StdioTransport};
use crate::body::transport::ws_client::ForwardWsTransport;
use crate::body::transport::{BodyConnectionHandle, BodyTransportEvent};
use crate::cerebellum::CerebellumRegistry;
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{
    BodyControlCommand, BodyControlMode, BodyHandshake, BodyPatchRequest, BodySpec,
    BodyTransportSpec, BodyUpsertRequest, EmbodiedBodyOfflineSignal, EmbodiedBodyOnlineSignal,
    EmbodiedError, EmbodiedRegistryAction, EmbodiedRegistryChangedSignal, EmbodiedRegistryEntity,
    Result, SIGNAL_SUFFIX_BODY_OFFLINE, SIGNAL_SUFFIX_BODY_ONLINE, SIGNAL_SUFFIX_REGISTRY_CHANGED,
    STATE_PREFIX_BODY, body_dynamic_group_name, validate_identifier,
};
use crate::host_port::{EmbodiedHostPort, emit_typed_signal};
use crate::vault::EmbodiedVault;

#[derive(Debug)]
pub(super) struct LiveBodySlot {
    pub(super) connection_id: u64,
    pub(super) handle: BodyConnectionHandle,
    pub(super) handshake: BodyHandshake,
}

#[derive(Debug, Clone)]
pub(super) struct MountedGroupEntry {
    pub(super) raw_group_name: String,
    pub(super) group: CapabilityGroup,
    pub(super) handshake: BodyHandshake,
    pub(super) grace_expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedBodySkills {
    pub(super) skills: Vec<RemoteSkillSpec>,
    pub(super) grace_expires_at_ms: Option<i64>,
}

/// Outcome returned by [`BodyRegistry::on_connected`] so the coordinator can clean up any
/// superseded connection and sync dynamic capabilities/skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConnectedSyncOutcome {
    /// Connection ID of the previous live connection that was replaced, if any.
    pub(crate) superseded_connection_id: Option<u64>,
    /// Whether dynamic capability groups changed and require `CapabilitiesSync`.
    pub(crate) caps_changed: bool,
    /// Whether mounted Body remote skills changed and require `SkillsSync`.
    pub(crate) skills_changed: bool,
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

/// Registry and dynamic capability manager for external Body Adapters.
pub(crate) struct BodyRegistry {
    pub(super) host: Arc<dyn EmbodiedHostPort>,
    vault: Arc<EmbodiedVault>,
    cerebellums: Arc<CerebellumRegistry>,
    runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
    transport_event_tx: mpsc::Sender<BodyTransportEvent>,
    lifecycle_cancel: CancelToken,
    specs: RwLock<BTreeMap<String, BodySpec>>,
    pub(super) live: RwLock<BTreeMap<String, LiveBodySlot>>,
    pub(super) mounted_groups: RwLock<BTreeMap<String, MountedGroupEntry>>,
    group_to_body: RwLock<BTreeMap<String, String>>,
    pub(super) media_frames: RwLock<BTreeMap<String, VecDeque<DecodedMediaFrame>>>,
    pub(super) pending_senses: Mutex<BTreeMap<String, PendingSenseCall>>,
    pub(super) pending_tools: Mutex<BTreeMap<String, PendingToolCall>>,
    connectors: Mutex<BTreeMap<String, SupervisedConnector>>,
    pub(super) cached_skills: Mutex<BTreeMap<String, CachedBodySkills>>,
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

    /// Returns `true` when `body_id` has a live active transport connection.
    #[must_use]
    pub(crate) fn is_online(&self, body_id: &str) -> bool {
        self.live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(body_id)
    }

    /// Returns `true` when `(body_id, connection_id)` matches the currently active live slot.
    #[must_use]
    pub(crate) fn is_current_connection(&self, body_id: &str, connection_id: u64) -> bool {
        self.live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .is_some_and(|slot| slot.connection_id == connection_id)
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

    /// Upserts a validated Body registry entry into `StateStore` and reconciles any managed
    /// `Stdio` / `ForwardWs` connector.
    pub(crate) async fn upsert(&self, req: BodyUpsertRequest) -> Result<BodySpec> {
        validate_identifier(&req.body_id, "body")?;
        validate_transport_spec(&req.transport)?;

        // Guard against dynamic capability group name collisions with another registered Body.
        let desired_group = body_dynamic_group_name(&req.body_id);
        {
            let specs = self
                .specs
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(other_id) = specs.keys().find(|other| {
                *other != &req.body_id && body_dynamic_group_name(other) == desired_group
            }) {
                return Err(EmbodiedError::Conflict(format!(
                    "body '{}' collides with existing body '{}' on dynamic capability group '{desired_group}'",
                    req.body_id, other_id
                )));
            }
        }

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
            default_cerebellum_id,
            cerebellum_disabled: req.cerebellum_disabled,
            force_require_safety_unlock: req.force_require_safety_unlock,
            hysteresis_override: req.hysteresis_override,
            max_rate_hz_override: req.max_rate_hz_override,
            created_at_ms: existing.as_ref().map_or(now_ms, |e| e.created_at_ms),
            updated_at_ms: now_ms,
        };

        let val = serde_json::to_value(&spec)
            .map_err(|err| EmbodiedError::Internal(format!("serialize BodySpec: {err}")))?;
        self.host
            .state_set(&format!("{STATE_PREFIX_BODY}{}", spec.id), val)
            .await?;
        self.specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(spec.id.clone(), spec.clone());

        self.reconcile_connector(&spec).await;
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
        Ok(spec)
    }

    /// Partially updates an existing Body registry entry while preserving omitted fields.
    pub(crate) async fn patch(&self, req: BodyPatchRequest) -> Result<BodySpec> {
        validate_identifier(&req.body_id, "body")?;
        let mut spec = self
            .get_spec(&req.body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{}'", req.body_id)))?;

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
        if transport_changed {
            self.reconcile_connector(&spec).await;
        }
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
        Ok(spec)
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

    /// Removes a Body completely: stops supervised connector, closes live socket, fails pending
    /// RPCs, revokes token, unregisters its dynamic `CapabilityGroup` & remote `Skill`s, and
    /// deletes `StateStore` row.
    pub(crate) async fn remove(&self, body_id: &str) -> Result<(bool, bool)> {
        validate_identifier(body_id, "body")?;
        let existed = self
            .specs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id)
            .is_some();

        self.stop_connector(body_id).await;
        let removed_slot = self
            .live
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id);
        if let Some(slot) = removed_slot {
            let _ = slot
                .handle
                .control(BodyControlCommand {
                    mode: BodyControlMode::SoftPause,
                    directive_revision: 0,
                    reason: "body removed by operator".to_owned(),
                })
                .await;
            slot.handle.close();
        }
        self.fail_pending_for_body(body_id).await;
        let _ = self.vault.revoke_body_token(body_id);
        self.media_frames
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id);
        self.clear_body_skills(body_id).await;
        let group_removed = self.unmount_dynamic_group(body_id);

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
                .control(BodyControlCommand {
                    mode: BodyControlMode::SoftPause,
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

    /// Synchronously installs a newly connected Body into `live`, closing any superseded handle
    /// and returning its `connection_id` so subsequent fast-path perceptions match immediately.
    pub(crate) fn install_live_connection(
        &self,
        body_id: &str,
        connection_id: u64,
        handshake: BodyHandshake,
        handle: BodyConnectionHandle,
    ) -> Option<u64> {
        let prev = self
            .live
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                body_id.to_owned(),
                LiveBodySlot {
                    connection_id,
                    handle,
                    handshake,
                },
            );
        if let Some(old) = prev
            && old.connection_id != connection_id
        {
            old.handle.close();
            Some(old.connection_id)
        } else {
            None
        }
    }

    /// Runs the async I/O tail of a Body connection (failing superseded RPCs, mounting dynamic
    /// capabilities & remote skills, and emitting `body.online`) off the global `event_rx` loop.
    pub(crate) async fn finish_connected_io(
        &self,
        body_id: &str,
        superseded_connection_id: Option<u64>,
        handshake: BodyHandshake,
    ) -> ConnectedSyncOutcome {
        let now_ms = self.host.now_ms();
        if let Some(old_id) = superseded_connection_id {
            self.fail_pending_for_connection(body_id, old_id).await;
        }

        // Update or mount dynamic per-Body CapabilityGroup (Option A), guarding against collisions.
        let caps_changed = if handshake.domain_tools.is_empty() {
            self.unmount_dynamic_group(body_id)
        } else {
            let raw_group_name = body_dynamic_group_name(body_id);
            let collision = {
                let map = self
                    .group_to_body
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.get(&raw_group_name)
                    .is_some_and(|existing| existing != body_id)
            };
            if collision {
                warn!(
                    body_id = %body_id,
                    group = %raw_group_name,
                    "refusing to mount colliding dynamic capability group owned by another Body"
                );
                false
            } else {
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
            }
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

        ConnectedSyncOutcome {
            superseded_connection_id,
            caps_changed,
            skills_changed,
        }
    }

    /// Synchronously removes `connection_id` from `live` if it is still the active connection.
    pub(crate) fn remove_live_connection(&self, body_id: &str, connection_id: u64) -> bool {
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
    }

    /// Runs the async I/O tail of a Body disconnect (failing pending RPCs, starting grace timers
    /// or unmounting groups/skills, and emitting `body.offline`). Returns `(caps_changed, skills_changed)`.
    pub(crate) async fn finish_disconnected_io(
        &self,
        body_id: &str,
        connection_id: u64,
        was_current: bool,
        reason: &str,
    ) -> (bool, bool) {
        // Always fail-fast any RPCs bound to the disconnected connection_id.
        self.fail_pending_for_connection(body_id, connection_id)
            .await;
        if !was_current {
            return (false, false);
        }

        let grace_secs = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .disconnect_grace_secs;
        let now_ms = self.host.now_ms();

        let (caps_changed, skills_changed) = if grace_secs == 0 {
            let caps = self.unmount_dynamic_group(body_id);
            let skills = self.clear_body_skills(body_id).await;
            (caps, skills)
        } else {
            let deadline = now_ms.saturating_add(
                i64::try_from(grace_secs.saturating_mul(1_000)).unwrap_or(i64::MAX),
            );
            {
                let mut groups = self
                    .mounted_groups
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = groups.get_mut(body_id) {
                    entry.grace_expires_at_ms = Some(deadline);
                }
            }
            self.mark_body_skills_grace(body_id, deadline).await;
            (false, false)
        };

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

        (caps_changed, skills_changed)
    }

    /// Sweeps any offline dynamic `CapabilityGroup`s and cached remote skills whose disconnect
    /// grace window has expired. Returns `(caps_changed, skills_changed)`.
    pub(crate) async fn sweep_expired_grace(&self) -> (bool, bool) {
        let now_ms = self.host.now_ms();
        let expired_groups: Vec<String> = {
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
        let mut caps_changed = false;
        for body_id in expired_groups {
            if self.unmount_dynamic_group(&body_id) {
                info!(body_id = %body_id, "disconnect grace window expired; unmounted dynamic CapabilityGroup");
                caps_changed = true;
            }
        }
        let skills_changed = self.sweep_expired_skill_grace(now_ms).await;
        (caps_changed, skills_changed)
    }

    /// Shuts down all managed `Stdio` / `ForwardWs` connectors, fails pending RPCs, and closes
    /// live connections cleanly.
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
        self.fail_all_pending().await;
    }

    fn unmount_dynamic_group(&self, body_id: &str) -> bool {
        let removed = self
            .mounted_groups
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(body_id);
        if let Some(entry) = removed {
            let mut map = self
                .group_to_body
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map
                .get(&entry.raw_group_name)
                .is_some_and(|id| id == body_id)
            {
                map.remove(&entry.raw_group_name);
            }
            true
        } else {
            false
        }
    }

    async fn reconcile_connector(&self, spec: &BodySpec) {
        self.stop_connector(&spec.id).await;
        match &spec.transport {
            BodyTransportSpec::ReverseWs => {}
            BodyTransportSpec::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                let transport = StdioTransport::spawn(
                    spec.id.clone(),
                    StdioLaunchSpec {
                        command: command.clone(),
                        args: args.clone(),
                        cwd: cwd.clone(),
                        env: env.clone(),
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
