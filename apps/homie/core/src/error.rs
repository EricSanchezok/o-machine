// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain errors returned by `o-machine-homie-core` services and IPC command bridges.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use ts_rs::TS;

/// Result alias for `o-machine-homie-core` operations.
pub type Result<T> = std::result::Result<T, HomieError>;

/// Structured error returned across `core` and `desktop` IPC boundaries.
#[derive(Debug, Error)]
pub enum HomieError {
    /// No active paired O-Machine server connection is available.
    #[error("homie is not connected to any paired O-Machine server")]
    NotConnected,
    /// Requested machine, bot, or extension record does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Invalid user input, namespace, or contract payload.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Local storage, schema version, or `0600` credential store failure.
    #[error("store error: {0}")]
    Store(String),
    /// Bundled `oms-ext-workspace` sidecar binary could not be located.
    #[error("oms-ext-workspace sidecar binary not found: {0}")]
    WorkspaceBinaryMissing(String),
    /// Local workspace sidecar supervision or launch failure.
    #[error("workspace sidecar error: {0}")]
    Workspace(String),
    /// Local filesystem or process I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Upstream O-Machine SDK transport, identity verification, or protocol error.
    #[error("sdk error: {0}")]
    Sdk(#[from] sdk::GatewayError),
}

/// Wire-safe serialized error payload sent to `apps/homie/web`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct HomieErrorPayload {
    /// Stable machine-readable error code.
    pub code: String,
    /// Human-readable error diagnostic.
    pub message: String,
}

impl From<&HomieError> for HomieErrorPayload {
    fn from(err: &HomieError) -> Self {
        let code = match err {
            HomieError::NotConnected => "not_connected",
            HomieError::NotFound(_) => "not_found",
            HomieError::InvalidArgument(_) => "invalid_argument",
            HomieError::Store(_) => "store",
            HomieError::WorkspaceBinaryMissing(_) => "workspace_binary_missing",
            HomieError::Workspace(_) => "workspace",
            HomieError::Io(_) => "io",
            HomieError::Sdk(_) => "sdk",
        };
        Self {
            code: code.to_owned(),
            message: err.to_string(),
        }
    }
}
