// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane HTTP/WebSocket transport server, low-level async client transport, and
//! extensible wire codec pipeline for O-Machine.
//!
//! Feature-gated cleanly into:
//! - Always available: [`codec`], [`protocol`], [`error`]
//! - `server` feature: [`server`] (`axum 0.8` three-plane server with `TCP_NODELAY`, Ping/Pong
//!   dead-peer eviction, RFC 9110 `Range` blob streaming, and graceful shutdown)
//! - `client` feature: [`client`] (low-level symmetric HTTP/WS transport primitives:
//!   `OMachineClient`, `DataConnection`, `ResilientDataConnection`, `ExtensionConnection`,
//!   `ResilientExtensionConnection`, and Control Plane API clients — consumed through `crates/sdk`)

pub mod codec;
pub mod error;
pub mod protocol;

#[cfg(any(feature = "iroh-server", feature = "iroh-client"))]
mod iroh_io;

#[cfg(feature = "server")]
pub mod server;

#[cfg(feature = "client")]
pub mod client;

pub use codec::{CodecKind, GzipJsonCodec, JsonCodec, WireCodec, WirePayload};
pub use error::{GatewayError, Result};
#[cfg(any(feature = "iroh-server", feature = "iroh-client"))]
pub use iroh_io::{
    build_iroh_relay_mode, format_iroh_endpoint_uri, format_iroh_endpoint_uri_from_addr,
};
pub use proto::{
    ConnectionTransport, EndpointTransport, IROH_ALPN, IrohEndpointUri, IrohRelayMode,
    Presentation, PresentationDocument, PresentationFormats, classify_endpoint_transport,
    is_iroh_endpoint,
};
pub use protocol::{
    BlobPreview, IpNet, is_secure_or_loopback_endpoint, parse_ip_net, resolve_client_ip_from_xff,
    resolve_client_ip_from_xff_bytes,
};

#[cfg(any(feature = "server", feature = "client"))]
pub use proto::cancel::CancelToken;

#[cfg(feature = "server")]
pub use server::{
    DEFAULT_AUTH_FAILURES_PER_MIN, DEFAULT_GLOBAL_MULTIPLIER, DEFAULT_IDENTITY_PER_MIN,
    DEFAULT_MAX_WS_CONNECTIONS, DEFAULT_PAIR_REDEEM_PER_MIN, GatewayServer, RateLimitBucket,
    RateLimitConfig, RateLimiter, ServerConfig,
};

#[cfg(feature = "client")]
pub use client::{
    AgentExposure, BlobChunk, BlobDisposition, BlobInspection, BlobPresignReceipt,
    BlobPresignRequest, BlobSweepReport, BlobUploadReceipt, BlobsApi, BotPatch, BotPolicy,
    BotPolicyLayer, BotPolicyPatch, BotSpawnRequest, BotTalkReceipt, BotTalkRequest, BotsApi,
    CapabilityGroupSummary, CapabilitySelector, CapabilitySnapshot, CatalogModelSummary,
    CatalogProviderSummary, CatalogRefreshResult, ChannelLedgerSummary, ClientConfig, ConfigApi,
    ConfigApplyAction, ConfigCondition, ConfigEvaluation, ConfigFieldSpec, ConfigFieldType,
    ConfigReloadMode, ConfigSuggestionSource, ControlActionSpec, ControlCallMeta,
    ControlListRequest, ControlListScope, ControlServiceSpec, ControlServiceSummary,
    CreatePairingRequest, CreateTokenRequest, CreatedPairingTicket, CreatedToken, DataConnection,
    DataEvent, DoctorCheck, DoctorReport, DoctorStatus, DraftProviderProbe, EventAppendReceipt,
    EventAppendRequest, EventAppendRole, EventGetRequest, EventGetResponse, EventPage,
    EventSearchPage, EventSearchRequest, ExtensionConfigPatchRequest, ExtensionConfigPatchResult,
    ExtensionConfigSchema, ExtensionConfigSnapshot, ExtensionConfigTestRequest,
    ExtensionConfigTestResult, ExtensionConfigView, ExtensionConnection, ExtensionEvent,
    ExtensionManagement, ExtensionSender, ExtensionsApi, HOST_CONTROL_NAMESPACE, HealthStatus,
    HookSelector, HostApi, IGNORED_SKILL_ENTRIES, IdentityApi, IdentitySignRequest,
    IdentitySignature, IdentityUpdateHook, InferenceApi, InferenceGenerateRequest,
    InferenceGenerateResult, InferenceTarget, LocalSkillFile, MOUNT_POLICY_LAYER, ModelOverride,
    ModelPricing, ModelSlot, ModelSnapshot, OMachineClient, ORACLE_CONTROL_NAMESPACE, OracleApi,
    OracleProbeRequest, PairOptions, PairedClient, PairingApi, PolicyRule, ProbeReport,
    ProviderDeleteResult, ProviderDetail, ProviderOrigin, ProviderPutRequest, ProviderPutResult,
    ProviderResetResult, ProviderSummary, ReasoningEffort, ReconnectPolicy, RemoteSkillSpec,
    ResilientDataConnection, ResilientExtensionConnection, ResilientSignalConnection,
    ResolvedSkillMetadata, RotateTokenRequest, RotatedToken, RouteDeleteResult, RoutePutRequest,
    RoutePutResult, RouteResetResult, RouteSummary, RouteTarget, RuntimeApi, RuntimeChangeKind,
    SecretFieldStatus, SecretsApi, SignalConnection, SignalEmitReceipt, SignalEmitRequest,
    SignalSpec, SignalStreamEvent, SignalSummary, SignalsApi, SkillFile, SkillFrontmatter,
    SkillListResponse, SkillPutFile, SkillPutRequest, SkillPutTreeOutcome, SkillRecord,
    SkillSelector, SkillSummary, SkillsApi, SlotSelector, SlotsApi, StateApi, StateEntry,
    StateScanPage, StatusSnapshot, SurfaceCapabilitySummary, SurfaceSlotSummary, TelemetryApi,
    TimelineApi, TimelineCompactReceipt, TimelineCompactRequest, TimelineContextSnapshot,
    TimelineSubmitReceipt, TimelineSubmitRequest, TimelineSurfaceSnapshot, TokenRevocationReason,
    TokenWhoami, TokensApi, WireProtocol, infer_skill_name_from_path, parse_skill_frontmatter,
    resolve_skill_metadata,
};
