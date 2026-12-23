// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified official Rust SDK for O-Machine clients, bidirectional extensions / device nodes,
//! `oms`-supervised daemons, and `om-<id>` companion CLIs — zero dependency on `kernel`.
//!
//! Composable orthogonal features:
//! - Always available: [`proto`] re-export.
//! - `client` (default): [`OMachineClient`], [`DataConnection`], [`ResilientDataConnection`],
//!   [`SignalConnection`], [`ResilientSignalConnection`], all 17 typed Control Plane API
//!   sub-clients, [`GatewayError`], [`Result`], [`CancelToken`], and [`normalize_endpoint_url`] —
//!   suitable for `om`, desktop/mobile apps, scripts, and FFI.
//! - `ext` (implies `client`): [`ext`] module plus [`ExtensionClient`], [`ExtensionHandler`],
//!   [`ExtensionCallContext`], [`ExtensionSignalContext`], [`ExtensionHandlerError`],
//!   [`ExtensionClientConfig`], and low-level [`ExtensionConnection`] /
//!   [`ResilientExtensionConnection`] — zero `clap`, zero `tracing-subscriber`, zero `host`.
//! - `ext-daemon` (implies `ext`): [`daemon`] bootstrap for `oms`-supervised extension daemons
//!   (`OMACHINE_EXT_*` loading, `RUST_LOG` stderr tracing, `SIGINT`/`SIGTERM` lifecycle).
//! - `ext-cli` (implies `client`): [`cli`] companion CLI helpers (`ExtensionCliTarget`,
//!   `CLI_ENV_SPECS`, `print_cli_error`) for `om-<id>` external subcommands.

pub use proto;
pub use proto::{
    AttachmentCategory, CapabilityOutput, Presentation, PresentationDocument, PresentationFormats,
};

#[cfg(feature = "client")]
pub use gateway::protocol::{
    ByteRange, normalize_direct_endpoint_url, normalize_endpoint_url, normalize_http_base_url,
};
#[cfg(feature = "client")]
pub use gateway::{
    AgentExposure, BlobChunk, BlobDisposition, BlobInspection, BlobPresignReceipt,
    BlobPresignRequest, BlobPreview, BlobSweepReport, BlobUploadReceipt, BlobsApi, BotPatch,
    BotPolicy, BotPolicyLayer, BotPolicyPatch, BotSpawnRequest, BotTalkReceipt, BotTalkRequest,
    BotsApi, CancelToken, CapabilityGroupSummary, CapabilitySelector, CapabilitySnapshot,
    CatalogModelSummary, CatalogProviderSummary, CatalogRefreshResult, ChannelLedgerSummary,
    ClientConfig, CodecKind, ConfigApi, ConfigApplyAction, ConfigCondition, ConfigEvaluation,
    ConfigFieldSpec, ConfigFieldType, ConfigReloadMode, ConfigSuggestionSource,
    ConnectionTransport, ControlActionSpec, ControlCallMeta, ControlListRequest, ControlListScope,
    ControlServiceSpec, ControlServiceSummary, CreatePairingRequest, CreateTokenRequest,
    CreatedPairingTicket, CreatedToken, DataConnection, DataEvent, DoctorCheck, DoctorReport,
    DoctorStatus, DraftProviderProbe, EndpointTransport, EventAppendReceipt, EventAppendRequest,
    EventAppendRole, EventGetRequest, EventGetResponse, EventPage, EventSearchPage,
    EventSearchRequest, ExtensionConfigPatchRequest, ExtensionConfigPatchResult,
    ExtensionConfigSchema, ExtensionConfigSnapshot, ExtensionConfigTestRequest,
    ExtensionConfigTestResult, ExtensionConfigView, ExtensionManagement, ExtensionsApi,
    GatewayError, HOST_CONTROL_NAMESPACE, HealthStatus, HookSelector, HostApi,
    IGNORED_SKILL_ENTRIES, IROH_ALPN, IdentityApi, IdentitySignRequest, IdentitySignature,
    IdentityUpdateHook, InferenceApi, InferenceGenerateRequest, InferenceGenerateResult,
    InferenceTarget, IrohEndpointUri, IrohRelayMode, LocalSkillFile, MOUNT_POLICY_LAYER,
    ModelOverride, ModelPricing, ModelSlot, ModelSnapshot, OMachineClient,
    ORACLE_CONTROL_NAMESPACE, OracleApi, OracleProbeRequest, PairOptions, PairedClient, PairingApi,
    PolicyRule, ProbeReport, ProviderDeleteResult, ProviderDetail, ProviderOrigin,
    ProviderPutRequest, ProviderPutResult, ProviderResetResult, ProviderSummary, ReasoningEffort,
    ReconnectPolicy, RemoteSkillSpec, ResilientDataConnection, ResilientSignalConnection,
    ResolvedSkillMetadata, Result, RotateTokenRequest, RotatedToken, RouteDeleteResult,
    RoutePutRequest, RoutePutResult, RouteResetResult, RouteSummary, RouteTarget, RuntimeApi,
    RuntimeChangeKind, SecretFieldStatus, SecretsApi, SignalConnection, SignalEmitReceipt,
    SignalEmitRequest, SignalSpec, SignalStreamEvent, SignalSummary, SignalsApi, SkillFile,
    SkillFrontmatter, SkillListResponse, SkillPutFile, SkillPutRequest, SkillPutTreeOutcome,
    SkillRecord, SkillSelector, SkillSummary, SkillsApi, SlotSelector, SlotsApi, StateApi,
    StateEntry, StateScanPage, StatusSnapshot, SurfaceCapabilitySummary, SurfaceSlotSummary,
    TelemetryApi, TimelineApi, TimelineCompactReceipt, TimelineCompactRequest,
    TimelineContextSnapshot, TimelineSubmitReceipt, TimelineSubmitRequest, TimelineSurfaceSnapshot,
    TokenRevocationReason, TokenWhoami, TokensApi, WireProtocol, classify_endpoint_transport,
    infer_skill_name_from_path, is_iroh_endpoint, is_secure_or_loopback_endpoint,
    parse_skill_frontmatter, resolve_skill_metadata,
};

#[cfg(feature = "client")]
pub mod registry;

#[cfg(feature = "client")]
pub use registry::{DEFAULT_REGISTRY_URL, RegistryClient};

#[cfg(feature = "ext")]
pub mod ext;

#[cfg(feature = "ext")]
pub use ext::{
    ExtensionCallContext, ExtensionClient, ExtensionClientConfig, ExtensionHandler,
    ExtensionHandlerError, ExtensionSignalContext, LiveExtensionConfig,
};
#[cfg(feature = "ext")]
pub use gateway::{
    ExtensionConnection, ExtensionEvent, ExtensionSender, ResilientExtensionConnection,
};

#[cfg(feature = "ext-daemon")]
pub mod daemon;

#[cfg(feature = "ext-cli")]
pub mod cli;
