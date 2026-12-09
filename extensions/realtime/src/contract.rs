// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable domain contracts, constants, `DataChannel` envelopes, and JSON Schemas shared
//! across `oms-ext-realtime` (`host`), `om-realtime` (`client`), and external callers.

use std::collections::BTreeMap;
use std::fmt;

use proto::signal::SignalSpec;
use proto::{ControlActionSpec, ControlServiceSpec, SourceId, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;

/// Canonical extension identifier declared in `extension.toml`.
pub const REALTIME_EXTENSION_ID: &str = "realtime";
/// Canonical Control Plane namespace exposed by `om-ext-realtime`.
pub const REALTIME_CONTROL_NAMESPACE: &str = "realtime";
/// Prefix prepended to SFU room names owned by O-Machine (`om-<session_id>`).
pub const ROOM_NAME_PREFIX: &str = "om-";
/// Top-level JSON object key inside `LiveKit` Room Metadata reserved for O-Machine state.
pub const ROOM_METADATA_NAMESPACE: &str = "om";
/// Current schema version of [`RealtimeRoomMetadata`].
pub const ROOM_METADATA_SCHEMA_VERSION: u32 = 1;

/// Canonical Control Plane action (`realtime.status`): operational status snapshot.
pub const CONTROL_STATUS: &str = "status";
/// Canonical Control Plane action (`realtime.test_config`): SFU connectivity & clock-skew probe (`ext.config.test`).
pub const CONTROL_TEST_CONFIG: &str = "test_config";
/// Canonical Control Plane action (`realtime.session.open`): create or idempotently reuse a real-time session.
pub const CONTROL_SESSION_OPEN: &str = "session.open";
/// Canonical Control Plane action (`realtime.session.join`): join a session with a unique multi-window composite identity.
pub const CONTROL_SESSION_JOIN: &str = "session.join";
/// Canonical Control Plane action (`realtime.session.refresh_token`): re-mint a short-lived JWT for an existing participant identity.
pub const CONTROL_SESSION_REFRESH_TOKEN: &str = "session.refresh_token";
/// Canonical Control Plane action (`realtime.session.list`): list sessions with optional filters.
pub const CONTROL_SESSION_LIST: &str = "session.list";
/// Canonical Control Plane action (`realtime.session.get`): fetch one session with optional live SFU track snapshot.
pub const CONTROL_SESSION_GET: &str = "session.get";
/// Canonical Control Plane action (`realtime.session.update`): update low-frequency session metadata and Room Metadata.
pub const CONTROL_SESSION_UPDATE: &str = "session.update";
/// Canonical Control Plane action (`realtime.session.close`): close a session and delete its SFU room idempotently.
pub const CONTROL_SESSION_CLOSE: &str = "session.close";
/// Canonical Control Plane action (`realtime.session.send_data`): inject server-authoritative data into a live room.
pub const CONTROL_SESSION_SEND_DATA: &str = "session.send_data";
/// Canonical Control Plane action (`realtime.track.mute`): mute or unmute a participant's published track without kicking.
pub const CONTROL_TRACK_MUTE: &str = "track.mute";
/// Canonical Control Plane action (`realtime.participant.kick`): evict a participant or whole `SourceId` with `revoke_token_ts`.
pub const CONTROL_PARTICIPANT_KICK: &str = "participant.kick";
/// Canonical Control Plane action (`realtime.floor.acquire`): acquire exclusive Floor Control with CAS `lease_epoch`.
pub const CONTROL_FLOOR_ACQUIRE: &str = "floor.acquire";
/// Canonical Control Plane action (`realtime.floor.renew`): renew an active Floor Control lease.
pub const CONTROL_FLOOR_RENEW: &str = "floor.renew";
/// Canonical Control Plane action (`realtime.floor.release`): release Floor Control back to default owner.
pub const CONTROL_FLOOR_RELEASE: &str = "floor.release";
/// Canonical Control Plane action (`realtime.dispatch.create`): dispatch an external `livekit-agents` worker into a room.
pub const CONTROL_DISPATCH_CREATE: &str = "dispatch.create";
/// Canonical Control Plane action (`realtime.dispatch.list`): list active agent dispatches for a session room.
pub const CONTROL_DISPATCH_LIST: &str = "dispatch.list";
/// Canonical Control Plane action (`realtime.dispatch.delete`): delete an active agent dispatch.
pub const CONTROL_DISPATCH_DELETE: &str = "dispatch.delete";

/// Canonical `SignalBus` custom event emitted when a session opens.
pub const SIGNAL_SESSION_OPENED: &str = "realtime.session.opened";
/// Canonical `SignalBus` custom event emitted when a session closes.
pub const SIGNAL_SESSION_CLOSED: &str = "realtime.session.closed";
/// Canonical `SignalBus` custom event emitted on every Floor Control transition.
pub const SIGNAL_FLOOR_CHANGED: &str = "realtime.floor.changed";
/// Canonical `SignalBus` custom event emitted when a participant is evicted or kicked.
pub const SIGNAL_PARTICIPANT_EVICTED: &str = "realtime.participant.evicted";

/// Declarative `[config]` key: SFU provider kind.
pub const CONFIG_KEY_PROVIDER: &str = "provider";
/// Declarative `[config]` key: public `wss://` (or loopback `ws://`) URL for clients.
pub const CONFIG_KEY_SERVER_URL: &str = "server_url";
/// Declarative `[config]` key: optional internal HTTP(S) URL for server-to-server `RoomService`.
pub const CONFIG_KEY_API_URL: &str = "api_url";
/// Declarative `[config]` key: `LiveKit` API key.
pub const CONFIG_KEY_API_KEY: &str = "api_key";
/// Declarative `[config]` key: `LiveKit` API secret stored in `ext.vault`.
pub const CONFIG_KEY_API_SECRET: &str = "api_secret";
/// Declarative `[config]` key: default `JoinOffer` JWT TTL in seconds.
pub const CONFIG_KEY_TOKEN_TTL_SECS: &str = "token_ttl_secs";
/// Declarative `[config]` key: default SFU `empty_timeout` in seconds.
pub const CONFIG_KEY_DEFAULT_EMPTY_TIMEOUT_SECS: &str = "default_empty_timeout_secs";
/// Declarative `[config]` key: default SFU `departure_timeout` in seconds.
pub const CONFIG_KEY_DEFAULT_DEPARTURE_TIMEOUT_SECS: &str = "default_departure_timeout_secs";
/// Declarative `[config]` key: default maximum session duration in seconds.
pub const CONFIG_KEY_DEFAULT_SESSION_MAX_SECS: &str = "default_session_max_secs";
/// Declarative `[config]` key: default Floor Control lease TTL in seconds.
pub const CONFIG_KEY_DEFAULT_FLOOR_LEASE_SECS: &str = "default_floor_lease_secs";
/// Declarative `[config]` key: periodic `ListRooms` reconciliation interval in seconds.
pub const CONFIG_KEY_RECONCILE_INTERVAL_SECS: &str = "reconcile_interval_secs";

/// Reserved `LiveKit` participant attribute carrying the O-Machine owning `SourceId`.
pub const ATTR_SOURCE_ID: &str = "om.source_id";
/// Reserved `LiveKit` participant attribute carrying the assigned [`RealtimeJoinRole`].
pub const ATTR_ROLE: &str = "om.role";
/// Reserved `LiveKit` participant attribute carrying `"control"` or `"extension"`.
pub const ATTR_ACTOR_KIND: &str = "om.actor_kind";
/// Reserved `LiveKit` participant attribute carrying the O-Machine `session_id`.
pub const ATTR_SESSION_ID: &str = "om.session_id";
/// Reserved attribute prefix that callers cannot overwrite via custom `attributes`.
pub const RESERVED_ATTRIBUTE_PREFIX: &str = "om.";

/// Standardized reliable ordered `DataChannel` topic (control, floor notices, CJK IME, HUD cards).
pub const TOPIC_CONTROL_RELIABLE: &str = "om.ctrl.reliable";
/// Standardized unreliable unordered `DataChannel` topic (high-frequency telemetry & teleop).
pub const TOPIC_REALTIME_LOSSY: &str = "om.rt.lossy";
/// Hard payload cap for reliable `DataChannel` packets (`15 KiB`, respecting `LiveKit`'s 16 KiB frame cap).
pub const MAX_RELIABLE_DATA_BYTES: usize = 15_360;
/// Hard payload cap for lossy `DataChannel` packets (`1_300 B`, below path MTU to avoid fragmentation).
pub const MAX_LOSSY_DATA_BYTES: usize = 1_300;
/// Host-to-SFU clock skew warning threshold (`5_000 ms`).
pub const CLOCK_SKEW_WARN_THRESHOLD_MS: i64 = 5_000;
/// Maximum byte length of `resource_key`.
pub const MAX_RESOURCE_KEY_BYTES: usize = 128;
/// Maximum byte length of `title`.
pub const MAX_TITLE_BYTES: usize = 256;
/// Maximum byte length of serialized custom `metadata` in Room Metadata.
pub const MAX_APP_METADATA_BYTES: usize = 32_768;

/// Convenience result alias for `om-ext-realtime`.
pub type Result<T> = std::result::Result<T, RealtimeError>;

/// Structured domain error for `om-ext-realtime`.
#[derive(Debug, Error)]
pub enum RealtimeError {
    /// Missing or invalid caller input.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Extension is not yet configured with valid SFU credentials.
    #[error("not configured: {0}")]
    NotConfigured(String),
    /// Caller lacks permission for the requested session, participant, or floor action.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// Requested session, participant, resource binding, or dispatch does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Optimistic concurrency, existing `resource_key`, or Floor Control lease conflict.
    #[error("conflict: {0}")]
    Conflict(String),
    /// Upstream SFU provider call failed.
    #[error("provider error: {0}")]
    Provider(String),
    /// O-Machine gateway / state store transport error.
    #[error("transport error: {0}")]
    Transport(String),
    /// Cooperative request cancellation triggered.
    #[error("cancelled: {0}")]
    Cancelled(String),
}

impl RealtimeError {
    /// Stable machine-readable `snake_case` error code mapped to `ExtensionHandlerError`.
    #[inline]
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotConfigured(_) => "not_configured",
            Self::Unauthorized(_) => "unauthorized",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Provider(_) => "provider_error",
            Self::Transport(_) => "transport_error",
            Self::Cancelled(_) => "cancelled",
        }
    }
}

/// Supported real-time SFU provider backend.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeProviderKind {
    /// `LiveKit` SFU (self-hosted `livekit-server` or `LiveKit` Cloud).
    #[default]
    Livekit,
}

impl RealtimeProviderKind {
    /// Canonical lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Livekit => "livekit",
        }
    }

    /// Parses a canonical provider identifier.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "livekit" => Ok(Self::Livekit),
            other => Err(RealtimeError::InvalidArgument(format!(
                "unsupported realtime provider '{other}' (expected 'livekit')"
            ))),
        }
    }
}

impl fmt::Display for RealtimeProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-level domain category of a real-time session.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeSessionKind {
    /// Full-duplex voice or audiovisual AI conversation.
    Voice,
    /// Headless cloud browser Live View & human takeover.
    Browser,
    /// Remote desktop / CUA streaming & takeover.
    Device,
    /// Multi-camera physical robotics telemetry & teleoperation.
    Robot,
    /// General-purpose or third-party real-time session.
    #[default]
    Custom,
}

impl RealtimeSessionKind {
    /// Canonical lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Voice => "voice",
            Self::Browser => "browser",
            Self::Device => "device",
            Self::Robot => "robot",
            Self::Custom => "custom",
        }
    }

    /// Parses a session kind from CLI or RPC input.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "voice" => Ok(Self::Voice),
            "browser" => Ok(Self::Browser),
            "device" => Ok(Self::Device),
            "robot" => Ok(Self::Robot),
            "custom" => Ok(Self::Custom),
            other => Err(RealtimeError::InvalidArgument(format!(
                "invalid session kind '{other}' (expected voice, browser, device, robot, or custom)"
            ))),
        }
    }
}

impl fmt::Display for RealtimeSessionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of a [`RealtimeSessionRecord`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeSessionStatus {
    /// Room is open on the active SFU cluster and accepts joins.
    #[default]
    Active,
    /// Cluster/credentials changed via `ConfigChanged`; existing participants may drain cleanly.
    Draining,
    /// Room is closed on the SFU and no longer accepts joins.
    Closed,
}

impl RealtimeSessionStatus {
    /// Canonical lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Draining => "draining",
            Self::Closed => "closed",
        }
    }
}

impl fmt::Display for RealtimeSessionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Role preset determining default SFU permissions and participant kind on `session.join`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeJoinRole {
    /// Read-only observer (`can_subscribe = true`, `can_publish = false`, `can_publish_data = false`).
    #[default]
    Viewer,
    /// Interactive operator eligible to acquire Floor Control (`can_publish_data` gated by floor).
    Controller,
    /// Media/telemetry producer (`can_publish = true`, `can_publish_data = true`, `can_subscribe = true`).
    Publisher,
    /// Standard full-duplex human participant (`can_subscribe = true`, `can_publish = true`, `can_publish_data = true`).
    Participant,
    /// Automated AI worker (`kind = "agent"`, `agent = true`; never blocks SFU `departure_timeout`).
    Agent,
}

impl RealtimeJoinRole {
    /// Canonical lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Controller => "controller",
            Self::Publisher => "publisher",
            Self::Participant => "participant",
            Self::Agent => "agent",
        }
    }

    /// Parses a role name.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "viewer" => Ok(Self::Viewer),
            "controller" => Ok(Self::Controller),
            "publisher" => Ok(Self::Publisher),
            "participant" => Ok(Self::Participant),
            "agent" => Ok(Self::Agent),
            other => Err(RealtimeError::InvalidArgument(format!(
                "invalid role '{other}' (expected viewer, controller, publisher, participant, or agent)"
            ))),
        }
    }
}

impl fmt::Display for RealtimeJoinRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Fine-grained media publish source allowlist mapped directly to `LiveKit` `canPublishSources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimePublishSource {
    /// Camera video track.
    Camera,
    /// Microphone audio track.
    Microphone,
    /// Screen or browser tab video track.
    ScreenShare,
    /// Screen or tab audio track.
    ScreenShareAudio,
}

impl RealtimePublishSource {
    /// Canonical `LiveKit` `canPublishSources` string identifier.
    #[inline]
    #[must_use]
    pub const fn as_livekit_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::ScreenShare => "screen_share",
            Self::ScreenShareAudio => "screen_share_audio",
        }
    }

    /// Parses a source identifier.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "camera" => Ok(Self::Camera),
            "microphone" => Ok(Self::Microphone),
            "screen_share" => Ok(Self::ScreenShare),
            "screen_share_audio" => Ok(Self::ScreenShareAudio),
            other => Err(RealtimeError::InvalidArgument(format!(
                "invalid publish source '{other}' (expected camera, microphone, screen_share, or screen_share_audio)"
            ))),
        }
    }
}

/// Priority hint attached to declared session tracks for congestion-aware rendering.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeTrackPriority {
    /// Primary control/navigation view (lowest latency, protected under congestion).
    Critical,
    /// Standard media track.
    #[default]
    Normal,
    /// Secondary/overview camera or preview track (preferred candidate for Dynacast downscaling).
    Auxiliary,
}

/// Declarative descriptor of a track expected in a real-time session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeTrackSpec {
    /// Semantic track role (e.g. `"primary_view"`, `"cam_head"`, `"cam_wrist_left"`, `"mic_human"`).
    pub role: String,
    /// Track priority hint.
    #[serde(default)]
    pub priority: RealtimeTrackPriority,
    /// Optional codec guidance (e.g. `"h264_no_bframes"`, `"opus"`, `"vp8"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec_hint: Option<String>,
    /// Whether Dynacast zero-subscriber pause is recommended (`true` by default).
    #[serde(default = "default_true")]
    pub dynacast: bool,
}

const fn default_true() -> bool {
    true
}

/// `DataChannel` delivery reliability class.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeDataDelivery {
    /// Reliable ordered SCTP delivery (`<= 15 KiB`).
    #[default]
    Reliable,
    /// Unreliable unordered SCTP delivery (`<= 1_300 B`, zero `HoL` blocking).
    Lossy,
}

/// Idempotency policy when `realtime.session.open` encounters an active `resource_key`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeIfExistsPolicy {
    /// Reuse the existing active session bound to `resource_key`.
    #[default]
    Reuse,
    /// Return a `conflict` error when an active session already owns `resource_key`.
    Error,
}

/// Mutual-exclusion Floor Control state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeFloorState {
    /// Owning autonomous extension/agent holds exclusive control (human viewers read-only).
    AgentOwned,
    /// One explicit human participant holds exclusive write control (agent actions paused).
    HumanOwned,
    /// No exclusive holder; open or observer-only session.
    #[default]
    Released,
}

impl RealtimeFloorState {
    /// Canonical lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgentOwned => "agent_owned",
            Self::HumanOwned => "human_owned",
            Self::Released => "released",
        }
    }
}

impl fmt::Display for RealtimeFloorState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Authoritative Floor Control lease persisted in [`RealtimeSessionRecord`] and mirrored into
/// `LiveKit` Room Metadata (`om.floor`) for late-joining participants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeFloorLease {
    /// Current floor ownership state.
    pub state: RealtimeFloorState,
    /// Strictly monotonic epoch incremented on every ownership change (never on `renew`).
    pub lease_epoch: u64,
    /// Default fallback state when a temporary human lease releases or expires.
    #[serde(default)]
    pub default_state: RealtimeFloorState,
    /// Owning `SourceId` of the current floor holder, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_source_id: Option<SourceId>,
    /// Exact `LiveKit` `participant_identity` (`<source_id>#<join_id>`) holding the floor, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_participant_identity: Option<String>,
    /// Unix epoch milliseconds when a temporary lease expires (`None` for permanent default state).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    /// Unix epoch milliseconds of the last floor mutation.
    pub updated_at_ms: i64,
}

/// Structured reason why a real-time session closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeCloseReason {
    /// Explicitly closed by session owner or operator.
    ClosedByOwner,
    /// Closed by operator moderation.
    ClosedByOperator,
    /// Exceeded hard `max_duration_secs` limit.
    Expired,
    /// Room vanished from the SFU (empty/departure timeout or external deletion).
    SfuGone,
    /// Owning producer departed when `close_when_owner_leaves = true`.
    OwnerLeft,
    /// Drained and closed after SFU cluster configuration changed.
    ConfigDrain,
}

/// Structured reason why a participant was evicted from a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeEvictionReason {
    /// Triggered automatically by `Signal::TokenRevoked`.
    TokenRevoked,
    /// Explicitly kicked via `realtime.participant.kick`.
    Kicked,
}

/// Optional explicit `LiveKit` agent dispatch requested on `realtime.session.open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeAgentDispatchSpec {
    /// Registered `livekit-agents` worker name.
    pub agent_name: String,
    /// Optional opaque JSON/string initialization metadata passed to the agent job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
}

/// Effective SFU permission set stored alongside each tracked participant join so full
/// `UpdateParticipant` payloads never drop sibling permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct RealtimeParticipantPermissions {
    /// Whether the participant may subscribe to tracks in the room.
    pub can_subscribe: bool,
    /// Whether the participant may publish media tracks.
    pub can_publish: bool,
    /// Whether the participant may publish `DataChannel` packets.
    pub can_publish_data: bool,
    /// Optional explicit media publish source allowlist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_sources: Vec<RealtimePublishSource>,
    /// Whether the participant may update its own metadata/attributes.
    #[serde(default)]
    pub can_update_own_metadata: bool,
    /// Whether the participant is hidden from other room members.
    #[serde(default)]
    pub hidden: bool,
    /// Whether this participant carries `LiveKit` `kind = "agent"` + `agent = true`.
    #[serde(default)]
    pub is_agent: bool,
}

/// Tracked participant join entry inside [`RealtimeSessionRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeTrackedJoin {
    /// Composite `LiveKit` participant identity (`"<source_id>#<join_id>"`).
    pub participant_identity: String,
    /// Authoritative O-Machine `SourceId` (`"ext:<id>"` or operator device `SourceId`).
    pub owner_source_id: SourceId,
    /// Actor kind label (`"control"` or `"extension"`).
    pub actor_kind: String,
    /// Assigned join role preset.
    pub role: RealtimeJoinRole,
    /// Optional display name shown in clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Exact current SFU permissions used to synthesize complete `UpdateParticipant` updates.
    pub permissions: RealtimeParticipantPermissions,
    /// Non-reserved custom participant attributes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    /// Unix epoch milliseconds when this join was created.
    pub joined_at_ms: i64,
    /// Whether this join is the owning producer join (for `close_when_owner_leaves`).
    #[serde(default)]
    pub is_owner_producer: bool,
    /// Whether reconciler has already observed this owner producer connected to the SFU.
    #[serde(default)]
    pub owner_observed_online: bool,
}

/// Durable session record stored in `StateStore` (`session:<session_id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionRecord {
    /// Unique O-Machine session identifier.
    pub session_id: String,
    /// SFU room name (`om-<session_id>`).
    pub room: String,
    /// Owning O-Machine `MachineId` string.
    pub machine_id: String,
    /// SFU provider kind.
    pub provider: RealtimeProviderKind,
    /// Provider cluster fingerprint at creation time (enables safe `ConfigChanged` draining).
    pub cluster_fingerprint: String,
    /// Public SFU WebSocket URL at creation time.
    pub server_url: String,
    /// Session domain category.
    pub kind: RealtimeSessionKind,
    /// Current session lifecycle status.
    pub status: RealtimeSessionStatus,
    /// Authoritative creator `SourceId` (`"ext:<id>"` or operator `SourceId`).
    pub owner_source_id: SourceId,
    /// Optional human-readable session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional caller-scoped idempotency binding key (e.g. `"tab:42"`, `"robot:arm-01"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_key: Option<String>,
    /// Declared track descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<RealtimeTrackSpec>,
    /// Optional low-frequency application metadata mirrored under `om.app_meta`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Authoritative Floor Control lease.
    pub floor: RealtimeFloorLease,
    /// Hard maximum duration in seconds enforced by the reconciler.
    pub max_duration_secs: u64,
    /// Whether the reconciler closes the session once the owning producer departs the SFU.
    #[serde(default)]
    pub close_when_owner_leaves: bool,
    /// Active tracked participant joins indexed by `participant_identity`.
    #[serde(default)]
    pub joins: BTreeMap<String, RealtimeTrackedJoin>,
    /// Recently evicted composite participant identities (`participant_identity -> guard_until_ms`)
    /// retained through max JWT TTL so `SessionReconciler` can re-evict cached-JWT reconnects on
    /// self-hosted OSS `livekit-server` deployments where `revoke_token_ts` is not enforced.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub revoked_joins: BTreeMap<String, i64>,
    /// Unix epoch milliseconds when the session was opened.
    pub created_at_ms: i64,
    /// Unix epoch milliseconds of the most recent mutation.
    pub updated_at_ms: i64,
    /// Unix epoch milliseconds when the session closed, if `Closed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at_ms: Option<i64>,
    /// Close reason when `Closed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<RealtimeCloseReason>,
}

/// Standardized `DataChannel` conventions returned inside every [`RealtimeJoinOffer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDataChannelHints {
    /// Reliable ordered control topic (`"om.ctrl.reliable"`).
    pub reliable_topic: String,
    /// Maximum reliable packet bytes (`15_360`).
    pub max_reliable_bytes: usize,
    /// Unreliable unordered telemetry/teleop topic (`"om.rt.lossy"`).
    pub lossy_topic: String,
    /// Maximum lossy packet bytes (`1_300`).
    pub max_lossy_bytes: usize,
}

impl Default for RealtimeDataChannelHints {
    fn default() -> Self {
        Self {
            reliable_topic: TOPIC_CONTROL_RELIABLE.to_owned(),
            max_reliable_bytes: MAX_RELIABLE_DATA_BYTES,
            lossy_topic: TOPIC_REALTIME_LOSSY.to_owned(),
            max_lossy_bytes: MAX_LOSSY_DATA_BYTES,
        }
    }
}

/// Transport-agnostic room connection offer returned by `session.open` / `session.join`.
///
/// Implements redacted [`fmt::Debug`] so raw JWTs never appear in logs or panic traces.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeJoinOffer {
    /// Transport discriminator (`"livekit"`).
    pub transport: RealtimeProviderKind,
    /// Public SFU WebSocket URL for the client SDK.
    pub url: String,
    /// Target SFU room name.
    pub room: String,
    /// O-Machine session identifier.
    pub session_id: String,
    /// Unique composite participant identity (`"<source_id>#<join_id>"`).
    pub participant_identity: String,
    /// Short-lived signed SFU access token (JWT).
    pub token: String,
    /// Unix epoch milliseconds when `token` expires.
    pub expires_at_ms: i64,
    /// Assigned join role.
    pub role: RealtimeJoinRole,
    /// Current Floor Control snapshot at join time.
    pub floor: RealtimeFloorLease,
    /// Standard room `DataChannel` topic and size conventions.
    pub data_channels: RealtimeDataChannelHints,
}

impl fmt::Debug for RealtimeJoinOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealtimeJoinOffer")
            .field("transport", &self.transport)
            .field("url", &self.url)
            .field("room", &self.room)
            .field("session_id", &self.session_id)
            .field("participant_identity", &self.participant_identity)
            .field("token", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("role", &self.role)
            .field("floor", &self.floor)
            .field("data_channels", &self.data_channels)
            .finish()
    }
}

/// Authoritative O-Machine state mirrored inside `LiveKit` `Room.metadata` under `{"om": ...}` so
/// late-joining clients and non-O-Machine WebRTC workers immediately observe session and floor state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeRoomMetadataEnvelope {
    /// Reserved O-Machine metadata block.
    pub om: RealtimeRoomMetadata,
}

/// Structured O-Machine room metadata persisted inside `LiveKit` `Room.metadata`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeRoomMetadata {
    /// Metadata schema version (`1`).
    pub schema: u32,
    /// Authoritative O-Machine `MachineId` (used by reconciler to scope room ownership).
    pub machine_id: String,
    /// O-Machine session identifier.
    pub session_id: String,
    /// Session domain kind.
    pub kind: RealtimeSessionKind,
    /// Optional resource binding key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_key: Option<String>,
    /// Current authoritative Floor Control snapshot.
    pub floor: RealtimeFloorLease,
    /// Optional caller-supplied low-frequency application metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_meta: Option<Value>,
}

/// Standard reliable `DataChannel` application envelope for `om.ctrl.reliable` (`<= 15 KiB`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeControlEnvelope {
    /// Floor Control epoch required for side-effecting control commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_epoch: Option<u64>,
    /// Monotonic per-sender sequence number.
    pub seq: u64,
    /// Sender wall-clock Unix epoch milliseconds.
    pub ts_ms: i64,
    /// Application message discriminator (e.g. `"input.insert_text"`, `"hud.card"`, `"estop"`).
    pub kind: String,
    /// Structured JSON payload.
    pub payload: Value,
}

/// Standard unreliable `DataChannel` application envelope for `om.rt.lossy` (`<= 1_300 B`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeLossyEnvelope {
    /// Floor Control epoch required for continuous actuation setpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_epoch: Option<u64>,
    /// Monotonic per-sender sequence number (receivers drop `seq <= last_seq`).
    pub seq: u64,
    /// Sender wall-clock Unix epoch milliseconds (receivers drop stale frames).
    pub ts_ms: i64,
    /// Application frame discriminator (e.g. `"mouse.move"`, `"teleop.twist"`, `"imu"`, `"dms.ping"`).
    pub kind: String,
    /// Compact structured payload.
    pub payload: Value,
}

/// Live published media track snapshot merged from SFU `ListParticipants`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeLiveTrack {
    /// SFU-assigned track SID (e.g. `"TR_..."`).
    pub sid: String,
    /// Track name.
    pub name: String,
    /// Track kind (`"audio"`, `"video"`, `"data"`).
    pub kind: String,
    /// Track source (`"camera"`, `"microphone"`, `"screen_share"`, `"screen_share_audio"`, `"unknown"`).
    pub source: String,
    /// Negotiated MIME type when reported (e.g. `"video/h264"`, `"audio/opus"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Whether the track is currently muted.
    pub muted: bool,
    /// Video width in pixels when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Video height in pixels when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Whether Simulcast is active on this track.
    #[serde(default)]
    pub simulcast: bool,
}

/// Live SFU participant snapshot merged when `realtime.session.get(include_live = true)` is called.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeLiveParticipant {
    /// SFU participant SID.
    pub sid: String,
    /// Composite participant identity (`"<source_id>#<join_id>"`).
    pub identity: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// `LiveKit` participant state (`"joining"`, `"joined"`, `"active"`, `"disconnected"`).
    pub state: String,
    /// `LiveKit` participant kind (`"standard"`, `"agent"`, `"ingress"`, `"egress"`, `"sip"`).
    pub kind: String,
    /// Unix epoch seconds when the participant joined the SFU room.
    pub joined_at: i64,
    /// Live participant attributes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    /// Currently published media tracks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<RealtimeLiveTrack>,
}

/// `LiveKit` agent dispatch summary returned by `realtime.dispatch.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDispatchSummary {
    /// SFU-assigned dispatch ID.
    pub dispatch_id: String,
    /// Dispatched agent worker name.
    pub agent_name: String,
    /// Target room name.
    pub room: String,
    /// Initialization metadata passed to the agent worker.
    #[serde(default)]
    pub metadata: String,
}

// ============================================================================
// Control Plane Request & Response DTOs (18 Canonical Actions)
// ============================================================================

/// Response payload for `realtime.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeStatusReport {
    /// Active SFU provider kind.
    pub provider: RealtimeProviderKind,
    /// Whether valid SFU credentials are currently loaded.
    pub configured: bool,
    /// Monotonic host-managed configuration revision.
    pub config_revision: u64,
    /// Public SFU WebSocket URL when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    /// Optional internal `RoomService` API URL override when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// Owning O-Machine `MachineId` string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    /// Number of currently `Active` sessions.
    pub active_sessions: usize,
    /// Number of currently `Draining` sessions from prior cluster configs.
    pub draining_sessions: usize,
    /// Total active tracked joins across active/draining sessions.
    pub tracked_joins: usize,
    /// Unix epoch milliseconds of the last completed reconciliation sweep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reconcile_at_ms: Option<i64>,
    /// Last reconciliation error message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reconcile_error: Option<String>,
}

/// Response payload for `realtime.test_config` (also returned by `ext.config.test`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeConfigTestReport {
    /// `true` when SFU authentication and `ListRooms` succeeded.
    pub ok: bool,
    /// Active provider kind.
    pub provider: RealtimeProviderKind,
    /// Public client URL validated.
    pub server_url: String,
    /// Effective `RoomService` HTTP URL probed.
    pub api_url: String,
    /// Number of live rooms currently visible on the SFU.
    pub live_rooms: usize,
    /// Round-trip probe latency in milliseconds.
    pub latency_ms: u64,
    /// Signed host-minus-SFU clock skew in milliseconds derived from HTTP `Date` header, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_skew_ms: Option<i64>,
    /// `true` when `|clock_skew_ms| > 5_000 ms` (risk of JWT `nbf` 401 rejections).
    pub clock_skew_warning: bool,
    /// Human-readable status summary or diagnostic detail.
    pub message: String,
}

/// Request payload for `realtime.session.open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionOpenRequest {
    /// Session category (`voice`, `browser`, `device`, `robot`, `custom`).
    #[serde(default)]
    pub kind: RealtimeSessionKind,
    /// Optional human-readable session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional caller-scoped idempotency key (e.g. `"tab:42"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_key: Option<String>,
    /// Policy when an active session already owns `resource_key` (default `reuse`).
    #[serde(default)]
    pub if_exists: RealtimeIfExistsPolicy,
    /// Declared track descriptors.
    #[serde(default)]
    pub tracks: Vec<RealtimeTrackSpec>,
    /// Optional low-frequency application metadata mirrored into Room Metadata (`om.app_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Initial Floor Control state (`agent_owned` or `released`; defaults to `released`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_floor: Option<RealtimeFloorState>,
    /// Optional override for SFU `empty_timeout` (seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_timeout_secs: Option<u32>,
    /// Optional override for SFU `departure_timeout` (seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_timeout_secs: Option<u32>,
    /// Optional override for hard server-side maximum duration (seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_secs: Option<u64>,
    /// Optional maximum concurrent participants permitted by the SFU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_participants: Option<u32>,
    /// Optional minimum subscriber playout delay in milliseconds (`LiveKit` `min_playout_delay`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_playout_delay_ms: Option<u32>,
    /// Optional maximum subscriber playout delay in milliseconds (`LiveKit` `max_playout_delay`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_playout_delay_ms: Option<u32>,
    /// Close the session automatically when the owning producer join departs the SFU.
    #[serde(default)]
    pub close_when_owner_leaves: bool,
    /// Optional `livekit-agents` workers to dispatch immediately after opening the room.
    #[serde(default)]
    pub agents: Vec<RealtimeAgentDispatchSpec>,
    /// When `true` (default), also mint an initial producer/participant [`RealtimeJoinOffer`].
    #[serde(default = "default_true")]
    pub join: bool,
    /// Optional role override for the opener's initial join (defaults to `publisher` for extensions, `participant` for operators).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_role: Option<RealtimeJoinRole>,
    /// Optional display name for the opener's initial join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional publish source allowlist for the opener's initial join.
    #[serde(default)]
    pub allowed_sources: Vec<RealtimePublishSource>,
    /// Optional non-reserved participant attributes for the opener's initial join.
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
}

impl Default for RealtimeSessionOpenRequest {
    fn default() -> Self {
        Self {
            kind: RealtimeSessionKind::default(),
            title: None,
            resource_key: None,
            if_exists: RealtimeIfExistsPolicy::default(),
            tracks: Vec::new(),
            metadata: None,
            initial_floor: None,
            empty_timeout_secs: None,
            departure_timeout_secs: None,
            max_duration_secs: None,
            max_participants: None,
            min_playout_delay_ms: None,
            max_playout_delay_ms: None,
            close_when_owner_leaves: false,
            agents: Vec::new(),
            join: true,
            join_role: None,
            display_name: None,
            allowed_sources: Vec::new(),
            attributes: BTreeMap::new(),
        }
    }
}

/// Response payload for `realtime.session.open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionOpenResponse {
    /// Opened or reused session record.
    pub session: RealtimeSessionRecord,
    /// `true` when an existing active `resource_key` session was reused.
    pub reused: bool,
    /// Initial connection offer for the caller when `join = true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_offer: Option<RealtimeJoinOffer>,
    /// Agent dispatches created during open, if requested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dispatches: Vec<RealtimeDispatchSummary>,
}

/// Request payload for `realtime.session.join`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionJoinRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Desired participant role preset.
    #[serde(default)]
    pub role: RealtimeJoinRole,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional fine-grained media publish source allowlist.
    #[serde(default)]
    pub allowed_sources: Vec<RealtimePublishSource>,
    /// Optional custom token TTL override (clamped to `30..=600` seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Optional non-reserved participant attributes (`om.*` rejected).
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
    /// Optional hidden participant flag (for silent observers/recorders).
    #[serde(default)]
    pub hidden: bool,
}

/// Request payload for `realtime.session.refresh_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionRefreshTokenRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Existing composite participant identity owned by the caller (`"<source_id>#<join_id>"`).
    pub participant_identity: String,
    /// Optional token TTL override (`30..=600` seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// Request payload for `realtime.session.list`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionListRequest {
    /// Optional session kind filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<RealtimeSessionKind>,
    /// Optional owner `SourceId` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
    /// Optional `resource_key` filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_key: Option<String>,
    /// Optional status filter (defaults to returning active + draining unless `include_closed = true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RealtimeSessionStatus>,
    /// Include closed historical sessions when `status` is unset.
    #[serde(default)]
    pub include_closed: bool,
}

/// Response payload for `realtime.session.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionListResponse {
    /// Matching sessions ordered newest-first.
    pub sessions: Vec<RealtimeSessionRecord>,
}

/// Request payload for `realtime.session.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionGetRequest {
    /// Target session identifier.
    pub session_id: String,
    /// When `true`, query SFU `ListParticipants` and attach live participant/track snapshots.
    #[serde(default)]
    pub include_live: bool,
}

/// Response payload for `realtime.session.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionGetResponse {
    /// Stored session record.
    pub session: RealtimeSessionRecord,
    /// Live SFU participant and published track snapshots when `include_live = true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_participants: Option<Vec<RealtimeLiveParticipant>>,
}

/// Request payload for `realtime.session.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionUpdateRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Optional new title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional replacement track declarations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Vec<RealtimeTrackSpec>>,
    /// Optional replacement low-frequency `app_meta` mirrored into Room Metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// Response payload for `realtime.session.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionUpdateResponse {
    /// Updated session record.
    pub session: RealtimeSessionRecord,
}

/// Request payload for `realtime.session.close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionCloseRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Optional human-readable close note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response payload for `realtime.session.close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionCloseResponse {
    /// Closed session record.
    pub session: RealtimeSessionRecord,
    /// `true` when the session transitioned from non-closed to `Closed` on this call.
    pub closed_now: bool,
}

/// Request payload for `realtime.session.send_data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionSendDataRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Delivery mode (`reliable` <= 15 KiB, `lossy` <= 1300 B).
    #[serde(default)]
    pub delivery: RealtimeDataDelivery,
    /// `DataChannel` topic (e.g. `"om.ctrl.reliable"`, `"om.rt.lossy"`, or custom domain topic).
    pub topic: String,
    /// Structured JSON payload serialized to compact UTF-8 bytes before transmission.
    pub payload: Value,
    /// Optional target `participant_identity` list (empty broadcasts to the whole room).
    #[serde(default)]
    pub destination_identities: Vec<String>,
}

/// Response payload for `realtime.session.send_data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionSendDataResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Serialized UTF-8 byte length transmitted.
    pub bytes_sent: usize,
}

/// Request payload for `realtime.track.mute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeTrackMuteRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Target composite `participant_identity`.
    pub participant_identity: String,
    /// SFU track SID (from `session.get(include_live = true)`).
    pub track_sid: String,
    /// `true` to mute, `false` to unmute.
    pub muted: bool,
}

/// Response payload for `realtime.track.mute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeTrackMuteResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Updated track metadata returned by the SFU.
    pub track: RealtimeLiveTrack,
}

/// Request payload for `realtime.participant.kick`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeParticipantKickRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Specific composite `participant_identity` to evict (mutually optional with `source_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub participant_identity: Option<String>,
    /// Evict all joins belonging to this `SourceId` inside `session_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// Optional human-readable kick reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response payload for `realtime.participant.kick`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeParticipantKickResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Composite participant identities evicted via `remove_participant(revoke_token_ts)`.
    pub evicted_identities: Vec<String>,
    /// Unix epoch milliseconds recorded at eviction (converted to Unix seconds + 1s for `LiveKit` `revoke_token_ts`).
    pub revoke_token_ts_ms: i64,
    /// Updated Floor Control snapshot (in case the evicted participant held the floor).
    pub floor: RealtimeFloorLease,
}

/// Request payload for `realtime.floor.acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeFloorAcquireRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Composite `participant_identity` acquiring exclusive control.
    pub participant_identity: String,
    /// Optional lease TTL in seconds (`10..=3600`; defaults to `default_floor_lease_secs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_secs: Option<u64>,
    /// Operator-only override to preempt an existing unexpired human holder.
    #[serde(default)]
    pub force: bool,
}

/// Request payload for `realtime.floor.renew`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeFloorRenewRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Expected current `lease_epoch` (prevents renewing after preemption).
    pub lease_epoch: u64,
    /// Optional new TTL in seconds (`10..=3600`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_secs: Option<u64>,
}

/// Request payload for `realtime.floor.release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeFloorReleaseRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Optional expected `lease_epoch` for compare-and-release safety.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_epoch: Option<u64>,
}

/// Response payload shared by `realtime.floor.{acquire, renew, release}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeFloorResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Updated authoritative Floor Control lease.
    pub floor: RealtimeFloorLease,
}

/// Request payload for `realtime.dispatch.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDispatchCreateRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Registered `livekit-agents` worker name.
    pub agent_name: String,
    /// Optional opaque JSON/string initialization metadata passed to the agent worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
}

/// Response payload for `realtime.dispatch.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDispatchCreateResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Newly created dispatch record.
    pub dispatch: RealtimeDispatchSummary,
}

/// Request payload for `realtime.dispatch.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDispatchListRequest {
    /// Target session identifier.
    pub session_id: String,
}

/// Response payload for `realtime.dispatch.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDispatchListResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Active dispatches on the session room.
    pub dispatches: Vec<RealtimeDispatchSummary>,
}

/// Request payload for `realtime.dispatch.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDispatchDeleteRequest {
    /// Target session identifier.
    pub session_id: String,
    /// Dispatch identifier returned by `realtime.dispatch.create` / `list`.
    pub dispatch_id: String,
}

/// Response payload for `realtime.dispatch.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDispatchDeleteResponse {
    /// Target session identifier.
    pub session_id: String,
    /// Deleted dispatch record.
    pub dispatch: RealtimeDispatchSummary,
}

// ============================================================================
// SignalBus Payload DTOs (4 Custom Signals)
// ============================================================================

/// Payload emitted on [`SIGNAL_SESSION_OPENED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionOpenedSignal {
    /// Opened session identifier.
    pub session_id: String,
    /// SFU room name.
    pub room: String,
    /// Session domain kind.
    pub kind: RealtimeSessionKind,
    /// Owning creator `SourceId`.
    pub owner_source_id: SourceId,
    /// Optional human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional resource binding key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_key: Option<String>,
    /// Declared tracks.
    #[serde(default)]
    pub tracks: Vec<RealtimeTrackSpec>,
}

/// Payload emitted on [`SIGNAL_SESSION_CLOSED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeSessionClosedSignal {
    /// Closed session identifier.
    pub session_id: String,
    /// SFU room name.
    pub room: String,
    /// Session domain kind.
    pub kind: RealtimeSessionKind,
    /// Owning creator `SourceId`.
    pub owner_source_id: SourceId,
    /// Structured close reason.
    pub reason: RealtimeCloseReason,
}

/// Payload emitted on [`SIGNAL_FLOOR_CHANGED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeFloorChangedSignal {
    /// Target session identifier.
    pub session_id: String,
    /// SFU room name.
    pub room: String,
    /// Updated Floor Control lease snapshot.
    pub floor: RealtimeFloorLease,
}

/// Payload emitted on [`SIGNAL_PARTICIPANT_EVICTED`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeParticipantEvictedSignal {
    /// Target session identifier.
    pub session_id: String,
    /// SFU room name.
    pub room: String,
    /// Evicted participant's owning `SourceId`.
    pub source_id: SourceId,
    /// Evicted composite `participant_identity`.
    pub participant_identity: String,
    /// Structured eviction reason.
    pub reason: RealtimeEvictionReason,
}

// ============================================================================
// Validation Helpers & Declarative Service / Signal Catalog Specs
// ============================================================================

/// Validates custom non-reserved participant attributes (rejecting `"om.*"` spoofing).
pub fn validate_custom_attributes(attributes: &BTreeMap<String, String>) -> Result<()> {
    for (key, val) in attributes {
        if key.is_empty() || key.len() > 128 {
            return Err(RealtimeError::InvalidArgument(format!(
                "participant attribute key '{key}' must be 1..=128 bytes"
            )));
        }
        if key.starts_with(RESERVED_ATTRIBUTE_PREFIX) {
            return Err(RealtimeError::InvalidArgument(format!(
                "participant attribute key '{key}' uses reserved '{RESERVED_ATTRIBUTE_PREFIX}' prefix"
            )));
        }
        if val.len() > 4_096 {
            return Err(RealtimeError::InvalidArgument(format!(
                "participant attribute '{key}' value exceeds 4096 bytes"
            )));
        }
    }
    Ok(())
}

/// Validates an optional `resource_key` identifier.
pub fn validate_resource_key(key: &str) -> Result<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_RESOURCE_KEY_BYTES {
        return Err(RealtimeError::InvalidArgument(format!(
            "resource_key must be 1..={MAX_RESOURCE_KEY_BYTES} bytes"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(RealtimeError::InvalidArgument(
            "resource_key must not contain control characters".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Computes the canonical default SFU permissions for a [`RealtimeJoinRole`].
#[must_use]
pub fn default_permissions_for_role(
    role: RealtimeJoinRole,
    allowed_sources: Vec<RealtimePublishSource>,
    hidden: bool,
) -> RealtimeParticipantPermissions {
    match role {
        RealtimeJoinRole::Viewer | RealtimeJoinRole::Controller => RealtimeParticipantPermissions {
            can_subscribe: true,
            can_publish: false,
            can_publish_data: false,
            allowed_sources: Vec::new(),
            can_update_own_metadata: false,
            hidden,
            is_agent: false,
        },
        RealtimeJoinRole::Publisher | RealtimeJoinRole::Participant => {
            RealtimeParticipantPermissions {
                can_subscribe: true,
                can_publish: true,
                can_publish_data: true,
                allowed_sources,
                can_update_own_metadata: false,
                hidden,
                is_agent: false,
            }
        }
        RealtimeJoinRole::Agent => RealtimeParticipantPermissions {
            can_subscribe: true,
            can_publish: true,
            can_publish_data: true,
            allowed_sources,
            can_update_own_metadata: true,
            hidden,
            is_agent: true,
        },
    }
}

/// Builds the complete `ControlServiceSpec` published on `WS /v1/extension` (`control.list`).
#[must_use]
pub fn control_service_spec() -> ControlServiceSpec {
    ControlServiceSpec {
        namespace: REALTIME_CONTROL_NAMESPACE.to_owned(),
        interface: Some(REALTIME_CONTROL_NAMESPACE.to_owned()),
        description: Some(
            "Real-time WebRTC SFU session broker, Floor Control lease arbiter, server data injector, and LiveKit AgentDispatch coordinator"
                .to_owned(),
        ),
        actions: vec![
            action_spec(CONTROL_STATUS, "Return active provider health, config revision, session/join counts, and reconciler status", json!({"type": "object"})),
            action_spec(CONTROL_TEST_CONFIG, "Probe SFU connectivity, credentials, and host-to-SFU clock skew", json!({"type": "object"})),
            action_spec(CONTROL_SESSION_OPEN, "Explicitly create (or idempotently reuse via resource_key) a real-time SFU session", json!({"type": "object", "properties": {"kind": {"type": "string"}, "title": {"type": "string"}, "resource_key": {"type": "string"}, "if_exists": {"type": "string", "enum": ["reuse", "error"]}}})),
            action_spec(CONTROL_SESSION_JOIN, "Join an active session with a multi-window composite identity and least-privilege JoinOffer", json!({"type": "object", "required": ["session_id"], "properties": {"session_id": {"type": "string"}, "role": {"type": "string"}}})),
            action_spec(CONTROL_SESSION_REFRESH_TOKEN, "Re-mint a short-lived JWT in place for an existing participant_identity owned by the caller", json!({"type": "object", "required": ["session_id", "participant_identity"]})),
            action_spec(CONTROL_SESSION_LIST, "List real-time sessions filtered by kind, owner, resource_key, or status", json!({"type": "object"})),
            action_spec(CONTROL_SESSION_GET, "Inspect one session record with optional live SFU participant and track snapshot (include_live)", json!({"type": "object", "required": ["session_id"], "properties": {"session_id": {"type": "string"}, "include_live": {"type": "boolean"}}})),
            action_spec(CONTROL_SESSION_UPDATE, "Update low-frequency title, track declarations, or app metadata and mirror to Room Metadata", json!({"type": "object", "required": ["session_id"]})),
            action_spec(CONTROL_SESSION_CLOSE, "Close a session and delete its SFU room idempotently", json!({"type": "object", "required": ["session_id"]})),
            action_spec(CONTROL_SESSION_SEND_DATA, "Inject a server-authoritative DataChannel message (<=15 KiB reliable / <=1300 B lossy) without a WebRTC client", json!({"type": "object", "required": ["session_id", "topic", "payload"], "properties": {"session_id": {"type": "string"}, "delivery": {"type": "string", "enum": ["reliable", "lossy"]}, "topic": {"type": "string"}, "payload": {}, "destination_identities": {"type": "array", "items": {"type": "string"}}}})),
            action_spec(CONTROL_TRACK_MUTE, "Mute or unmute a participant's published track without kicking the participant", json!({"type": "object", "required": ["session_id", "participant_identity", "track_sid", "muted"]})),
            action_spec(CONTROL_PARTICIPANT_KICK, "Evict a participant or all joins of a SourceId using revoke_token_ts to invalidate prior JWTs", json!({"type": "object", "required": ["session_id"]})),
            action_spec(CONTROL_FLOOR_ACQUIRE, "Atomically acquire exclusive Floor Control via CAS, updating SFU permissions and Room Metadata", json!({"type": "object", "required": ["session_id", "participant_identity"]})),
            action_spec(CONTROL_FLOOR_RENEW, "Extend TTL of an active Floor Control lease matching lease_epoch", json!({"type": "object", "required": ["session_id", "lease_epoch"]})),
            action_spec(CONTROL_FLOOR_RELEASE, "Release Floor Control back to the session default owner and revoke human data write permission", json!({"type": "object", "required": ["session_id"]})),
            action_spec(CONTROL_DISPATCH_CREATE, "Dispatch an external livekit-agents worker into the session room", json!({"type": "object", "required": ["session_id", "agent_name"]})),
            action_spec(CONTROL_DISPATCH_LIST, "List active livekit-agents dispatches for the session room", json!({"type": "object", "required": ["session_id"]})),
            action_spec(CONTROL_DISPATCH_DELETE, "Delete an active livekit-agents dispatch from the session room", json!({"type": "object", "required": ["session_id", "dispatch_id"]})),
        ],
    }
}

fn action_spec(name: &str, description: &str, input_schema: Value) -> ControlActionSpec {
    ControlActionSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: Some(input_schema),
    }
}

/// Builds the declarative custom [`SignalSpec`] catalog published on `WS /v1/extension` (`signal.list`).
#[must_use]
pub fn signal_specs() -> Vec<SignalSpec> {
    vec![
        SignalSpec::new(SIGNAL_SESSION_OPENED)
            .with_description("Emitted when a real-time SFU session is opened")
            .with_payload_schema(json!({
                "type": "object",
                "required": ["session_id", "room", "kind", "owner_source_id"]
            })),
        SignalSpec::new(SIGNAL_SESSION_CLOSED)
            .with_description("Emitted when a real-time SFU session closes or is reaped")
            .with_payload_schema(json!({
                "type": "object",
                "required": ["session_id", "room", "kind", "owner_source_id", "reason"]
            })),
        SignalSpec::new(SIGNAL_FLOOR_CHANGED)
            .with_description("Emitted on every Floor Control ownership transition or lease expiry")
            .with_payload_schema(json!({
                "type": "object",
                "required": ["session_id", "room", "floor"]
            })),
        SignalSpec::new(SIGNAL_PARTICIPANT_EVICTED)
            .with_description(
                "Emitted when a participant is evicted by TokenRevoked or explicit kick",
            )
            .with_payload_schema(json!({
                "type": "object",
                "required": ["session_id", "room", "source_id", "participant_identity", "reason"]
            })),
    ]
}
