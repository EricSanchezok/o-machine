// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party Model Context Protocol (MCP) adapter extension for O-Machine.
//!
//! Feature-split cleanly into:
//! - Always-on [`contract`]: pure `serde` DTOs, validation, and batch import parsers.
//! - `client`: typed [`McpControlClient`] extension trait on `gateway::OMachineClient` with zero
//!   `rmcp` or child-process runtime dependencies (used by `o-machine-cli`).
//! - `host`: full server-side [`McpManager`] runtime implementing `kernel::gateway::ControlNamespace`,
//!   `stdio` + Streamable HTTP supervision, headless OAuth 2.1, `0600` credential storage,
//!   cross-provider JSON Schema normalization, and multimodal `BlobStore` offloading.

pub mod contract;

#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
mod bridge;
#[cfg(feature = "host")]
mod manager;
#[cfg(feature = "host")]
mod oauth;
#[cfg(feature = "host")]
pub mod schema;
#[cfg(feature = "host")]
mod supervisor;
#[cfg(feature = "host")]
pub mod vault;

#[cfg(feature = "client")]
pub use client::McpControlClient;
pub use contract::{
    MCP_CONTROL_NAMESPACE, MCP_STATE_PREFIX, McpAuthBeginRequest, McpAuthBeginResult,
    McpAuthCompleteRequest, McpAuthCompleteResult, McpDeleteResult, McpError, McpImportEntry,
    McpOAuthSpec, McpPinPolicy, McpPinStatus, McpPutResult, McpRevokeAuthResult, McpSecretUpdate,
    McpServerDetail, McpServerSpec, McpServerState, McpServerSummary, McpToolSummary,
    McpTransportSpec, Result, parse_import_manifest, validate_server_spec,
};
#[cfg(feature = "host")]
pub use manager::{McpManager, McpManagerConfig};
#[cfg(feature = "host")]
pub use vault::{McpEnvSnapshot, McpSecretVault, McpServerSecrets};
