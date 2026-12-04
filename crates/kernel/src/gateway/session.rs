// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transport-agnostic three-plane `Gateway` (`Data`, `Control`, `Capability`), `Timeline::Channel`
//! idempotent ingestion, crash-durable pending receipt recovery, and orthogonal `StreamFrame` broadcast.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use proto::capability::CapabilityGroup;
use proto::event::{BlobData, Event, EventKind, Part, Priority, Source};
use proto::identity::{
    FieldPatch, IdentityLog, IdentityProfilePatch, IdentitySnapshot, PAIRING_TICKET_VERSION,
    PairingRedeemRequest, PairingRedeemResponse, PairingTicket, PairingTicketSummary,
    SignedIdentityProfile,
};
use proto::wire::{
    CapabilityNodeFrame, CapabilityServerFrame, ControlRequest, ControlResponse, DataClientFrame,
    DataServerFrame, StreamFrame,
};
use proto::{BlobId, Bytes, MachineId, SourceId};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::{CapabilityRegistry, CapabilitySession};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::gateway::auth::{TOKEN_STATE_PREFIX, TokenPolicy, TokenStore, sha256_digest};
use crate::gateway::control::dispatch_control_op;
use crate::gateway::pairing::{
    DEFAULT_PAIRING_TTL, PAIRING_STATE_PREFIX, PairingPolicy, PairingStore,
};
use crate::identity::{
    SigningKeySecret, generate_identity, generate_random_secret, sign_challenge, sign_profile,
    verify_identity_log, verify_signed_profile,
};
use crate::oracle::Oracle;
use crate::runtime::{
    Envelope, LiveConfig, PriorityInbox, format_source_header, prepend_attribution,
    validate_non_empty_parts,
};
use crate::store::{
    AppendOutcome, BlobMeta, BlobStore, EventStore, NewEvent, StateStore, Timeline, pin_event_blobs,
};
use crate::telemetry::{RuntimeMetrics, Telemetry};

/// Outbound queue slots reserved strictly for reliable frames (`Ack`, `Event`, `Sync`, `CapabilityCall`, `CapabilityResult`, `Error`, `End`).
const RESERVED_RELIABLE_SLOTS: usize = 32;

/// Bounded command channel depth per connected remote capability node.
const CAPABILITY_CHANNEL_CAPACITY: usize = 128;

/// `StateStore` key prefix persisting unconsumed `Timeline::Channel` receipts until Foreground drains them.
pub(crate) const PENDING_CHANNEL_PREFIX: &str = "kernel:channel:pending:";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingChannelInput {
    event_id: u64,
    source: Source,
    parts: Vec<Part>,
    priority: Priority,
    enqueued: bool,
}

pub(crate) fn pending_channel_key(event_id: u64) -> String {
    format!("{PENDING_CHANNEL_PREFIX}{event_id:020}")
}

struct DataSessionEntry {
    source: Source,
    tx: mpsc::Sender<DataServerFrame>,
}

#[derive(Default)]
struct DataPlaneState {
    sessions: BTreeMap<u64, DataSessionEntry>,
    active_sources: Arc<[Source]>,
}

impl DataPlaneState {
    fn rebuild_active_sources(&mut self) {
        let mut by_id: BTreeMap<SourceId, Source> = BTreeMap::new();
        for entry in self.sessions.values() {
            by_id.insert(entry.source.id.clone(), entry.source.clone());
        }
        let deduped: Vec<Source> = by_id.into_values().collect();
        self.active_sources = Arc::from(deduped);
    }
}

/// Active Data Plane client session handle.
pub struct DataSession {
    gateway: Arc<Gateway>,
    session_id: u64,
    source: Source,
    tx: mpsc::Sender<DataServerFrame>,
    closed: bool,
}

impl std::fmt::Debug for DataSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataSession")
            .field("session_id", &self.session_id)
            .field("source", &self.source)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl DataSession {
    /// Unique monotonic identifier of this connection session.
    #[inline]
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Authenticated [`Source`] bound to this session.
    #[inline]
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Authenticated [`SourceId`] bound to this session.
    #[inline]
    pub fn source_id(&self) -> &SourceId {
        &self.source.id
    }

    /// Explicitly closes and unregisters this Data Plane session.
    pub fn disconnect(mut self) {
        self.closed = true;
        self.gateway.remove_data_session(self.session_id);
    }

    fn send_reliable(&self, frame: DataServerFrame) {
        let _ = self.tx.try_send(frame);
    }
}

impl Drop for DataSession {
    fn drop(&mut self) {
        if !self.closed {
            self.gateway.remove_data_session(self.session_id);
        }
    }
}

/// RAII guard unregistering Foreground's active `turn_abort` token from [`Gateway`] on drop.
pub(crate) struct ActiveForegroundGuard {
    slot: Arc<Mutex<Option<(u64, CancelToken)>>>,
    seq: u64,
}

impl Drop for ActiveForegroundGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.lock()
            && guard.as_ref().is_some_and(|(s, _)| *s == self.seq)
        {
            *guard = None;
        }
    }
}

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

const IDENTITY_LOG_STATE_KEY: &str = "kernel:identity:log";
const IDENTITY_PROFILE_STATE_KEY: &str = "kernel:identity:profile";

struct LiveIdentity {
    log: IdentityLog,
    profile: SignedIdentityProfile,
    signing_key: SigningKeySecret,
}

/// Pure-Rust transport-agnostic gateway routing Data, Control, and Capability planes.
pub struct Gateway {
    pub(super) clock: Arc<dyn Clock>,
    pub(super) events: Arc<dyn EventStore>,
    pub(super) state: Arc<dyn StateStore>,
    pub(super) blobs: Arc<dyn BlobStore>,
    pub(super) oracle: Arc<dyn Oracle>,
    pub(super) telemetry: Arc<dyn Telemetry>,
    pub(super) metrics: Arc<RuntimeMetrics>,
    pub(super) capabilities: Arc<CapabilityRegistry>,
    pub(super) bots: Arc<BotPool>,
    pub(super) foreground_inbox: Arc<PriorityInbox>,
    pub(super) tokens: TokenStore,
    pairings: PairingStore,
    identity: RwLock<Option<LiveIdentity>>,
    data_plane: RwLock<DataPlaneState>,
    active_foreground_abort: Arc<Mutex<Option<(u64, CancelToken)>>>,
    session_stream_capacity: usize,
    pub(super) max_sync_batch: usize,
    pub(super) live_config: Arc<LiveConfig>,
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
    /// `StateStore` key storing the machine's verifiable [`IdentityLog`].
    pub const IDENTITY_LOG_STATE_KEY: &'static str = IDENTITY_LOG_STATE_KEY;
    /// `StateStore` key storing the machine's [`SignedIdentityProfile`].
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

    /// Validates and installs the machine's cryptographic identity, persisting public `log` and
    /// `profile` into [`StateStore`] while keeping `signing_key` strictly in memory.
    pub async fn install_identity(
        &self,
        log: IdentityLog,
        profile: SignedIdentityProfile,
        signing_key: SigningKeySecret,
    ) -> Result<MachineId> {
        let verified = verify_identity_log(&log)?;
        if signing_key.public_key_bytes() != verified.active_signing_key {
            return Err(KernelError::Unauthorized(
                "signing_key does not match the active Ed25519 public key in identity_log"
                    .to_owned(),
            ));
        }
        verify_signed_profile(&verified, &profile)?;
        self.state.set_typed(IDENTITY_LOG_STATE_KEY, &log).await?;
        self.state
            .set_typed(IDENTITY_PROFILE_STATE_KEY, &profile)
            .await?;
        let machine_id = verified.machine_id;
        let mut slot = self
            .identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(LiveIdentity {
            log,
            profile,
            signing_key,
        });
        Ok(machine_id)
    }

    /// Generates and installs an ephemeral in-memory identity (handy for tests and transient runs).
    pub async fn init_ephemeral_identity(
        &self,
        display_name: Option<String>,
        handle: Option<String>,
        endpoints: Vec<String>,
    ) -> Result<MachineId> {
        let generated = generate_identity(self.clock.now_ms(), display_name, handle, endpoints);
        self.install_identity(generated.log, generated.profile, generated.signing_key)
            .await
    }

    /// Returns the installed immutable [`MachineId`], or `None` if no identity has been installed.
    pub fn machine_id(&self) -> Option<MachineId> {
        self.identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|id| id.log.machine_id.clone())
    }

    /// Builds a public verifiable [`IdentitySnapshot`], optionally signing `nonce` with the active
    /// Ed25519 hot key to prove real-time private-key possession.
    pub fn identity_snapshot(&self, nonce: Option<&str>) -> Result<IdentitySnapshot> {
        if let Some(raw_nonce) = nonce {
            validate_challenge_nonce(raw_nonce)?;
        }
        let guard = self
            .identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(live) = guard.as_ref() else {
            return Err(KernelError::InvalidArgument(
                "machine identity is not initialized".to_owned(),
            ));
        };
        let proof = nonce.map(|n| {
            sign_challenge(
                &live.signing_key,
                live.log.machine_id.clone(),
                n.trim(),
                self.clock.now_ms(),
            )
        });
        Ok(IdentitySnapshot {
            machine_id: live.log.machine_id.clone(),
            log: live.log.clone(),
            profile: live.profile.clone(),
            proof,
        })
    }

    /// Updates mutable identity metadata (`display_name`, `handle`, `endpoints`), increments
    /// `version`, re-signs with the active hot key, and persists to [`StateStore`].
    pub async fn update_identity_profile(
        &self,
        patch: IdentityProfilePatch,
    ) -> Result<SignedIdentityProfile> {
        let updated = {
            let guard = self
                .identity
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(live) = guard.as_ref() else {
                return Err(KernelError::InvalidArgument(
                    "machine identity is not initialized".to_owned(),
                ));
            };
            let mut next = live.profile.profile.clone();
            apply_string_patch(&mut next.display_name, patch.display_name);
            apply_string_patch(&mut next.handle, patch.handle);
            if let Some(endpoints) = patch.endpoints {
                next.endpoints = clean_endpoints(endpoints);
            }
            next.version = next.version.saturating_add(1);
            next.updated_at = self.clock.now_ms();
            sign_profile(&live.signing_key, next)
        };

        self.state
            .set_typed(IDENTITY_PROFILE_STATE_KEY, &updated)
            .await?;
        let mut guard = self
            .identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let machine_id = guard.as_ref().map(|live| live.log.machine_id.clone());
        if let Some(live) = guard.as_mut() {
            live.profile = updated.clone();
        }
        drop(guard);
        tracing::info!(
            machine_id = machine_id.as_deref().unwrap_or("uninitialized"),
            profile_version = updated.profile.version,
            "identity profile updated"
        );
        Ok(updated)
    }

    /// Atomically applies a verified key-rotation [`IdentityLog`] + replacement [`SigningKeySecret`],
    /// re-signing the current profile at `version + 1` while preserving [`MachineId`].
    pub async fn apply_identity_rotation(
        &self,
        new_log: IdentityLog,
        new_signing_key: SigningKeySecret,
    ) -> Result<IdentitySnapshot> {
        let verified = verify_identity_log(&new_log)?;
        if new_signing_key.public_key_bytes() != verified.active_signing_key {
            return Err(KernelError::Unauthorized(
                "new signing_key does not match rotated identity_log".to_owned(),
            ));
        }

        let new_profile = {
            let guard = self
                .identity
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(live) = guard.as_ref() else {
                return Err(KernelError::InvalidArgument(
                    "machine identity is not initialized".to_owned(),
                ));
            };
            if live.log.machine_id != verified.machine_id {
                return Err(KernelError::Unauthorized(
                    "rotated log machine_id does not match current identity".to_owned(),
                ));
            }
            let current_seq = live.log.events.last().map_or(0, |e| e.seq);
            if verified.active_seq <= current_seq {
                return Err(KernelError::InvalidArgument(format!(
                    "rotated log seq ({}) must exceed current seq ({current_seq})",
                    verified.active_seq
                )));
            }
            let mut next = live.profile.profile.clone();
            next.version = next.version.saturating_add(1);
            next.updated_at = self.clock.now_ms();
            sign_profile(&new_signing_key, next)
        };

        self.state
            .set_typed(IDENTITY_LOG_STATE_KEY, &new_log)
            .await?;
        self.state
            .set_typed(IDENTITY_PROFILE_STATE_KEY, &new_profile)
            .await?;
        let mut guard = self
            .identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(LiveIdentity {
            log: new_log.clone(),
            profile: new_profile.clone(),
            signing_key: new_signing_key,
        });
        drop(guard);
        tracing::info!(
            machine_id = %verified.machine_id,
            active_seq = verified.active_seq,
            profile_version = new_profile.profile.version,
            "identity key rotation applied"
        );

        Ok(IdentitySnapshot {
            machine_id: verified.machine_id,
            log: new_log,
            profile: new_profile,
            proof: None,
        })
    }

    /// Creates a short-lived single-use [`PairingTicket`] (storing only its SHA-256 hash) for
    /// Device A to render as a QR code or copyable URI.
    pub async fn create_pairing_ticket(
        &self,
        policy: PairingPolicy,
        ttl: Option<Duration>,
        label: Option<String>,
        endpoints_override: Option<Vec<String>>,
    ) -> Result<(PairingTicketSummary, PairingTicket)> {
        let (machine_id, default_endpoints) = {
            let guard = self
                .identity
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(live) = guard.as_ref() else {
                return Err(KernelError::InvalidArgument(
                    "machine identity must be initialized before creating pairing tickets"
                        .to_owned(),
                ));
            };
            (
                live.log.machine_id.clone(),
                live.profile.profile.endpoints.clone(),
            )
        };

        let endpoints = clean_endpoints(endpoints_override.unwrap_or(default_endpoints));
        if endpoints.is_empty() {
            return Err(KernelError::InvalidArgument(
                "pairing ticket requires at least one advertised or explicit endpoint".to_owned(),
            ));
        }

        let (summary, code) = self
            .pairings
            .create(
                self.state.as_ref(),
                policy,
                ttl.unwrap_or(DEFAULT_PAIRING_TTL),
                label,
                self.clock.now_ms(),
            )
            .await?;
        let ticket = PairingTicket {
            version: PAIRING_TICKET_VERSION,
            machine_id,
            endpoints,
            code,
            expires_at: summary.expires_at,
        };
        Ok((summary, ticket))
    }

    /// Lists currently active, unredeemed, unexpired pairing tickets (never exposes secret codes).
    pub fn list_pairing_tickets(&self) -> Vec<PairingTicketSummary> {
        self.pairings.list_active(self.clock.now_ms())
    }

    /// Revokes an unredeemed pairing ticket by `ticket_id`.
    pub async fn revoke_pairing_ticket(&self, ticket_id: &str) -> Result<bool> {
        self.pairings.revoke(self.state.as_ref(), ticket_id).await
    }

    /// Atomically consumes a single-use pairing code, mints an independent device-scoped bearer
    /// token, persists its SHA-256 digest in [`TokenStore`], and signs the caller's `client_nonce`.
    pub async fn redeem_pairing_ticket(
        &self,
        req: &PairingRedeemRequest,
    ) -> Result<PairingRedeemResponse> {
        validate_challenge_nonce(&req.client_nonce)?;
        if self.machine_id().is_none() {
            return Err(KernelError::InvalidArgument(
                "machine identity is not initialized".to_owned(),
            ));
        }

        let consumed = match self
            .pairings
            .consume_by_code(self.state.as_ref(), &req.code, self.clock.now_ms())
            .await
        {
            Ok(consumed) => consumed,
            Err(err) => {
                tracing::warn!(error = %err, "pairing ticket redemption rejected");
                return Err(err);
            }
        };
        let effective_label = normalize_optional_label(req.device_label.as_deref())
            .or_else(|| normalize_optional_label(consumed.label.as_deref()));
        let effective_source_id = self.resolve_redeemed_source_id(
            consumed.policy.source_id,
            req.source_id.clone(),
            req.device_kind.as_deref(),
            effective_label.as_deref(),
            &consumed.ticket_id,
        )?;
        let token_policy = TokenPolicy {
            source_id: effective_source_id,
            allow_data: consumed.policy.allow_data,
            allow_control: consumed.policy.allow_control,
            allow_capability: consumed.policy.allow_capability,
            label: effective_label,
        };

        let token = generate_random_secret("om_tok_", 32);
        let token_id = format!("dev_{}", consumed.ticket_id);
        self.put_token(&token_id, &token, token_policy.clone())
            .await?;
        let identity = self.identity_snapshot(Some(&req.client_nonce))?;
        tracing::info!(
            ticket_id = %consumed.ticket_id,
            source_id = %token_policy.source_id,
            label = ?token_policy.label,
            allow_data = token_policy.allow_data,
            allow_control = token_policy.allow_control,
            allow_capability = token_policy.allow_capability,
            "pairing ticket redeemed"
        );

        Ok(PairingRedeemResponse {
            token,
            token_id,
            source_id: token_policy.source_id,
            label: token_policy.label,
            allow_data: token_policy.allow_data,
            allow_control: token_policy.allow_control,
            allow_capability: token_policy.allow_capability,
            identity,
        })
    }

    fn resolve_redeemed_source_id(
        &self,
        pinned: Option<SourceId>,
        requested: Option<SourceId>,
        device_kind: Option<&str>,
        effective_label: Option<&str>,
        ticket_id: &str,
    ) -> Result<SourceId> {
        if let Some(pinned_id) = pinned {
            return Ok(pinned_id);
        }
        if let Some(requested_id) = requested {
            return Ok(requested_id);
        }

        let kind_slug = device_kind
            .and_then(slugify_source_segment)
            .unwrap_or_else(|| "device".to_owned());
        let short_suffix = ticket_id
            .strip_prefix("pair_")
            .unwrap_or(ticket_id)
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        let name_slug = effective_label
            .and_then(slugify_source_segment)
            .unwrap_or_else(|| {
                if short_suffix.is_empty() {
                    "peer".to_owned()
                } else {
                    short_suffix.clone()
                }
            });

        let base = format!("{kind_slug}:{name_slug}");
        let base_id = SourceId::new(&base)?;
        if !self.tokens.has_source_id(&base_id) {
            return Ok(base_id);
        }
        for idx in 2_u32..=999 {
            let candidate = SourceId::new(format!("{base}-{idx}"))?;
            if !self.tokens.has_source_id(&candidate) {
                return Ok(candidate);
            }
        }
        SourceId::new(format!("{base}-{short_suffix}")).map_err(KernelError::from)
    }

    /// Installs or updates an in-memory bootstrap bearer token hashed via SHA-256.
    pub fn set_bootstrap_token(&self, token: impl AsRef<str>, policy: TokenPolicy) -> Result<()> {
        self.tokens.set_bootstrap_token(token.as_ref(), policy)
    }

    /// Revokes an in-memory bootstrap bearer token if present (never removes persisted tokens).
    pub fn revoke_bootstrap_token(&self, token: &str) -> bool {
        self.tokens.revoke_bootstrap_token(token)
    }

    /// Persists a SHA-256-hashed bearer token under `id` in [`StateStore`] and activates it immediately.
    pub async fn put_token(&self, id: &str, token: &str, policy: TokenPolicy) -> Result<()> {
        if token.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bearer 'token' must not be empty".to_owned(),
            ));
        }
        let digest = sha256_digest(token.as_bytes());
        self.tokens
            .put_persisted_token(self.state.as_ref(), id, digest, policy)
            .await
    }

    /// Revokes a persisted bearer token by `id` from [`StateStore`] and live memory.
    pub async fn revoke_token(&self, id: &str) -> Result<bool> {
        self.tokens
            .revoke_persisted_token(self.state.as_ref(), id)
            .await
    }

    /// Reloads persisted bearer tokens, active pairing tickets, and crash-interrupted `Channel` inputs.
    pub(crate) async fn reload_and_recover(&self) -> Result<usize> {
        let token_count = self.tokens.reload_from_state(self.state.as_ref()).await?;
        let _ = self
            .pairings
            .reload_from_state(self.state.as_ref(), self.clock.now_ms())
            .await?;
        let pending_rows = self.state.scan(PENDING_CHANNEL_PREFIX, 1024).await?;
        for (key, raw) in pending_rows {
            if let Ok(mut item) = serde_json::from_value::<PendingChannelInput>(raw) {
                let header = format_source_header(&item.source);
                let delivered = self.foreground_inbox.deliver(Envelope {
                    source: Some(item.source.clone()),
                    parts: prepend_attribution(&header, item.parts.clone()),
                    priority: item.priority,
                    channel_event_id: Some(item.event_id),
                    hop: 0,
                });
                if delivered.is_ok() && !item.enqueued {
                    item.enqueued = true;
                    let _ = self.state.set_typed(&key, &item).await;
                }
            } else {
                let _ = self.state.delete(&key).await;
            }
        }
        Ok(token_count)
    }

    /// Returns the total count of currently active bearer tokens (both persisted and bootstrap).
    #[inline]
    pub fn token_count(&self) -> usize {
        self.tokens.len()
    }

    /// Validates `token` in constant time per stored digest and returns its [`TokenPolicy`].
    pub fn authenticate(&self, token: &str) -> Result<TokenPolicy> {
        self.tokens.authenticate(token)
    }

    /// Returns an `O(1)` snapshot of currently connected Data Plane sources.
    pub fn active_sources(&self) -> Arc<[Source]> {
        Arc::clone(
            &self
                .data_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_sources,
        )
    }

    /// Registers an active Foreground `turn_abort` token so `DataClientFrame::Cancel` can trigger `AbortTurn`.
    pub(crate) fn register_foreground_turn(
        &self,
        turn_abort: CancelToken,
    ) -> ActiveForegroundGuard {
        let seq = self.next_foreground_seq.fetch_add(1, Ordering::Relaxed);
        {
            let mut slot = self
                .active_foreground_abort
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some((seq, turn_abort));
        }
        ActiveForegroundGuard {
            slot: Arc::clone(&self.active_foreground_abort),
            seq,
        }
    }

    /// Authenticates and opens a bounded Data Plane session for `source`.
    pub fn connect_data(
        self: &Arc<Self>,
        token: &str,
        source: Source,
    ) -> Result<(DataSession, mpsc::Receiver<DataServerFrame>)> {
        let policy = self.authenticate(token)?;
        if !policy.allow_data {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks data-plane permission",
                policy.source_id
            )));
        }
        if policy.source_id != source.id {
            return Err(KernelError::Unauthorized(format!(
                "token bound to '{}' cannot connect as '{}'",
                policy.source_id, source.id
            )));
        }

        let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        let total_cap = self
            .session_stream_capacity
            .saturating_add(RESERVED_RELIABLE_SLOTS);
        let (tx, rx) = mpsc::channel(total_cap);

        {
            let mut state = self
                .data_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.sessions.insert(
                session_id,
                DataSessionEntry {
                    source: source.clone(),
                    tx: tx.clone(),
                },
            );
            state.rebuild_active_sources();
            self.metrics.set_active_data_sessions(state.sessions.len());
        }

        Ok((
            DataSession {
                gateway: Arc::clone(self),
                session_id,
                source,
                tx,
                closed: false,
            },
            rx,
        ))
    }

    fn remove_data_session(&self, session_id: u64) {
        let mut state = self
            .data_plane
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.sessions.remove(&session_id).is_some() {
            state.rebuild_active_sources();
            self.metrics.set_active_data_sessions(state.sessions.len());
        }
    }

    /// Broadcasts an ephemeral [`StreamFrame`] live-mind telemetry slice to connected UI observers.
    pub(crate) fn broadcast_stream(&self, turn_id: u64, frame: &StreamFrame) {
        let is_transient = matches!(
            frame,
            StreamFrame::Text { .. } | StreamFrame::Reasoning { .. }
        );
        let state = self
            .data_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        for entry in state.sessions.values() {
            if is_transient && entry.tx.capacity() <= RESERVED_RELIABLE_SLOTS {
                self.metrics.inc_dropped_stream_frames();
                continue;
            }
            if let Err(TrySendError::Full(_)) = entry.tx.try_send(DataServerFrame::Stream {
                turn_id,
                frame: frame.clone(),
            }) && is_transient
            {
                self.metrics.inc_dropped_stream_frames();
            }
        }
    }

    /// Pushes an authoritative `Timeline::Channel` [`Event`] point-to-point to sessions matching `event.source`.
    pub(crate) fn push_channel_event(&self, event: &Event) -> usize {
        let Some(source) = &event.source else {
            return 0;
        };
        let state = self
            .data_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut delivered = 0;
        for entry in state.sessions.values() {
            if entry.source.id == source.id
                && entry
                    .tx
                    .try_send(DataServerFrame::Event {
                        event: event.clone(),
                    })
                    .is_ok()
            {
                delivered += 1;
            }
        }
        delivered
    }

    /// Submits an external or peripheral input trigger (`DataClientFrame::Send`, `cron`, `webhook`, `sensor`)
    /// onto `Timeline::Channel(source.id)` and enqueues it into Foreground's `PriorityInbox`.
    pub async fn submit_trigger(
        &self,
        priority: Priority,
        source: Source,
        parts: Vec<Part>,
        idempotency_key: Option<String>,
    ) -> Result<AppendOutcome> {
        self.submit_trigger_inner(priority, source, parts, idempotency_key, None)
            .await
    }

    async fn submit_trigger_inner(
        &self,
        priority: Priority,
        source: Source,
        parts: Vec<Part>,
        idempotency_key: Option<String>,
        ack_session: Option<(&DataSession, String)>,
    ) -> Result<AppendOutcome> {
        validate_non_empty_parts(&parts)?;
        if priority != Priority::Urgent && self.foreground_inbox.is_saturated() {
            return Err(KernelError::InboxSaturated {
                max_depth: self.foreground_inbox.max_depth(),
            });
        }

        let kind = EventKind::User {
            parts: parts.clone(),
        };
        pin_event_blobs(self.blobs.as_ref(), &kind).await?;

        let outcome = self
            .events
            .append(NewEvent::channel(
                source.id.clone(),
                Some(source.clone()),
                kind,
                idempotency_key,
            ))
            .await?;

        let should_push_event = match &outcome {
            AppendOutcome::Created(event) => {
                let pending = PendingChannelInput {
                    event_id: event.id,
                    source,
                    parts,
                    priority,
                    enqueued: true,
                };
                self.state
                    .set_typed(&pending_channel_key(event.id), &pending)
                    .await?;
                self.enqueue_pending_channel_event(event, pending).await?;
                true
            }
            AppendOutcome::Duplicate(event) => {
                let pending_key = pending_channel_key(event.id);
                if let Some(pending) = self
                    .state
                    .get_typed::<PendingChannelInput>(&pending_key)
                    .await?
                    && !pending.enqueued
                {
                    let mut claimed = pending.clone();
                    claimed.enqueued = true;
                    if self
                        .state
                        .compare_and_set_typed(&pending_key, Some(&pending), &claimed)
                        .await?
                    {
                        self.enqueue_pending_channel_event(event, claimed).await?;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        };

        // Causally send `Ack` to the submitting session strictly BEFORE broadcasting the persisted
        // `User` `Event` so sending clients can deterministically suppress self-echoes.
        if let Some((session, ack_key)) = ack_session {
            session.send_reliable(DataServerFrame::Ack {
                idempotency_key: ack_key,
                event_id: outcome.event().id,
            });
        }
        if should_push_event {
            self.push_channel_event(outcome.event());
        }
        Ok(outcome)
    }

    async fn enqueue_pending_channel_event(
        &self,
        event: &Event,
        mut pending: PendingChannelInput,
    ) -> Result<()> {
        let pending_key = pending_channel_key(event.id);
        let header = format_source_header(&pending.source);
        let envelope = Envelope {
            source: Some(pending.source.clone()),
            parts: prepend_attribution(&header, pending.parts.clone()),
            priority: pending.priority,
            channel_event_id: Some(event.id),
            hop: 0,
        };
        if let Err(err) = self.foreground_inbox.deliver(envelope) {
            pending.enqueued = false;
            let _ = self.state.set_typed(&pending_key, &pending).await;
            return Err(err);
        }
        Ok(())
    }

    /// Processes a [`DataClientFrame`] received over an authenticated [`DataSession`].
    pub async fn handle_data_frame(
        &self,
        session: &DataSession,
        frame: DataClientFrame,
    ) -> Result<()> {
        match frame {
            DataClientFrame::Sync { since_id, limit } => {
                let clamped = usize::try_from(limit)
                    .unwrap_or(self.max_sync_batch)
                    .clamp(1, self.max_sync_batch);
                let mut events = self
                    .events
                    .list_since(
                        Timeline::Channel(session.source_id().as_str()),
                        since_id,
                        clamped.saturating_add(1),
                    )
                    .await?;
                let has_more = events.len() > clamped;
                if has_more {
                    events.truncate(clamped);
                }
                session.send_reliable(DataServerFrame::Sync { events, has_more });
                Ok(())
            }
            DataClientFrame::Send {
                idempotency_key,
                parts,
                source,
                priority,
            } => {
                if source.id != *session.source_id() {
                    return Err(KernelError::Unauthorized(format!(
                        "session '{}' cannot spoof source '{}'",
                        session.source_id(),
                        source.id
                    )));
                }
                if idempotency_key.trim().is_empty() {
                    return Err(KernelError::InvalidArgument(
                        "'idempotency_key' must not be empty".to_owned(),
                    ));
                }
                let _ = self
                    .submit_trigger_inner(
                        priority,
                        source,
                        parts,
                        Some(idempotency_key.clone()),
                        Some((session, idempotency_key)),
                    )
                    .await?;
                Ok(())
            }
            DataClientFrame::Cancel => {
                self.cancel_source_and_abort_foreground(session.source_id())
                    .await;
                Ok(())
            }
        }
    }

    async fn cancel_source_and_abort_foreground(&self, source_id: &SourceId) {
        self.foreground_inbox.purge_source(source_id);

        if let Ok(rows) = self.state.scan(PENDING_CHANNEL_PREFIX, 1024).await {
            for (key, raw) in rows {
                if let Ok(item) = serde_json::from_value::<PendingChannelInput>(raw)
                    && &item.source.id == source_id
                {
                    let _ = self.state.delete(&key).await;
                }
            }
        }

        let token = {
            let slot = self
                .active_foreground_abort
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.as_ref().map(|(_, t)| t.clone())
        };
        if let Some(cancel) = token {
            self.metrics.inc_preempted_steps();
            cancel.cancel();
        }
    }

    /// Authenticates a remote capability provider and registers its [`CapabilityGroup`]s.
    pub fn connect_capability(
        &self,
        token: &str,
        source: &Source,
        groups: Vec<CapabilityGroup>,
    ) -> Result<(CapabilitySession, mpsc::Receiver<CapabilityServerFrame>)> {
        let policy = self.authenticate(token)?;
        if !policy.allow_capability {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks capability-plane permission",
                policy.source_id
            )));
        }
        if policy.source_id != source.id {
            return Err(KernelError::Unauthorized(format!(
                "token bound to '{}' cannot register capabilities as '{}'",
                policy.source_id, source.id
            )));
        }

        let (inbound_tx, inbound_rx) = mpsc::channel(CAPABILITY_CHANNEL_CAPACITY);
        let session = self
            .capabilities
            .register_remote(source, groups, &inbound_tx)?;
        Ok((session, inbound_rx))
    }

    /// Processes an outbound frame from an authenticated remote [`CapabilitySession`].
    pub fn handle_capability_frame(
        &self,
        session: &CapabilitySession,
        frame: CapabilityNodeFrame,
    ) -> Result<bool> {
        match frame {
            CapabilityNodeFrame::Register { .. } => Err(KernelError::InvalidArgument(
                "initial registration must use connect_capability; reconnect to refresh groups"
                    .to_owned(),
            )),
            CapabilityNodeFrame::InvokeProgress { call_id, message } => Ok(self
                .capabilities
                .record_remote_progress(session.source_id(), &call_id, message.as_deref())),
            result @ CapabilityNodeFrame::InvokeResult { .. } => Ok(self
                .capabilities
                .complete_remote_call(session.source_id(), result)),
        }
    }

    fn require_blob_permission(&self, token: &str) -> Result<TokenPolicy> {
        let policy = self.authenticate(token)?;
        if !policy.allow_control && !policy.allow_data && !policy.allow_capability {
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
        if !policy.allow_control {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks control-plane permission",
                policy.source_id
            )));
        }
        Ok(policy)
    }
}

fn validate_challenge_nonce(nonce: &str) -> Result<()> {
    let trimmed = nonce.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(KernelError::InvalidArgument(
            "challenge nonce must be between 1 and 128 characters".to_owned(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(KernelError::InvalidArgument(
            "challenge nonce must not contain control characters".to_owned(),
        ));
    }
    Ok(())
}

fn apply_string_patch(slot: &mut Option<String>, patch: FieldPatch<String>) {
    match patch {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => *slot = None,
        FieldPatch::Set(val) => {
            let trimmed = val.trim();
            *slot = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
    }
}

fn normalize_optional_label(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect())
}

fn slugify_source_segment(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch == '\'' {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(40).collect())
    }
}

fn clean_endpoints(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim().trim_end_matches('/');
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}
