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
mod signal;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock, Weak};

use proto::control::{
    ControlActionSpec, ControlListScope, ControlServiceSpec, ControlServiceSummary,
    MAX_CONTROL_ACTIONS_PER_SERVICE, MAX_CONTROL_DESCRIPTION_BYTES, MAX_CONTROL_SCHEMA_BYTES,
    MAX_CONTROL_SERVICES_PER_EXTENSION,
};
use proto::event::{BlobData, Part};
use proto::permissions::is_valid_control_action;
use proto::signal::{RuntimeChangeKind, Signal};
use proto::wire::{ControlRequest, ControlResponse};
use proto::{
    AgentExposure, BlobId, Bytes, ExtensionId, InterfaceContract, PresentationFormats, SourceId,
    SyscallScope,
};
use serde_json::json;

use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::CapabilityRegistry;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::foreground::ForegroundCompactor;
use crate::gateway::auth::{TOKEN_STATE_PREFIX, TokenStore};
use crate::gateway::control::{
    ExtensionInferenceLimiter, SignalCausalTracker, SignalEmitLimiter, dispatch_control_op,
    json_serialized_len_bounded,
};
use crate::gateway::data::{ActiveForegroundTurn, DataPlaneState};
use crate::gateway::extension::ExtensionPlaneState;
use crate::gateway::identity::{IDENTITY_LOG_STATE_KEY, IDENTITY_PROFILE_STATE_KEY, LiveIdentity};
use crate::gateway::pairing::{PAIRING_STATE_PREFIX, PairingStore};
use crate::gateway::signal::SignalCatalog;
use crate::hook::HookRegistry;
use crate::identity::SigningKeySecret;
use crate::oracle::{InferCaller, Oracle};
use crate::runtime::{
    LiveConfig, PriorityInbox, RuntimeConfigPatch, RuntimeConfigView, StaticSlot,
};
use crate::signal::SignalBus;
use crate::skill::SkillRegistry;
use crate::store::{BlobMeta, BlobStore, BlobWriter, EventStore, SecretStore, StateStore};
use crate::telemetry::{RuntimeMetrics, Telemetry};

pub use auth::{AuthenticatedToken, BlobAccessGrant, TokenPolicy, TokenSummary};
pub use control::{
    ControlContext, ControlNamespace, MAX_CONTROL_NAMESPACE_LEN, is_valid_control_namespace,
};
pub use data::DataSession;
pub use extension::{ExtensionFrameAction, ExtensionSession, ExtensionSupervisor};
pub use identity::IdentitySink;
pub use pairing::{DEFAULT_PAIRING_TTL, MAX_PAIRING_TTL, MIN_PAIRING_TTL, PairingPolicy};
pub use signal::SignalSession;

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
    pub(crate) foreground_tape_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) foreground_compactor: Arc<ForegroundCompactor>,
    pub(crate) session_stream_capacity: usize,
    pub(crate) max_sync_batch: usize,
    pub(crate) live_config: Arc<LiveConfig>,
}

struct ControlServiceEntry {
    handler: Arc<dyn ControlNamespace>,
    owner_node: Option<(SourceId, u64)>,
    is_host: bool,
    interface: Option<InterfaceContract>,
    description: Option<String>,
    actions: Vec<ControlActionSpec>,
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
    foreground_tape_lock: Arc<tokio::sync::Mutex<()>>,
    foreground_compactor: Arc<ForegroundCompactor>,
    tokens: TokenStore,
    pairings: PairingStore,
    identity: RwLock<Option<LiveIdentity>>,
    fallback_ticket_key: SigningKeySecret,
    identity_sink: RwLock<Option<Arc<dyn IdentitySink>>>,
    control_services: RwLock<HashMap<String, ControlServiceEntry>>,
    signal_catalog: SignalCatalog,
    identity_op_lock: tokio::sync::Mutex<()>,
    config_op_lock: tokio::sync::Mutex<()>,
    data_plane: RwLock<DataPlaneState>,
    input_key_locks: [tokio::sync::Mutex<()>; 64],
    input_key_hasher: std::hash::RandomState,
    extension_plane: RwLock<ExtensionPlaneState>,
    extension_supervisor: RwLock<Option<Weak<dyn ExtensionSupervisor>>>,
    inference_limiter: ExtensionInferenceLimiter,
    signal_causal: SignalCausalTracker,
    signal_emit_limiter: SignalEmitLimiter,
    active_foreground_turns: Arc<Mutex<BTreeMap<u64, ActiveForegroundTurn>>>,
    session_stream_capacity: usize,
    max_sync_batch: usize,
    live_config: Arc<LiveConfig>,
    next_session_id: AtomicU64,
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
            foreground_tape_lock: init.foreground_tape_lock,
            foreground_compactor: init.foreground_compactor,
            tokens: TokenStore::new(),
            pairings: PairingStore::new(),
            identity: RwLock::new(None),
            fallback_ticket_key: SigningKeySecret::generate(),
            identity_sink: RwLock::new(None),
            control_services: RwLock::new(HashMap::new()),
            signal_catalog: SignalCatalog::default(),
            identity_op_lock: tokio::sync::Mutex::new(()),
            config_op_lock: tokio::sync::Mutex::new(()),
            data_plane: RwLock::new(DataPlaneState::default()),
            input_key_locks: std::array::from_fn(|_| tokio::sync::Mutex::new(())),
            input_key_hasher: std::hash::RandomState::new(),
            extension_plane: RwLock::new(ExtensionPlaneState::default()),
            extension_supervisor: RwLock::new(None),
            inference_limiter: ExtensionInferenceLimiter::default(),
            signal_causal: SignalCausalTracker::default(),
            signal_emit_limiter: SignalEmitLimiter::default(),
            active_foreground_turns: Arc::new(Mutex::new(BTreeMap::new())),
            session_stream_capacity: init.session_stream_capacity.max(1),
            max_sync_batch: init.max_sync_batch.max(1),
            live_config: init.live_config,
            next_session_id: AtomicU64::new(1),
        }
    }

    /// Reloads persisted bearer tokens, active pairing tickets, runtime config & static slot
    /// overrides, and crash-interrupted `Channel` inputs.
    pub(crate) async fn reload_and_recover(&self) -> Result<usize> {
        let (token_count, expired_ext_ids) = self
            .tokens
            .reload_from_state(self.state.as_ref(), self.clock.now_ms())
            .await?;
        let _ = self.reload_extension_peers(&expired_ext_ids).await?;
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
        let before = self.live_config.snapshot();
        let preview = self.live_config.validate_patch(&patch)?;
        for &slot in proto::ModelSlot::ALL {
            let prev = before.resolve_slot(slot);
            let next = preview.resolve_slot(slot);
            let explicitly_patched = match slot {
                proto::ModelSlot::Default => {
                    patch.default_model.is_some() || !patch.default_reasoning_effort.is_unchanged()
                }
                proto::ModelSlot::Bot => {
                    !patch.bot_model.is_unchanged() || !patch.bot_reasoning_effort.is_unchanged()
                }
                proto::ModelSlot::Utility => {
                    !patch.utility_model.is_unchanged()
                        || !patch.utility_reasoning_effort.is_unchanged()
                }
                proto::ModelSlot::Arbiter => {
                    !patch.arbiter_model.is_unchanged()
                        || !patch.arbiter_reasoning_effort.is_unchanged()
                }
            };
            if explicitly_patched || prev != next {
                crate::oracle::validate_model_and_effort(self.oracle.as_ref(), next.0, next.1)?;
            }
        }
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
        let (_, count) = self
            .upsert_static_slot_scoped(
                slot.slot_id,
                slot.content,
                Some(slot.exposure),
                None,
                usize::MAX,
                usize::MAX,
            )
            .await?;
        Ok(count)
    }

    pub(super) async fn upsert_static_slot_scoped(
        &self,
        slot_id: String,
        content: String,
        explicit_exposure: Option<AgentExposure>,
        ext_prefix: Option<&str>,
        max_ext_slots: usize,
        max_ext_bytes: usize,
    ) -> Result<(AgentExposure, usize)> {
        let id = slot_id.trim();
        if id.is_empty() || id.len() > proto::policy::MAX_SLOT_ID_LEN {
            return Err(KernelError::InvalidArgument(format!(
                "static slot 'slot_id' must be 1..={} bytes",
                proto::policy::MAX_SLOT_ID_LEN
            )));
        }
        let _guard = self.config_op_lock.lock().await;
        let mut by_id: std::collections::BTreeMap<String, StaticSlot> = self
            .live_config
            .snapshot()
            .static_slots
            .iter()
            .cloned()
            .map(|s| (s.slot_id.clone(), s))
            .collect();
        let exposure = explicit_exposure
            .or_else(|| by_id.get(id).map(|existing| existing.exposure))
            .unwrap_or(AgentExposure::Both);
        let clean = StaticSlot::new(id, content).with_exposure(exposure);
        by_id.insert(clean.slot_id.clone(), clean);

        let scoped_count = if let Some(prefix) = ext_prefix {
            let mut ext_slots = 0_usize;
            let mut ext_bytes = 0_usize;
            for slot in by_id.values().filter(|s| s.slot_id.starts_with(prefix)) {
                ext_slots = ext_slots.saturating_add(1);
                ext_bytes = ext_bytes.saturating_add(slot.content.trim().len());
            }
            if ext_slots > max_ext_slots {
                return Err(KernelError::InvalidArgument(format!(
                    "extension static slots exceed quota of {max_ext_slots} slots"
                )));
            }
            if ext_bytes > max_ext_bytes {
                return Err(KernelError::InvalidArgument(format!(
                    "extension static slots ({ext_bytes} bytes) exceed quota of {max_ext_bytes} bytes"
                )));
            }
            ext_slots
        } else {
            by_id.len()
        };

        let next_slots: Vec<StaticSlot> = by_id.into_values().collect();
        self.persist_and_replace_slots_locked(next_slots).await?;
        Ok((exposure, scoped_count))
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

    /// Attaches an optional host-level [`ExtensionSupervisor`] (such as `apps/server::ExtensionHost`)
    /// via `Weak` to serve local install/lifecycle/config actions under the kernel-owned `ext.*`
    /// namespace without forming `Arc` cycles.
    pub fn attach_extension_supervisor(&self, supervisor: Weak<dyn ExtensionSupervisor>) {
        *self
            .extension_supervisor
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(supervisor);
    }

    /// Detaches any currently attached [`ExtensionSupervisor`], e.g. during graceful host shutdown.
    pub fn detach_extension_supervisor(&self) {
        *self
            .extension_supervisor
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub(super) fn extension_supervisor(&self) -> Option<Arc<dyn ExtensionSupervisor>> {
        self.extension_supervisor
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// Registers a non-reserved extension Control Plane service under `<namespace>.*`
    /// (accepting either a namespace `&str`/`String` or a rich [`ControlServiceSpec`]).
    pub fn register_control_service(
        &self,
        spec: impl Into<ControlServiceSpec>,
        handler: Arc<dyn ControlNamespace>,
    ) -> Result<()> {
        self.insert_control_service(spec.into(), handler, None, false)
    }

    /// Registers a trusted host-owned Control Plane service (such as `"oracle"`), permitting
    /// reserved host namespaces while keeping them unreachable to extension registration.
    ///
    /// Note: `"ext"` is natively owned by `Gateway` and wired via [`Self::attach_extension_supervisor`].
    pub fn register_host_control_service(
        &self,
        spec: impl Into<ControlServiceSpec>,
        handler: Arc<dyn ControlNamespace>,
    ) -> Result<()> {
        self.insert_control_service(spec.into(), handler, None, true)
    }

    fn insert_control_service(
        &self,
        spec: ControlServiceSpec,
        handler: Arc<dyn ControlNamespace>,
        owner_node: Option<(SourceId, u64)>,
        allow_reserved: bool,
    ) -> Result<()> {
        let namespace = spec.namespace;
        if namespace == proto::EXT_CONTROL_NAMESPACE {
            return Err(KernelError::InvalidArgument(
                "control namespace 'ext' is natively owned by Gateway; attach a host ExtensionSupervisor instead"
                    .to_owned(),
            ));
        }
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
        validate_control_service_metadata(&namespace, spec.description.as_deref(), &spec.actions)?;
        {
            let mut map = self
                .control_services
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.contains_key(&namespace) {
                return Err(KernelError::InvalidArgument(format!(
                    "control namespace '{namespace}' is already registered"
                )));
            }
            map.insert(
                namespace,
                ControlServiceEntry {
                    handler,
                    owner_node,
                    is_host: allow_reserved,
                    interface: spec.interface,
                    description: normalize_opt_desc(spec.description),
                    actions: spec.actions,
                },
            );
        }
        self.notify_runtime_changed(RuntimeChangeKind::ControlNamespaces);
        Ok(())
    }

    /// Unregisters a previously mounted Control Plane service, returning `true` if present.
    pub fn unregister_control_service(&self, namespace: &str) -> bool {
        let removed = self
            .control_services
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(namespace)
            .is_some();
        if removed {
            self.notify_runtime_changed(RuntimeChangeKind::ControlNamespaces);
        }
        removed
    }

    /// Lists all mounted runtime Control Plane services (`"status"` payload), sorted by namespace.
    ///
    /// Keeps high-frequency `status` polling lean (host services + live extensions + `ext`);
    /// use [`Self::list_control_services_filtered`] (wired to `"control.list"`) for full reflection
    /// including built-in kernel Control Plane namespaces and JSON `input_schema`s.
    #[must_use]
    pub fn list_control_services(&self) -> Vec<ControlServiceSummary> {
        let mut out: Vec<ControlServiceSummary> = self
            .control_services
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(namespace, entry)| ControlServiceSummary {
                namespace: namespace.clone(),
                interface: entry.interface.clone(),
                owner: entry.owner_node.as_ref().map(|(src, _)| src.clone()),
                description: entry.description.clone(),
                actions: entry.actions.clone(),
            })
            .collect();
        out.push(control::ext::ext_control_service_summary());
        out.sort_by(|a, b| a.namespace.cmp(&b.namespace));
        out
    }

    /// Lists self-describing Control Plane services filtered by `scope` and optional `namespace`
    /// (`"control.list"`), sorted deterministically by namespace.
    #[must_use]
    pub fn list_control_services_filtered(
        &self,
        scope: ControlListScope,
        namespace: Option<&str>,
    ) -> Vec<ControlServiceSummary> {
        let target_ns = namespace.map(str::trim).filter(|s| !s.is_empty());
        let mut out: Vec<ControlServiceSummary> = Vec::new();
        if matches!(scope, ControlListScope::All | ControlListScope::Kernel) {
            out.extend(control::catalog::builtin_kernel_control_services());
            out.push(control::ext::ext_control_service_summary());
        }
        {
            let map = self
                .control_services
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (ns, entry) in map.iter() {
                let include = match scope {
                    ControlListScope::All => true,
                    ControlListScope::Kernel => entry.is_host,
                    ControlListScope::Extensions => !entry.is_host,
                };
                if include {
                    out.push(ControlServiceSummary {
                        namespace: ns.clone(),
                        interface: entry.interface.clone(),
                        owner: entry.owner_node.as_ref().map(|(src, _)| src.clone()),
                        description: entry.description.clone(),
                        actions: entry.actions.clone(),
                    });
                }
            }
        }
        if let Some(ns) = target_ns {
            out.retain(|svc| svc.namespace == ns);
        }
        out.sort_by(|a, b| a.namespace.cmp(&b.namespace));
        out
    }

    /// Returns deduplicated, deterministically sorted available Oracle model/route identifiers.
    #[must_use]
    pub fn list_model_ids(&self) -> Vec<String> {
        let mut ids: std::collections::BTreeSet<String> =
            self.oracle.models().into_iter().map(|m| m.id).collect();
        let cfg = self.live_config.snapshot();
        for model in [
            Some(cfg.default_model.as_str()),
            cfg.bot_model.as_deref(),
            cfg.utility_model.as_deref(),
            cfg.arbiter_model.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                ids.insert(trimmed.to_owned());
            }
        }
        ids.into_iter().collect()
    }

    /// Invokes a currently registered Control Plane service action directly on behalf of a trusted
    /// host service (e.g. `ExtensionHost` forwarding `ext.config.test` to an extension's `test_action`).
    pub async fn invoke_control_service(
        &self,
        namespace: &str,
        action: &str,
        payload: proto::Value,
        ctx: ControlContext,
    ) -> Result<proto::Value> {
        let Some((handler, _)) = self.resolve_control_service_entry(namespace) else {
            return Err(KernelError::InvalidArgument(format!(
                "control service '{namespace}' is not currently connected"
            )));
        };
        handler.handle(action, payload, ctx).await
    }

    pub(super) fn notify_runtime_changed(&self, kind: RuntimeChangeKind) {
        self.signals
            .publish_fact_with(|| Signal::RuntimeChanged { kind });
    }

    /// Atomically removes every remote Control Plane service owned by `(source_id, epoch)`.
    pub(super) fn unregister_remote_control_services(
        &self,
        source_id: &SourceId,
        epoch: u64,
    ) -> usize {
        let removed = {
            let mut map = self
                .control_services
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
        if services.len() > MAX_CONTROL_SERVICES_PER_EXTENSION {
            return Err(KernelError::InvalidArgument(format!(
                "control_services exceeds maximum of {MAX_CONTROL_SERVICES_PER_EXTENSION} entries per extension"
            )));
        }
        let mut seen = std::collections::HashSet::with_capacity(services.len());
        let map = self
            .control_services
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
            validate_control_service_metadata(ns, svc.description.as_deref(), &svc.actions)?;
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

    pub(super) fn replace_remote_control_services(
        &self,
        source_id: &SourceId,
        epoch: u64,
        entries: Vec<(ControlServiceSpec, Arc<dyn ControlNamespace>)>,
    ) -> Result<()> {
        let changed = {
            let mut map = self
                .control_services
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (spec, _) in &entries {
                let ns = spec.namespace.as_str();
                if !is_valid_control_namespace(ns) {
                    return Err(KernelError::InvalidArgument(format!(
                        "invalid or reserved control namespace '{ns}'"
                    )));
                }
                validate_control_service_metadata(ns, spec.description.as_deref(), &spec.actions)?;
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
                    ControlServiceEntry {
                        handler,
                        owner_node: Some((source_id.clone(), epoch)),
                        is_host: false,
                        interface: spec.interface,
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

    pub(super) fn resolve_control_service_entry(
        &self,
        namespace: &str,
    ) -> Option<(Arc<dyn ControlNamespace>, Option<SourceId>)> {
        self.control_services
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

    /// Returns the live versioned [`InterfaceContract`] exposed by non-host extension Control
    /// Plane `namespace`, used by dynamic `control_call_interfaces` ACL authorization.
    pub(super) fn control_service_interface(&self, namespace: &str) -> Option<InterfaceContract> {
        self.control_services
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(namespace)
            .filter(|entry| !entry.is_host)
            .and_then(|entry| entry.interface.clone())
    }

    /// Clears all in-memory per-extension guardrail state (both `inference.generate` and
    /// `signal.emit` rate/budget windows) when an extension is uninstalled.
    pub fn clear_extension_runtime_state(&self, id: &ExtensionId) {
        self.inference_limiter.clear_extension(id);
        self.signal_emit_limiter.clear_source(&id.source_id());
    }

    /// Executes an authenticated Control Plane structured RPC request, propagating `cancel` and
    /// bearer-token / extension-session revocation into long-running handlers.
    pub async fn handle_control(
        &self,
        token: &str,
        req: ControlRequest,
        cancel: &CancelToken,
    ) -> ControlResponse {
        self.handle_control_with_formats(token, req, PresentationFormats::default(), cancel)
            .await
    }

    /// Apply the authenticated reader's negotiated formats to message responses only.
    pub async fn handle_control_with_formats(
        &self,
        token: &str,
        req: ControlRequest,
        mut formats: PresentationFormats,
        cancel: &CancelToken,
    ) -> ControlResponse {
        let caller = match self.require_control_permission_with_revocation(token, &req.op) {
            Ok(auth) => auth,
            Err(err) => return control_error_response(&err),
        };

        if !caller.policy.allows_presentations() {
            formats = PresentationFormats::default();
        }
        match dispatch_control_op(self, &caller, cancel, req, &formats).await {
            Ok(payload) => ControlResponse { ok: true, payload },
            Err(err) => control_error_response(&err),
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
        Err(KernelError::Unauthorized(format!(
            "token for '{}' lacks control-plane permission for '{op}'",
            auth.policy.source_id
        )))
    }
}

/// Reject unauthorized submissions before resolving even the document's metadata.
fn authorize_message_parts(parts: &[Part], allows_presentations: bool) -> Result<()> {
    if !allows_presentations && parts.iter().any(Part::is_presentation) {
        return Err(KernelError::Unauthorized(
            "sending a presentation requires control and blob access".to_owned(),
        ));
    }
    Ok(())
}

fn control_error_response(err: &KernelError) -> ControlResponse {
    let mut payload = json!({
        "code": err.code(),
        "retryable": err.is_retryable(),
        "error": err.to_string(),
    });
    if let KernelError::SignalRateLimited {
        retry_after_secs, ..
    } = err
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("retry_after_secs".to_owned(), json!(retry_after_secs));
    }
    ControlResponse { ok: false, payload }
}

fn normalize_opt_desc(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn validate_control_service_metadata(
    namespace: &str,
    description: Option<&str>,
    actions: &[ControlActionSpec],
) -> Result<()> {
    if let Some(desc) = description
        && desc.trim().len() > MAX_CONTROL_DESCRIPTION_BYTES
    {
        return Err(KernelError::InvalidArgument(format!(
            "control service '{namespace}' description exceeds maximum of {MAX_CONTROL_DESCRIPTION_BYTES} bytes"
        )));
    }
    if actions.len() > MAX_CONTROL_ACTIONS_PER_SERVICE {
        return Err(KernelError::InvalidArgument(format!(
            "control service '{namespace}' exceeds maximum of {MAX_CONTROL_ACTIONS_PER_SERVICE} actions"
        )));
    }
    let mut seen = std::collections::HashSet::with_capacity(actions.len());
    for action in actions {
        if !is_valid_control_action(&action.name) {
            return Err(KernelError::InvalidArgument(format!(
                "invalid control action '{}' in service '{namespace}'",
                action.name
            )));
        }
        if action.description.trim().len() > MAX_CONTROL_DESCRIPTION_BYTES {
            return Err(KernelError::InvalidArgument(format!(
                "control action '{namespace}.{}' description exceeds maximum of {MAX_CONTROL_DESCRIPTION_BYTES} bytes",
                action.name
            )));
        }
        if let Some(schema) = &action.input_schema
            && json_serialized_len_bounded(schema, MAX_CONTROL_SCHEMA_BYTES).is_err()
        {
            return Err(KernelError::InvalidArgument(format!(
                "control action '{namespace}.{}' input_schema exceeds maximum of {MAX_CONTROL_SCHEMA_BYTES} bytes",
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
