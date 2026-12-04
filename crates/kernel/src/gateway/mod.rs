// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transport-agnostic three-plane `Gateway` (`Data`, `Control`, `Capability`), constant-time
//! SHA-256 `TokenStore`, KERI identity authority, single-use `PairingStore`, and Control Plane RPC.

mod auth;
mod capability;
mod control;
mod data;
mod identity;
mod pairing;

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use proto::event::BlobData;
use proto::wire::{ControlRequest, ControlResponse};
use proto::{BlobId, Bytes};
use serde_json::json;

use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::CapabilityRegistry;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::gateway::auth::{TOKEN_STATE_PREFIX, TokenStore};
use crate::gateway::control::dispatch_control_op;
use crate::gateway::data::DataPlaneState;
use crate::gateway::identity::{IDENTITY_LOG_STATE_KEY, IDENTITY_PROFILE_STATE_KEY, LiveIdentity};
use crate::gateway::pairing::{PAIRING_STATE_PREFIX, PairingStore};
use crate::oracle::Oracle;
use crate::runtime::{LiveConfig, PriorityInbox};
use crate::store::{BlobMeta, BlobStore, EventStore, StateStore};
use crate::telemetry::{RuntimeMetrics, Telemetry};

pub use auth::{TokenPolicy, TokenSummary};
pub use data::DataSession;
pub use pairing::{DEFAULT_PAIRING_TTL, MAX_PAIRING_TTL, MIN_PAIRING_TTL, PairingPolicy};

pub(crate) use data::pending_channel_key;

/// Canonical `StateStore` key persisting operator-configured `Zone 0C` static prompt slots.
pub(crate) const STATIC_SLOTS_STATE_KEY: &str = "kernel:runtime:static_slots";

pub(crate) struct GatewayInit {
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) oracle: Arc<dyn Oracle>,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) bots: Arc<BotPool>,
    pub(crate) foreground_inbox: Arc<PriorityInbox>,
    pub(crate) session_stream_capacity: usize,
    pub(crate) max_sync_batch: usize,
    pub(crate) live_config: Arc<LiveConfig>,
}

/// Pure-Rust transport-agnostic gateway routing Data, Control, and Capability planes.
pub struct Gateway {
    clock: Arc<dyn Clock>,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    oracle: Arc<dyn Oracle>,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    capabilities: Arc<CapabilityRegistry>,
    bots: Arc<BotPool>,
    foreground_inbox: Arc<PriorityInbox>,
    tokens: TokenStore,
    pairings: PairingStore,
    identity: RwLock<Option<LiveIdentity>>,
    data_plane: RwLock<DataPlaneState>,
    active_foreground_abort: Arc<Mutex<Option<(u64, CancelToken)>>>,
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
            oracle: init.oracle,
            telemetry: init.telemetry,
            metrics: init.metrics,
            capabilities: init.capabilities,
            bots: init.bots,
            foreground_inbox: init.foreground_inbox,
            tokens: TokenStore::new(),
            pairings: PairingStore::new(),
            identity: RwLock::new(None),
            data_plane: RwLock::new(DataPlaneState::default()),
            active_foreground_abort: Arc::new(Mutex::new(None)),
            session_stream_capacity: init.session_stream_capacity.max(1),
            max_sync_batch: init.max_sync_batch.max(1),
            live_config: init.live_config,
            next_session_id: AtomicU64::new(1),
            next_foreground_seq: AtomicU64::new(1),
        }
    }

    /// Reloads persisted bearer tokens, active pairing tickets, static prompt slots, and
    /// crash-interrupted `Channel` inputs.
    pub(crate) async fn reload_and_recover(&self) -> Result<usize> {
        let token_count = self.tokens.reload_from_state(self.state.as_ref()).await?;
        let _ = self
            .pairings
            .reload_from_state(self.state.as_ref(), self.clock.now_ms())
            .await?;
        if let Some(slots) = self
            .state
            .get_typed::<Vec<crate::runtime::StaticSlot>>(STATIC_SLOTS_STATE_KEY)
            .await?
        {
            self.live_config.replace_static_slots(slots)?;
        }
        self.recover_pending_channel_inputs().await?;
        Ok(token_count)
    }

    fn require_blob_permission(&self, token: &str) -> Result<TokenPolicy> {
        let policy = self.authenticate(token)?;
        if policy.planes.is_empty() {
            return Err(KernelError::Unauthorized(
                "token has no plane permissions for blob access".to_owned(),
            ));
        }
        Ok(policy)
    }

    /// Uploads a raw binary asset over the Control Plane into [`BlobStore`] (ephemeral until pinned).
    pub async fn upload_blob(&self, token: &str, data: BlobData) -> Result<BlobId> {
        let _ = self.require_blob_permission(token)?;
        self.blobs.put(data).await
    }

    /// Inspects binary asset metadata over the Control Plane without loading payload bytes into RAM.
    pub async fn head_blob(&self, token: &str, id: &BlobId) -> Result<BlobMeta> {
        let _ = self.require_blob_permission(token)?;
        self.blobs.head(id).await
    }

    /// Downloads a binary asset over the Control Plane by [`BlobId`].
    pub async fn download_blob(&self, token: &str, id: &BlobId) -> Result<BlobData> {
        let _ = self.require_blob_permission(token)?;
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
        let _ = self.require_blob_permission(token)?;
        self.blobs.get_range(id, offset, limit).await
    }

    /// Executes an authenticated Control Plane structured RPC request.
    pub async fn handle_control(&self, token: &str, req: ControlRequest) -> ControlResponse {
        if let Err(err) = self.require_control_permission(token) {
            return ControlResponse {
                ok: false,
                payload: json!({
                    "code": err.code(),
                    "retryable": err.is_retryable(),
                    "error": err.to_string(),
                }),
            };
        }

        match dispatch_control_op(self, &req.op, req.payload).await {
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

    fn require_control_permission(&self, token: &str) -> Result<TokenPolicy> {
        let policy = self.authenticate(token)?;
        if !policy.planes.control {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks control-plane permission",
                policy.source_id
            )));
        }
        Ok(policy)
    }
}
