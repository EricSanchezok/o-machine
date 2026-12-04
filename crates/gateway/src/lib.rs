// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-plane HTTP/WebSocket transport server, reusable full-platform Rust client SDK, and
//! extensible wire codec pipeline for O-Machine.
//!
//! Feature-gated cleanly into:
//! - Always available: [`codec`], [`protocol`], [`error`]
//! - `server` feature: [`server`] (`axum 0.8` three-plane server with `TCP_NODELAY`, Ping/Pong
//!   dead-peer eviction, RFC 9110 `Range` blob streaming, and graceful shutdown)
//! - `client` feature: [`client`] (`OMachineClient`, `ResilientDataConnection`,
//!   `ResilientExtensionConnection`, and `ExtensionClient` reusable across CLI, desktop,
//!   local/remote extensions, device nodes, and mobile FFI)

pub mod codec;
pub mod error;
pub mod protocol;

#[cfg(feature = "server")]
pub mod server;

#[cfg(feature = "client")]
pub mod client;

pub use codec::{CodecKind, GzipJsonCodec, JsonCodec, WireCodec, WirePayload};
pub use error::{GatewayError, Result};
pub use kernel::CancelToken;

#[cfg(feature = "server")]
pub use server::{GatewayServer, ServerConfig};

#[cfg(feature = "client")]
pub use client::{
    BlobSweepReport, BlobUploadReceipt, CapabilitySnapshot, ClientConfig, CreatePairingRequest,
    CreatedPairingTicket, DataConnection, DataEvent, ExtensionCallContext, ExtensionClient,
    ExtensionConnection, ExtensionEvent, ExtensionHandler, ExtensionHandlerError, ExtensionSender,
    HealthStatus, InferenceGenerateRequest, InferenceGenerateResult, OMachineClient, PairOptions,
    PairedClient, ReconnectPolicy, ResilientDataConnection, ResilientExtensionConnection,
    StateEntry, StatusSnapshot, TimelineSubmitReceipt, TimelineSubmitRequest,
};
