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

#[cfg(feature = "server")]
pub mod server;

#[cfg(feature = "client")]
pub mod client;

pub use codec::{CodecKind, GzipJsonCodec, JsonCodec, WireCodec, WirePayload};
pub use error::{GatewayError, Result};

#[cfg(any(feature = "server", feature = "client"))]
pub use proto::cancel::CancelToken;

#[cfg(feature = "server")]
pub use server::{GatewayServer, ServerConfig};

#[cfg(feature = "client")]
pub use client::{
    BlobSweepReport, BlobUploadReceipt, BlobsApi, BotPatch, BotPolicy, BotPolicyLayer,
    BotPolicyPatch, BotSpawnRequest, BotTalkRequest, BotsApi, CapabilitySelector,
    CapabilitySnapshot, ClientConfig, ConfigApi, CreatePairingRequest, CreatedPairingTicket,
    DataConnection, DataEvent, EventPage, ExtensionConnection, ExtensionEvent, ExtensionSender,
    ExtensionsApi, HealthStatus, HookSelector, IGNORED_SKILL_ENTRIES, IdentityApi,
    IdentitySignRequest, IdentitySignature, InferenceApi, InferenceGenerateRequest,
    InferenceGenerateResult, LocalSkillFile, MOUNT_POLICY_LAYER, OMachineClient, PairOptions,
    PairedClient, PairingApi, PolicyRule, ReconnectPolicy, RemoteSkillSpec,
    ResilientDataConnection, ResilientExtensionConnection, ResolvedSkillMetadata, RuntimeApi,
    SecretsApi, SkillFile, SkillFrontmatter, SkillListResponse, SkillPutFile, SkillPutRequest,
    SkillPutTreeOutcome, SkillRecord, SkillSelector, SkillSummary, SkillsApi, SlotSelector,
    SlotsApi, StateApi, StateEntry, StateScanPage, StatusSnapshot, TelemetryApi, TimelineApi,
    TimelineSubmitReceipt, TimelineSubmitRequest, TokensApi, infer_skill_name_from_path,
    parse_skill_frontmatter, resolve_skill_metadata,
};
