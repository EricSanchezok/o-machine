// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transport-agnostic three-plane `Gateway` (`Data`, `Control`, `Extension`), constant-time
//! SHA-256 `TokenStore`, KERI identity authority, single-use `PairingStore`, and Control Plane RPC.

mod auth;
mod control;
mod data;
mod extension;
mod identity;
mod pairing;

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use proto::control::{
    ControlActionSpec, ControlNamespaceSummary, ControlServiceSpec, ControlServiceSummary,
};
use proto::event::BlobData;
use proto::permissions::{is_valid_control_action, is_valid_signal_name};
use proto::signal::{RuntimeChangeKind, Signal, SignalFilter, SignalSpec, SignalSummary};
use proto::wire::{ControlRequest, ControlResponse};
use proto::{BlobId, Bytes, ExtensionId, SourceId, SyscallScope};
use serde_json::json;

use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::CapabilityRegistry;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::gateway::auth::{TOKEN_STATE_PREFIX, TokenStore};
use crate::gateway::control::{
    ExtensionInferenceLimiter, SignalCausalTracker, SignalEmitLimiter, dispatch_control_op,
    is_public_readonly_control_op,
};
use crate::gateway::data::{ActiveForegroundTurn, DataPlaneState};
use crate::gateway::extension::ExtensionPlaneState;
use crate::gateway::identity::{IDENTITY_LOG_STATE_KEY, IDENTITY_PROFILE_STATE_KEY, LiveIdentity};
use crate::gateway::pairing::{PAIRING_STATE_PREFIX, PairingStore};
use crate::hook::HookRegistry;
use crate::oracle::{InferCaller, Oracle};
use crate::runtime::{
    LiveConfig, PriorityInbox, RuntimeConfigPatch, RuntimeConfigView, StaticSlot,
};
use crate::signal::{SignalBus, SignalSubscription};
use crate::skill::SkillRegistry;
use crate::store::{BlobMeta, BlobStore, BlobWriter, EventStore, SecretStore, StateStore};
use crate::telemetry::{RuntimeMetrics, Telemetry};

pub use auth::{AuthenticatedToken, BlobAccessGrant, TokenPolicy, TokenSummary};
pub use control::{
    ControlContext, ControlNamespace, MAX_CONTROL_NAMESPACE_LEN, is_valid_control_namespace,
};
pub use data::DataSession;
pub use extension::{ExtensionFrameAction, ExtensionSession};
pub use identity::IdentitySink;
pub use pairing::{DEFAULT_PAIRING_TTL, MAX_PAIRING_TTL, MIN_PAIRING_TTL, PairingPolicy};

pub(crate) use data::pending_channel_key;

/// Canonical `StateStore` key persisting runtime configuration & static slot overrides layered on
/// top of boot defaults across daemon restarts.
pub(crate) const RUNTIME_CONFIG_OVERRIDES_KEY: &str = "kernel:runtime:config_overrides";

pub(crate) struct GatewayInit {
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) secrets: Option<Arc<dyn SecretStore>>,
    pub(crate) oracle: Arc<dyn Oracle>,
    pub(crate) infer: InferCaller,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) hooks: Arc<HookRegistry>,
    pub(crate) signals: Arc<SignalBus>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) bots: Arc<BotPool>,
    pub(crate) foreground_inbox: Arc<PriorityInbox>,
    pub(crate) session_stream_capacity: usize,
    pub(crate) max_sync_batch: usize,
    pub(crate) live_config: Arc<LiveConfig>,
}

struct ControlNamespaceEntry {
    handler: Arc<dyn ControlNamespace>,
    owner_node: Option<(SourceId, u64)>,
    description: Option<String>,
    actions: Vec<ControlActionSpec>,
}

struct SignalSpecEntry {
    owner_node: Option<(SourceId, u64)>,
    description: String,
    payload_schema: Option<proto::Value>,
}

/// Pure-Rust transport-agnostic gateway routing Data, Control, and Extension planes.
pub struct Gateway {
    clock: Arc<dyn Clock>,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    secrets: Option<Arc<dyn SecretStore>>,
    oracle: Arc<dyn Oracle>,
    infer: InferCaller,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    capabilities: Arc<CapabilityRegistry>,
    hooks: Arc<HookRegistry>,
    signals: Arc<SignalBus>,
    skills: Arc<SkillRegistry>,
    bots: Arc<BotPool>,
    foreground_inbox: Arc<PriorityInbox>,
    tokens: TokenStore,
    pairings: PairingStore,
    identity: RwLock<Option<LiveIdentity>>,
    identity_sink: RwLock<Option<Arc<dyn IdentitySink>>>,
    control_namespaces: RwLock<HashMap<String, ControlNamespaceEntry>>,
    signal_specs: RwLock<HashMap<String, SignalSpecEntry>>,
    identity_op_lock: tokio::sync::Mutex<()>,
    config_op_lock: tokio::sync::Mutex<()>,
    data_plane: RwLock<DataPlaneState>,
    extension_plane: RwLock<ExtensionPlaneState>,
    inference_limiter: ExtensionInferenceLimiter,
    signal_causal: SignalCausalTracker,
    signal_emit_limiter: SignalEmitLimiter,
    active_foreground_abort: Arc<Mutex<Option<ActiveForegroundTurn>>>,
    session_stream_capacity: usize,
    max_sync_batch: usize,
    live_config: Arc<LiveConfig>,
    next_session_id: AtomicU64,
    next_foreground_seq: AtomicU64,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("machine_id", &self.machine_id())
            .field("active_sources", &self.active_sources().len())
            .field("session_stream_capacity", &self.session_stream_capacity)
            .field("max_sync_batch", &self.max_sync_batch)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    /// `StateStore` key prefix storing persisted bearer token digests (`kernel:auth:token:<id>`).
    pub const TOKEN_STATE_PREFIX: &'static str = TOKEN_STATE_PREFIX;
    /// `StateStore` key prefix storing hashed pending pairing tickets (`kernel:auth:pair:<id>`).
    pub const PAIRING_STATE_PREFIX: &'static str = PAIRING_STATE_PREFIX;
    /// `StateStore` key storing the machine's verifiable [`proto::identity::IdentityLog`].
    pub const IDENTITY_LOG_STATE_KEY: &'static str = IDENTITY_LOG_STATE_KEY;
    /// `StateStore` key storing the machine's [`proto::identity::SignedIdentityProfile`].
    pub const IDENTITY_PROFILE_STATE_KEY: &'static str = IDENTITY_PROFILE_STATE_KEY;

    pub(crate) fn new(init: GatewayInit) -> Self {
        Self {
            clock: init.clock,
            events: init.events,
            state: init.state,
            blobs: init.blobs,
            secrets: init.secrets,
            oracle: init.oracle,
            infer: init.infer,
            telemetry: init.telemetry,
            metrics: init.metrics,
            capabilities: init.capabilities,
            hooks: init.hooks,
            signals: init.signals,
            skills: init.skills,
            bots: init.bots,
            foreground_inbox: init.foreground_inbox,
            tokens: TokenStore::new(),
            pairings: PairingStore::new(),
            identity: RwLock::new(None),
            identity_sink: RwLock::new(None),
            control_namespaces: RwLock::new(HashMap::new()),
            signal_specs: RwLock::new(HashMap::new()),
            identity_op_lock: tokio::sync::Mutex::new(()),
            config_op_lock: tokio::sync::Mutex::new(()),
            data_plane: RwLock::new(DataPlaneState::default()),
            extension_plane: RwLock::new(ExtensionPlaneState::default()),
            inference_limiter: ExtensionInferenceLimiter::default(),
            signal_causal: SignalCausalTracker::default(),
            signal_emit_limiter: SignalEmitLimiter::default(),
            active_foreground_abort: Arc::new(Mutex::new(None)),
            session_stream_capacity: init.session_stream_capacity.max(1),
            max_sync_batch: init.max_sync_batch.max(1),
            live_config: init.live_config,
            next_session_id: AtomicU64::new(1),
            next_foreground_seq: AtomicU64::new(1),
        }
    }

    /// Reloads persisted bearer tokens, active pairing tickets, runtime config & static slot
    /// overrides, and crash-interrupted `Channel` inputs.
    pub(crate) async fn reload_and_recover(&self) -> Result<usize> {
        let token_count = self
            .tokens
            .reload_from_state(self.state.as_ref(), self.clock.now_ms())
            .await?;
        let _ = self
            .pairings
            .reload_from_state(self.state.as_ref(), self.clock.now_ms())
            .await?;
        if let Some(overrides) = self
            .state
            .get_typed::<RuntimeConfigPatch>(RUNTIME_CONFIG_OVERRIDES_KEY)
            .await?
        {
            let _ = self.live_config.apply_patch(&overrides)?;
        }
        let _ = self.skills.reload_from_state().await?;
        self.recover_pending_channel_inputs().await?;
        Ok(token_count)
    }

    /// Validates, durably persists into `StateStore`, and applies a partial [`RuntimeConfigPatch`]
    /// atomically under serialized config ordering.
    pub async fn apply_runtime_config_patch(
        &self,
        patch: RuntimeConfigPatch,
    ) -> Result<RuntimeConfigView> {
        let _guard = self.config_op_lock.lock().await;
        self.live_config.validate_patch(&patch)?;
        let roster_changed = patch.bot_roster_size.is_some();
        let slots_changed = patch.static_slots.is_some();

        let mut merged = self
            .state
            .get_typed::<RuntimeConfigPatch>(RUNTIME_CONFIG_OVERRIDES_KEY)
            .await?
            .unwrap_or_default();
        merged.merge_from(&patch);
        self.state
            .set_typed(RUNTIME_CONFIG_OVERRIDES_KEY, &merged)
            .await?;
        let view = self.live_config.apply_patch(&patch)?;
        if roster_changed && let Err(err) = self.bots.refresh_roster().await {
            tracing::warn!(error = %err, "failed to refresh bot roster after bot_roster_size patch");
        }
        self.notify_runtime_changed(RuntimeChangeKind::Config);
        if slots_changed {
            self.notify_runtime_changed(RuntimeChangeKind::Slots);
        }
        Ok(view)
    }

    /// Durably upserts a single `Zone 0C` / `Zone B0D` [`StaticSlot`] by `slot_id`.
    pub async fn put_static_slot(&self, slot: StaticSlot) -> Result<usize> {
        let id = slot.slot_id.trim();
        if id.is_empty() {
            return Err(KernelError::InvalidArgument(
                "static slot 'slot_id' must not be empty".to_owned(),
            ));
        }
        let clean = StaticSlot::new(id, slot.content).with_exposure(slot.exposure);
        let _guard = self.config_op_lock.lock().await;
        let mut by_id: std::collections::BTreeMap<String, StaticSlot> = self
            .live_config
            .snapshot()
            .static_slots
            .iter()
            .cloned()
            .map(|s| (s.slot_id.clone(), s))
            .collect();
        by_id.insert(clean.slot_id.clone(), clean);
        let next_slots: Vec<StaticSlot> = by_id.into_values().collect();
        let count = next_slots.len();
        self.persist_and_replace_slots_locked(next_slots).await?;
        Ok(count)
    }

    /// Durably removes a [`StaticSlot`] by `slot_id`, returning `true` if one existed.
    pub async fn delete_static_slot(&self, slot_id: &str) -> Result<bool> {
        let target = slot_id.trim();
        if target.is_empty() {
            return Ok(false);
        }
        let _guard = self.config_op_lock.lock().await;
        let current = self.live_config.snapshot();
        let remaining: Vec<StaticSlot> = current
            .static_slots
            .iter()
            .filter(|s| s.slot_id != target)
            .cloned()
            .collect();
        if remaining.len() == current.static_slots.len() {
            return Ok(false);
        }
        self.persist_and_replace_slots_locked(remaining).await?;
        Ok(true)
    }

    /// Durably removes every [`StaticSlot`] whose `slot_id` starts with `prefix`, returning the count removed.
    pub async fn delete_static_slots_with_prefix(&self, prefix: &str) -> Result<usize> {
        let target = prefix.trim();
        if target.is_empty() {
            return Ok(0);
        }
        let _guard = self.config_op_lock.lock().await;
        let current = self.live_config.snapshot();
        let remaining: Vec<StaticSlot> = current
            .static_slots
            .iter()
            .filter(|s| !s.slot_id.starts_with(target))
            .cloned()
            .collect();
        let removed = current.static_slots.len().saturating_sub(remaining.len());
        if removed == 0 {
            return Ok(0);
        }
        self.persist_and_replace_slots_locked(remaining).await?;
        Ok(removed)
    }

    /// Durably replaces the entire sorted `static_slots` list.
    pub async fn replace_static_slots(&self, slots: Vec<StaticSlot>) -> Result<()> {
        let _guard = self.config_op_lock.lock().await;
        let preview_patch = RuntimeConfigPatch {
            static_slots: Some(slots.clone()),
            ..RuntimeConfigPatch::default()
        };
        self.live_config.validate_patch(&preview_patch)?;
        self.persist_and_replace_slots_locked(slots).await
    }

    async fn persist_and_replace_slots_locked(&self, slots: Vec<StaticSlot>) -> Result<()> {
        let mut merged = self
            .state
            .get_typed::<RuntimeConfigPatch>(RUNTIME_CONFIG_OVERRIDES_KEY)
            .await?
            .unwrap_or_default();
        merged.static_slots = Some(slots.clone());
        self.state
            .set_typed(RUNTIME_CONFIG_OVERRIDES_KEY, &merged)
            .await?;
        self.live_config.replace_static_slots(slots)?;
        self.notify_runtime_changed(RuntimeChangeKind::Slots);
        Ok(())
    }

    /// Authorizes an already-authenticated bearer token for Blob Plane access, returning an
    /// unforgeable [`BlobAccessGrant`] suitable for `O(1)` per-chunk revocation/expiry checks.
    pub fn authorize_blob(&self, auth: &AuthenticatedToken) -> Result<BlobAccessGrant> {
        if auth.policy.planes.is_empty() {
            return Err(KernelError::Unauthorized(
                "token has no plane permissions for blob access".to_owned(),
            ));
        }
        if let Some(perms) = &auth.policy.extension
            && !perms.allows_syscall(SyscallScope::Storage)
        {
            return Err(KernelError::Unauthorized(format!(
                "extension '{}' lacks 'storage' syscall permission for blob access",
                perms.extension_id
            )));
        }
        Ok(BlobAccessGrant::new(auth.revoked.clone(), auth.expires_at))
    }

    fn require_blob_grant(&self, token: &str) -> Result<BlobAccessGrant> {
        let auth = self.authenticate_with_revocation(token)?;
        self.authorize_blob(&auth)
    }

    fn ensure_blob_grant_active(&self, grant: &BlobAccessGrant) -> Result<()> {
        if grant.is_active(self.clock.now_ms()) {
            Ok(())
        } else {
            Err(KernelError::Unauthorized(
                "bearer token has been revoked or expired".to_owned(),
            ))
        }
    }

    /// Verifies in `O(1)` that a pre-authorized [`BlobAccessGrant`] has not been revoked or expired.
    pub fn check_blob_grant_active(&self, grant: &BlobAccessGrant) -> Result<()> {
        self.ensure_blob_grant_active(grant)
    }

    /// Opens an incremental streaming blob upload writer over the Control Plane, enforcing
    /// authentication and `SyscallScope::Storage` before allocating staging storage.
    pub async fn begin_upload_blob(
        &self,
        token: &str,
        mime: String,
        name: Option<String>,
        max_bytes: u64,
    ) -> Result<Box<dyn BlobWriter>> {
        let grant = self.require_blob_grant(token)?;
        self.begin_upload_blob_granted(&grant, mime, name, max_bytes)
            .await
    }

    /// Opens an incremental streaming blob upload writer using a pre-verified [`BlobAccessGrant`].
    pub async fn begin_upload_blob_granted(
        &self,
        grant: &BlobAccessGrant,
        mime: String,
        name: Option<String>,
        max_bytes: u64,
    ) -> Result<Box<dyn BlobWriter>> {
        self.ensure_blob_grant_active(grant)?;
        self.blobs.begin_put(mime, name, max_bytes).await
    }

    /// Uploads a raw binary asset over the Control Plane into [`BlobStore`] (ephemeral until pinned).
    pub async fn upload_blob(&self, token: &str, data: BlobData) -> Result<BlobId> {
        let grant = self.require_blob_grant(token)?;
        self.upload_blob_granted(&grant, data).await
    }

    /// Uploads a raw binary asset using a pre-verified [`BlobAccessGrant`].
    pub async fn upload_blob_granted(
        &self,
        grant: &BlobAccessGrant,
        data: BlobData,
    ) -> Result<BlobId> {
        self.ensure_blob_grant_active(grant)?;
        self.blobs.put(data).await
    }

    /// Inspects binary asset metadata over the Control Plane without loading payload bytes into RAM.
    pub async fn head_blob(&self, token: &str, id: &BlobId) -> Result<BlobMeta> {
        let grant = self.require_blob_grant(token)?;
        self.head_blob_granted(&grant, id).await
    }

    /// Inspects binary asset metadata using a pre-verified [`BlobAccessGrant`].
    pub async fn head_blob_granted(
        &self,
        grant: &BlobAccessGrant,
        id: &BlobId,
    ) -> Result<BlobMeta> {
        self.ensure_blob_grant_active(grant)?;
        self.blobs.head(id).await
    }

    /// Downloads a binary asset over the Control Plane by [`BlobId`].
    pub async fn download_blob(&self, token: &str, id: &BlobId) -> Result<BlobData> {
        let grant = self.require_blob_grant(token)?;
        self.ensure_blob_grant_active(&grant)?;
        self.blobs.get(id).await
    }

    /// Reads up to `limit` bytes starting at `offset` over the Control Plane without loading the full blob into RAM.
    pub async fn download_blob_range(
        &self,
        token: &str,
        id: &BlobId,
        offset: u64,
        limit: usize,
    ) -> Result<Bytes> {
        let grant = self.require_blob_grant(token)?;
        self.download_blob_range_granted(&grant, id, offset, limit)
            .await
    }

    /// Reads up to `limit` bytes starting at `offset` using a pre-verified [`BlobAccessGrant`],
    /// checking revocation and expiry in `O(1)` without re-hashing the bearer token per chunk.
    pub async fn download_blob_range_granted(
        &self,
        grant: &BlobAccessGrant,
        id: &BlobId,
        offset: u64,
        limit: usize,
    ) -> Result<Bytes> {
        self.ensure_blob_grant_active(grant)?;
        self.blobs.get_range(id, offset, limit).await
    }

    /// Registers an extension [`ControlNamespace`] under `<namespace>.*` (rejecting invalid,
    /// reserved built-in, or already-registered namespaces).
    pub fn register_control_namespace(
        &self,
        namespace: impl Into<String>,
        handler: Arc<dyn ControlNamespace>,
    ) -> Result<()> {
        self.insert_control_namespace(ControlServiceSpec::new(namespace), handler, None, false)
    }

    /// Registers an extension [`ControlNamespace`] with declarative description and action metadata.
    pub fn register_control_service(
        &self,
        spec: ControlServiceSpec,
        handler: Arc<dyn ControlNamespace>,
    ) -> Result<()> {
        self.insert_control_namespace(spec, handler, None, false)
    }

    /// Registers a trusted host-owned [`ControlNamespace`] (such as `"ext"` for `oms ExtensionHost`),
    /// permitting reserved host namespaces while keeping them unreachable to extension registration.
    pub fn register_host_control_namespace(
        &self,
        namespace: impl Into<String>,
        handler: Arc<dyn ControlNamespace>,
    ) -> Result<()> {
        self.insert_control_namespace(ControlServiceSpec::new(namespace), handler, None, true)
    }

    /// Registers a trusted host-owned [`ControlNamespace`] with declarative metadata for `control.list`.
    pub fn register_host_control_service(
        &self,
        spec: ControlServiceSpec,
        handler: Arc<dyn ControlNamespace>,
    ) -> Result<()> {
        self.insert_control_namespace(spec, handler, None, true)
    }

    fn insert_control_namespace(
        &self,
        spec: ControlServiceSpec,
        handler: Arc<dyn ControlNamespace>,
        owner_node: Option<(SourceId, u64)>,
        allow_reserved: bool,
    ) -> Result<()> {
        let namespace = spec.namespace;
        let valid = if allow_reserved {
            !namespace.is_empty()
                && namespace.len() <= MAX_CONTROL_NAMESPACE_LEN
                && namespace
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        } else {
            is_valid_control_namespace(&namespace)
        };
        if !valid {
            return Err(KernelError::InvalidArgument(format!(
                "invalid or reserved control namespace '{namespace}'"
            )));
        }
        validate_control_actions(&namespace, &spec.actions)?;
        {
            let mut map = self
                .control_namespaces
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.contains_key(&namespace) {
                return Err(KernelError::InvalidArgument(format!(
                    "control namespace '{namespace}' is already registered"
                )));
            }
            map.insert(
                namespace,
                ControlNamespaceEntry {
                    handler,
                    owner_node,
                    description: normalize_opt_desc(spec.description),
                    actions: spec.actions,
                },
            );
        }
        self.notify_runtime_changed(RuntimeChangeKind::ControlNamespaces);
        Ok(())
    }

    /// Unregisters a previously mounted extension [`ControlNamespace`], returning `true` if present.
    pub fn unregister_control_namespace(&self, namespace: &str) -> bool {
        let removed = self
            .control_namespaces
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(namespace)
            .is_some();
        if removed {
            self.notify_runtime_changed(RuntimeChangeKind::ControlNamespaces);
        }
        removed
    }

    /// Lists all currently online Control Plane namespaces sorted deterministically by name.
    #[must_use]
    pub fn list_control_namespaces(&self) -> Vec<ControlNamespaceSummary> {
        let mut out: Vec<ControlNamespaceSummary> = self
            .control_namespaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(namespace, entry)| ControlNamespaceSummary {
                namespace: namespace.clone(),
                owner: entry.owner_node.as_ref().map(|(src, _)| src.clone()),
                description: entry.description.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.namespace.cmp(&b.namespace));
        out
    }

    /// Lists all online Control Plane services with declared actions and JSON Schemas (`"control.list"`).
    #[must_use]
    pub fn list_control_services(&self) -> Vec<ControlServiceSummary> {
        let mut out: Vec<ControlServiceSummary> = self
            .control_namespaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(namespace, entry)| ControlServiceSummary {
                namespace: namespace.clone(),
                owner: entry.owner_node.as_ref().map(|(src, _)| src.clone()),
                description: entry.description.clone(),
                actions: entry.actions.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.namespace.cmp(&b.namespace));
        out
    }

    /// Lists all online declared custom signal specs (`"signal.list"`), sorted by signal name.
    #[must_use]
    pub fn list_signal_specs(&self) -> Vec<SignalSummary> {
        let mut out: Vec<SignalSummary> = self
            .signal_specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(name, entry)| SignalSummary {
                name: name.clone(),
                owner: entry.owner_node.as_ref().map(|(src, _)| src.clone()),
                description: entry.description.clone(),
                payload_schema: entry.payload_schema.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Opens a non-exclusive Control Plane signal stream (`WS /v1/signal`).
    ///
    /// Requires an operator or paired-device token with `planes.control == true` and rejects
    /// extension tokens (extensions continue using least-privilege `WS /v1/extension`).
    pub fn open_signal_stream(
        &self,
        token: &str,
        filter: SignalFilter,
    ) -> Result<(SignalSubscription, CancelToken, SourceId)> {
        let auth = self
            .tokens
            .authenticate_with_revocation(token, self.clock.now_ms())?;
        if !auth.policy.planes.control || auth.policy.extension.is_some() {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks control signal stream permission",
                auth.policy.source_id
            )));
        }
        filter.validate().map_err(KernelError::InvalidArgument)?;
        let actor = auth.policy.to_actor();
        Ok((
            self.signals.subscribe_for(filter, Some(actor)),
            auth.revoked,
            auth.policy.source_id,
        ))
    }

    /// Replaces the [`SignalFilter`] on an already-authenticated Control Plane signal stream.
    pub fn resubscribe_signals(
        &self,
        source_id: &SourceId,
        filter: SignalFilter,
    ) -> Result<SignalSubscription> {
        filter.validate().map_err(KernelError::InvalidArgument)?;
        Ok(self.signals.subscribe_for(
            filter,
            Some(proto::Actor::Control {
                source_id: source_id.clone(),
            }),
        ))
    }

    pub(super) fn notify_runtime_changed(&self, kind: RuntimeChangeKind) {
        self.signals
            .publish_fact_with(|| Signal::RuntimeChanged { kind });
    }

    pub(super) fn validate_remote_signal_specs(
        &self,
        source_id: &SourceId,
        specs: &[SignalSpec],
    ) -> Result<()> {
        let mut seen = std::collections::HashSet::with_capacity(specs.len());
        let map = self
            .signal_specs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for spec in specs {
            if !is_valid_signal_name(&spec.name) {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid or reserved signal name '{}' in registration",
                    spec.name
                )));
            }
            if !seen.insert(spec.name.as_str()) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate signal spec '{}' in registration",
                    spec.name
                )));
            }
            if let Some(existing) = map.get(&spec.name) {
                let owned_by_same =
                    matches!(&existing.owner_node, Some((owner, _)) if owner == source_id);
                if !owned_by_same {
                    return Err(KernelError::InvalidArgument(format!(
                        "signal '{}' is already declared by another provider",
                        spec.name
                    )));
                }
            }
        }
        Ok(())
    }

    pub(super) fn replace_remote_signal_specs(
        &self,
        source_id: &SourceId,
        epoch: u64,
        specs: Vec<SignalSpec>,
    ) {
        let changed = {
            let mut map = self
                .signal_specs
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let had_existing = map
                .values()
                .any(|entry| matches!(&entry.owner_node, Some((owner, _)) if owner == source_id));
            let has_new = !specs.is_empty();
            map.retain(
                |_, entry| !matches!(&entry.owner_node, Some((owner, _)) if owner == source_id),
            );
            for spec in specs {
                map.insert(
                    spec.name,
                    SignalSpecEntry {
                        owner_node: Some((source_id.clone(), epoch)),
                        description: spec.description.trim().to_owned(),
                        payload_schema: spec.payload_schema,
                    },
                );
            }
            had_existing || has_new
        };
        if changed {
            self.notify_runtime_changed(RuntimeChangeKind::Signals);
        }
    }

    pub(super) fn unregister_remote_signal_specs(&self, source_id: &SourceId, epoch: u64) -> usize {
        let removed = {
            let mut map = self
                .signal_specs
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = map.len();
            map.retain(|_, entry| {
                !matches!(
                    &entry.owner_node,
                    Some((owner, ep)) if owner == source_id && *ep == epoch
                )
            });
            before.saturating_sub(map.len())
        };
        if removed > 0 {
            self.notify_runtime_changed(RuntimeChangeKind::Signals);
        }
        removed
    }

    /// Atomically removes every remote [`ControlNamespace`] owned by `(source_id, epoch)`.
    pub(super) fn unregister_remote_control_namespaces(
        &self,
        source_id: &SourceId,
        epoch: u64,
    ) -> usize {
        let removed = {
            let mut map = self
                .control_namespaces
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = map.len();
            map.retain(|_, entry| {
                !matches!(
                    &entry.owner_node,
                    Some((owner, ep)) if owner == source_id && *ep == epoch
                )
            });
            before.saturating_sub(map.len())
        };
        if removed > 0 {
            self.notify_runtime_changed(RuntimeChangeKind::ControlNamespaces);
        }
        removed
    }

    pub(super) fn validate_remote_control_services(
        &self,
        source_id: &SourceId,
        services: &[ControlServiceSpec],
    ) -> Result<()> {
        let mut seen = std::collections::HashSet::with_capacity(services.len());
        let map = self
            .control_namespaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for svc in services {
            let ns = svc.namespace.as_str();
            if !is_valid_control_namespace(ns) {
                return Err(KernelError::InvalidArgument(format!(
                    "invalid or reserved control namespace '{ns}'"
                )));
            }
            if !seen.insert(ns) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate control namespace '{ns}' in registration"
                )));
            }
            validate_control_actions(ns, &svc.actions)?;
            if let Some(existing) = map.get(ns) {
                let owned_by_same =
                    matches!(&existing.owner_node, Some((owner, _)) if owner == source_id);
                if !owned_by_same {
                    return Err(KernelError::InvalidArgument(format!(
                        "control namespace '{ns}' is already registered by another provider"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(super) fn replace_remote_control_namespaces(
        &self,
        source_id: &SourceId,
        epoch: u64,
        entries: Vec<(ControlServiceSpec, Arc<dyn ControlNamespace>)>,
    ) -> Result<()> {
        let changed = {
            let mut map = self
                .control_namespaces
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (spec, _) in &entries {
                let ns = spec.namespace.as_str();
                if !is_valid_control_namespace(ns) {
                    return Err(KernelError::InvalidArgument(format!(
                        "invalid or reserved control namespace '{ns}'"
                    )));
                }
                validate_control_actions(ns, &spec.actions)?;
                if let Some(existing) = map.get(ns) {
                    let owned_by_same =
                        matches!(&existing.owner_node, Some((owner, _)) if owner == source_id);
                    if !owned_by_same {
                        return Err(KernelError::InvalidArgument(format!(
                            "control namespace '{ns}' is already registered by another provider"
                        )));
                    }
                }
            }
            let had_existing = map
                .values()
                .any(|entry| matches!(&entry.owner_node, Some((owner, _)) if owner == source_id));
            let has_new = !entries.is_empty();
            map.retain(
                |_, entry| !matches!(&entry.owner_node, Some((owner, _)) if owner == source_id),
            );
            for (spec, handler) in entries {
                map.insert(
                    spec.namespace,
                    ControlNamespaceEntry {
                        handler,
                        owner_node: Some((source_id.clone(), epoch)),
                        description: normalize_opt_desc(spec.description),
                        actions: spec.actions,
                    },
                );
            }
            had_existing || has_new
        };
        if changed {
            self.notify_runtime_changed(RuntimeChangeKind::ControlNamespaces);
        }
        Ok(())
    }

    pub(super) fn resolve_control_namespace_entry(
        &self,
        namespace: &str,
    ) -> Option<(Arc<dyn ControlNamespace>, Option<SourceId>)> {
        self.control_namespaces
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(namespace)
            .map(|entry| {
                (
                    Arc::clone(&entry.handler),
                    entry.owner_node.as_ref().map(|(src, _)| src.clone()),
                )
            })
    }

    /// Clears in-memory `inference.generate` rate/budget tracking state for an uninstalled extension.
    pub fn clear_extension_inference_state(&self, id: &ExtensionId) {
        self.inference_limiter.clear_extension(id);
    }

    /// Executes an authenticated Control Plane structured RPC request, propagating `cancel` and
    /// bearer-token / extension-session revocation into long-running handlers such as `inference.generate`.
    pub async fn handle_control(
        &self,
        token: &str,
        req: ControlRequest,
        cancel: &CancelToken,
    ) -> ControlResponse {
        let caller = match self.require_control_permission_with_revocation(token, &req.op) {
            Ok(auth) => auth,
            Err(err) => {
                return ControlResponse {
                    ok: false,
                    payload: json!({
                        "code": err.code(),
                        "retryable": err.is_retryable(),
                        "error": err.to_string(),
                    }),
                };
            }
        };

        match dispatch_control_op(
            self,
            &caller,
            cancel,
            &req.op,
            req.payload,
            req.parent_call_id.as_deref(),
        )
        .await
        {
            Ok(payload) => ControlResponse { ok: true, payload },
            Err(err) => ControlResponse {
                ok: false,
                payload: json!({
                    "code": err.code(),
                    "retryable": err.is_retryable(),
                    "error": err.to_string(),
                }),
            },
        }
    }

    fn require_control_permission_with_revocation(
        &self,
        token: &str,
        op: &str,
    ) -> Result<AuthenticatedToken> {
        let auth = self
            .tokens
            .authenticate_with_revocation(token, self.clock.now_ms())?;
        if auth.policy.planes.control {
            return Ok(auth);
        }
        if auth.policy.planes.extension && is_public_readonly_control_op(op) {
            return Ok(auth);
        }
        Err(KernelError::Unauthorized(format!(
            "token for '{}' lacks control-plane permission for '{op}'",
            auth.policy.source_id
        )))
    }
}

fn normalize_opt_desc(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn validate_control_actions(namespace: &str, actions: &[ControlActionSpec]) -> Result<()> {
    let mut seen = std::collections::HashSet::with_capacity(actions.len());
    for action in actions {
        if !is_valid_control_action(&action.name) {
            return Err(KernelError::InvalidArgument(format!(
                "invalid control action '{}' in service '{namespace}'",
                action.name
            )));
        }
        if !seen.insert(action.name.as_str()) {
            return Err(KernelError::InvalidArgument(format!(
                "duplicate control action '{}' in service '{namespace}'",
                action.name
            )));
        }
    }
    Ok(())
}
