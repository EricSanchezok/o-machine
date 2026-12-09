// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Vendor-neutral [`RealtimeProvider`] abstraction isolating `om-ext-realtime` domain logic from
//! any specific upstream SFU implementation (`LiveKitProvider` via official pure-Rust
//! `livekit-api`, future Cloudflare Realtime / `MoQ` relays, or deterministic unit test doubles).

pub(crate) mod livekit;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use sdk::CancelToken;

use crate::config::RealtimeRuntimeConfig;
use crate::contract::{
    RealtimeDataDelivery, RealtimeDispatchSummary, RealtimeError, RealtimeLiveParticipant,
    RealtimeLiveTrack, RealtimeParticipantPermissions, RealtimeProviderKind, Result,
};

/// Result of probing SFU connectivity, credentials, and host-to-SFU clock skew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProbeResult {
    /// Number of live rooms reported by the SFU.
    pub live_rooms: usize,
    /// Round-trip probe latency in milliseconds.
    pub latency_ms: u64,
    /// Host UTC minus SFU HTTP `Date` header in milliseconds when reported.
    pub clock_skew_ms: Option<i64>,
}

/// Summary of one live SFU room returned by `create_room` / `list_rooms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRoomInfo {
    /// SFU room SID.
    pub sid: String,
    /// Room name (`om-<session_id>`).
    pub name: String,
    /// Raw room metadata JSON string.
    pub metadata: String,
    /// Current connected participant count reported by the SFU.
    pub num_participants: u32,
    /// Unix epoch seconds when the SFU created the room.
    pub creation_time: i64,
}

/// Parameters for explicit SFU room creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRoomSpec {
    /// Room name (`om-<session_id>`).
    pub name: String,
    /// Initial `om` room metadata JSON string.
    pub metadata: String,
    /// Empty room timeout in seconds.
    pub empty_timeout_secs: u32,
    /// Post-departure room timeout in seconds.
    pub departure_timeout_secs: u32,
    /// Optional maximum concurrent participant cap (`0` = SFU default).
    pub max_participants: u32,
    /// Optional minimum subscriber playout delay in milliseconds.
    pub min_playout_delay_ms: Option<u32>,
    /// Optional maximum subscriber playout delay in milliseconds.
    pub max_playout_delay_ms: Option<u32>,
}

/// Parameters for updating a connected participant on the SFU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParticipantUpdateSpec {
    /// Complete replacement SFU permission set (never partial, avoiding accidental zeroing).
    pub permissions: RealtimeParticipantPermissions,
    /// Optional attribute additions/updates (empty value deletes key in `LiveKit`).
    pub attributes: BTreeMap<String, String>,
    /// Optional updated display name (empty string keeps existing name).
    pub display_name: Option<String>,
}

/// Parameters for signing a short-lived SFU join token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintTokenSpec {
    /// Target SFU room name.
    pub room: String,
    /// Unique composite participant identity (`"<source_id>#<join_id>"`).
    pub participant_identity: String,
    /// Optional display name.
    pub display_name: Option<String>,
    /// Complete explicit SFU permissions (every boolean explicitly set).
    pub permissions: RealtimeParticipantPermissions,
    /// Combined `om.*` reserved + custom participant attributes.
    pub attributes: BTreeMap<String, String>,
    /// Token TTL in seconds.
    pub ttl_secs: u64,
}

/// Signed token bundle returned by [`RealtimeProvider::mint_join_token`].
///
/// Implements manual redacted [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq)]
pub struct MintedToken {
    /// Signed SFU access JWT.
    pub token: String,
    /// Unix epoch milliseconds when `token` expires.
    pub expires_at_ms: i64,
}

impl fmt::Debug for MintedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MintedToken")
            .field("token", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// Pluggable factory constructing a [`RealtimeProvider`] from validated [`RealtimeRuntimeConfig`].
pub type ProviderFactory =
    Arc<dyn Fn(&RealtimeRuntimeConfig) -> Result<Arc<dyn RealtimeProvider>> + Send + Sync>;

/// Default production provider factory constructing [`livekit::LiveKitProvider`].
#[must_use]
pub fn default_provider_factory() -> ProviderFactory {
    Arc::new(|cfg| {
        let provider = livekit::LiveKitProvider::from_config(cfg)?;
        Ok(Arc::new(provider))
    })
}

/// Vendor-neutral SFU control plane abstraction.
#[async_trait]
pub trait RealtimeProvider: Send + Sync {
    /// Returns the provider kind discriminator (`"livekit"`).
    fn provider_kind(&self) -> RealtimeProviderKind;

    /// Returns the cluster fingerprint identifying this provider's endpoint + key pair.
    fn cluster_fingerprint(&self) -> &str;

    /// Returns the public WebSocket URL advertised to clients in `JoinOffer`.
    fn server_url(&self) -> &str;

    /// Returns the effective `RoomService` HTTP(S) base URL.
    fn api_url(&self) -> &str;

    /// Probes SFU connectivity, credentials, and host-to-SFU clock skew.
    async fn probe(&self, cancel: &CancelToken) -> Result<ProviderProbeResult>;

    /// Explicitly creates a room on the SFU (`room.auto_create: false` compatible).
    async fn create_room(
        &self,
        spec: &CreateRoomSpec,
        cancel: &CancelToken,
    ) -> Result<ProviderRoomInfo>;

    /// Lists live SFU rooms (optionally filtered by room names).
    async fn list_rooms(
        &self,
        names: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<Vec<ProviderRoomInfo>>;

    /// Deletes a room on the SFU (`NOT_FOUND` treated as idempotent `Ok(())`).
    async fn delete_room(&self, room: &str, cancel: &CancelToken) -> Result<()>;

    /// Replaces the SFU room metadata JSON string.
    async fn update_room_metadata(
        &self,
        room: &str,
        metadata: &str,
        cancel: &CancelToken,
    ) -> Result<()>;

    /// Lists currently connected participants and their published tracks in `room`.
    async fn list_participants(
        &self,
        room: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<RealtimeLiveParticipant>>;

    /// Atomically replaces a participant's SFU permissions and merges attributes.
    async fn update_participant(
        &self,
        room: &str,
        identity: &str,
        update: &ParticipantUpdateSpec,
        cancel: &CancelToken,
    ) -> Result<()>;

    /// Removes a participant from `room`. When `revoke_token_ts_ms` is `Some(ts_ms)`, invalidates
    /// tokens issued before that cutoff (`revoke_token_ts`); when `None`, disconnects gracefully
    /// without token revocation (`NOT_FOUND` treated as idempotent `Ok(())`).
    async fn remove_participant(
        &self,
        room: &str,
        identity: &str,
        revoke_token_ts_ms: Option<i64>,
        cancel: &CancelToken,
    ) -> Result<()>;

    /// Mutes or unmutes a published track without disconnecting the participant.
    async fn mute_published_track(
        &self,
        room: &str,
        identity: &str,
        track_sid: &str,
        muted: bool,
        cancel: &CancelToken,
    ) -> Result<RealtimeLiveTrack>;

    /// Injects a server-authoritative `DataChannel` packet into `room`.
    async fn send_data(
        &self,
        room: &str,
        data: Vec<u8>,
        delivery: RealtimeDataDelivery,
        topic: Option<String>,
        destinations: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<()>;

    /// Explicitly dispatches an external `livekit-agents` worker into `room`.
    async fn create_dispatch(
        &self,
        room: &str,
        agent_name: &str,
        metadata: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<RealtimeDispatchSummary>;

    /// Lists active agent dispatches for `room`.
    async fn list_dispatches(
        &self,
        room: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<RealtimeDispatchSummary>>;

    /// Deletes an active agent dispatch from `room`.
    async fn delete_dispatch(
        &self,
        room: &str,
        dispatch_id: &str,
        cancel: &CancelToken,
    ) -> Result<RealtimeDispatchSummary>;

    /// Signs a short-lived participant join JWT locally using provider credentials.
    fn mint_join_token(&self, spec: &MintTokenSpec, now_ms: i64) -> Result<MintedToken>;
}

/// Validates that `cfg` is completely configured before constructing a provider.
pub(crate) fn require_configured_fields(
    cfg: &RealtimeRuntimeConfig,
) -> Result<(String, String, String, String)> {
    let server_url = cfg
        .server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RealtimeError::NotConfigured("missing 'server_url'".to_owned()))?
        .to_owned();
    let api_url = cfg
        .effective_api_url()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RealtimeError::NotConfigured("missing effective 'api_url'".to_owned()))?;
    let api_key = cfg
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RealtimeError::NotConfigured("missing 'api_key'".to_owned()))?
        .to_owned();
    let api_secret = cfg
        .api_secret
        .as_ref()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RealtimeError::NotConfigured("missing 'api_secret'".to_owned()))?;
    Ok((server_url, api_url, api_key, api_secret))
}
