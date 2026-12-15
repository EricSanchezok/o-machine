// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure contracts, identifiers, bounds, and error taxonomy for `om-ext-ops`.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical mount `ExtensionId` for the host-managed self-administration extension (`ext:ops`).
pub const OPS_EXTENSION_ID: &str = "ops";

/// Canonical `CapabilityGroup` name exposed by `om-ext-ops` (wires to `ext_ops_control`).
pub const OPS_CONTROL_GROUP: &str = "control";

/// Canonical tool name inside [`OPS_CONTROL_GROUP`] (wires to `ext_ops_control__om`).
pub const OPS_TOOL_OM: &str = "om";

/// Portable `InterfaceContract` name declared by [`OPS_CONTROL_GROUP`] (`ops@1.0`).
pub const OPS_INTERFACE_NAME: &str = "ops";

/// Default wall-clock command timeout in seconds when omitted by the caller.
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Maximum permitted command timeout in seconds.
pub const MAX_TIMEOUT_SECS: u64 = 300;

/// Maximum number of arguments accepted in a single `ext_ops_control__om` invocation.
pub const MAX_ARGS: usize = 64;

/// Maximum UTF-8 byte budget returned across combined `stdout` / `stderr` before head+tail truncation.
pub const MAX_OUTPUT_BYTES: usize = 65_536;

/// Maximum raw byte length of optional piped `stdin` input (`256 KiB`).
pub const MAX_STDIN_BYTES: usize = 256 * 1024;

/// Parsed tool arguments for `ext_ops_control__om`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OmExecRequest {
    /// Non-empty `om` subcommand argument vector without a leading `"om"`.
    pub args: Vec<String>,
    /// Optional UTF-8 payload piped to child `stdin` and closed immediately (ideal for `--*-stdin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    /// Optional wall-clock timeout in seconds (`1..=300`, defaults to `60`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl fmt::Debug for OmExecRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OmExecRequest")
            .field("args", &self.args)
            .field("stdin", &self.stdin.as_ref().map(|_| "[REDACTED]"))
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

/// Structured errors returned by `om-ext-ops` configuration, validation, and subprocess execution.
#[derive(Debug, Error)]
pub enum OpsError {
    /// Invalid configuration or malformed tool input.
    #[error("{0}")]
    InvalidArgument(String),
    /// Disallowed interactive, targeting, or host-filesystem `om` command/flag.
    #[error("{0}")]
    BlockedCommand(String),
    /// Subprocess exceeded its configured timeout and was terminated.
    #[error("{0}")]
    Timeout(String),
    /// Invocation was cancelled by caller or daemon shutdown.
    #[error("operation cancelled")]
    Cancelled,
    /// Underlying execution or host I/O failure.
    #[error("{0}")]
    Execution(String),
}

/// Convenience result alias for `om-ext-ops`.
pub type Result<T> = std::result::Result<T, OpsError>;
