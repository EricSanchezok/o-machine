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
    /// Requested action is scaffolded for a later implementation phase.
    #[error("homie feature '{feature}' is not implemented yet (Phase 0 scaffold)")]
    NotImplemented {
        /// Canonical domain feature identifier.
        feature: &'static str,
    },
    /// Invalid user input or contract payload.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Local storage or filesystem failure.
    #[error("store error: {0}")]
    Store(String),
    /// Upstream O-Machine SDK transport or protocol error.
    #[error("sdk error: {0}")]
    Sdk(#[from] sdk::GatewayError),
}

/// Wire-safe serialized error payload sent to `apps/homie/web`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct HomieErrorPayload {
    /// Stable machine-readable error code (`not_implemented`, `invalid_argument`, `store`, `sdk`).
    pub code: String,
    /// Human-readable error diagnostic.
    pub message: String,
}

impl From<&HomieError> for HomieErrorPayload {
    fn from(err: &HomieError) -> Self {
        let code = match err {
            HomieError::NotImplemented { .. } => "not_implemented",
            HomieError::InvalidArgument(_) => "invalid_argument",
            HomieError::Store(_) => "store",
            HomieError::Sdk(_) => "sdk",
        };
        Self {
            code: code.to_owned(),
            message: err.to_string(),
        }
    }
}
