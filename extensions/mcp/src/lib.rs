// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! First-party hot-pluggable Model Context Protocol (MCP) adapter extension for O-Machine.
//!
//! Delivered as two decoupled out-of-process binaries built on top of O-Machine's public
//! Extension Plane (`WS /v1/extension`) and Control Plane Syscall boundaries (zero direct
//! `kernel` dependency):
//! - `oms-ext-mcp` (`host` feature): supervised extension runtime serving Upcalls (`Capability`,
//!   `Skill`, and `Control` `"mcp.*"`) backed by `state.*`, `secret.*`, and `/v1/blobs`.
//! - `om-mcp` (`client` feature): companion CLI automatically dispatched by `om mcp ...`.

pub mod contract;
pub mod env;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
mod bridge;
#[cfg(feature = "host")]
pub mod host_port;
#[cfg(feature = "host")]
mod manager;
#[cfg(feature = "host")]
mod oauth;
#[cfg(feature = "host")]
pub mod schema;
#[cfg(feature = "host")]
pub mod skills;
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
    McpServerDetail, McpServerSpec, McpServerState, McpServerSummary, McpSkillMountStatus,
    McpSkillSummary, McpToolSummary, McpTransportSpec, Result, parse_import_manifest,
    validate_server_spec,
};
#[cfg(feature = "host")]
pub use host_port::{GatewayMcpHostPort, SecretVaultStore};
#[cfg(feature = "host")]
pub use manager::{McpManager, McpManagerConfig};
#[cfg(feature = "host")]
pub use vault::{McpEnvSnapshot, McpHostCredentialStore, McpSecretVault, McpServerSecrets};
