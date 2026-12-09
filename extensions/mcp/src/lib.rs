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

pub mod config;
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
pub use config::McpRuntimeConfig;
pub use contract::{
    CONTROL_AUTH_BEGIN, CONTROL_AUTH_COMPLETE, CONTROL_AUTH_REVOKE, CONTROL_DELETE, CONTROL_EXPORT,
    CONTROL_GET, CONTROL_LIST, CONTROL_PATCH, CONTROL_PIN_ACCEPT, CONTROL_PUT, CONTROL_RECONNECT,
    CONTROL_SET_ENABLED, CONTROL_STATUS, CONTROL_TEST_CONFIG, MCP_CONTROL_NAMESPACE,
    MCP_STATE_PREFIX, McpAttentionItem, McpAuthBeginRequest, McpAuthBeginResult,
    McpAuthCompleteRequest, McpAuthCompleteResult, McpConfigTestReport, McpDeleteResult, McpError,
    McpExportEntry, McpExportFormat, McpExportRequest, McpExportResponse, McpImportEntry,
    McpLogEntry, McpOAuthPatch, McpOAuthSpec, McpPinPolicy, McpPinStatus, McpPutResult,
    McpRevokeAuthResult, McpSecretUpdate, McpServerDetail, McpServerPatchRequest, McpServerSpec,
    McpServerState, McpServerSummary, McpSkillMountStatus, McpSkillSummary, McpStatusCounts,
    McpStatusReport, McpToolSummary, McpTransportPatch, McpTransportSpec, PatchValue, Result,
    SIGNAL_CATALOG_CHANGED, SIGNAL_SERVER_CHANGED, SIGNAL_SERVER_STATE_CHANGED, apply_server_patch,
    parse_import_manifest, render_export_manifest, validate_secret_update, validate_server_spec,
};
#[cfg(feature = "host")]
pub use host_port::{GatewayMcpHostPort, SecretVaultStore};
#[cfg(feature = "host")]
pub use manager::{McpManager, McpManagerConfig};
#[cfg(feature = "host")]
pub use vault::{McpEnvSnapshot, McpHostCredentialStore, McpSecretVault, McpServerSecrets};
