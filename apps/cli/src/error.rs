// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed error contract for the `o-machine` terminal client (`o-machine-cli`).

use thiserror::Error;

/// Standard result alias across `o-machine-cli`.
pub type Result<T> = std::result::Result<T, CliError>;

/// Top-level error enum for `o-machine` client storage, transport, and CLI commands.
#[derive(Debug, Error)]
pub enum CliError {
    /// Filesystem or terminal I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Shared host filesystem, `0600` permission, or QR/theme utility failure.
    #[error("{0}")]
    Host(#[from] host::HostError),

    /// Underlying gateway HTTP, WebSocket, authentication, or Control Plane error.
    #[error("gateway error: {0}")]
    Gateway(#[from] gateway::GatewayError),

    /// MCP contract validation or manifest import error.
    #[error("{0}")]
    Mcp(#[from] mcp::McpError),

    /// Protocol identifier validation failure.
    #[error("invalid identifier: {0}")]
    Id(#[from] proto::IdError),

    /// Local multi-machine profile or `0600` token store failure.
    #[error("store error: {0}")]
    Store(String),

    /// Client configuration, endpoint, or connection target resolution failure.
    #[error("config error: {0}")]
    Config(String),

    /// Invalid CLI flag combination or user input.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Interactive session or operation interrupted by the user.
    #[error("interrupted")]
    Interrupted,

    /// External companion extension CLI (`om-<name>`) exited with a non-zero status code.
    #[error("external command exited with status {0}")]
    ExternalExit(i32),
}
