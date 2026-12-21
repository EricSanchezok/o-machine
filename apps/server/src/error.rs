// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Error types for the `o-machine-server` headless daemon.

use thiserror::Error;

/// Standard result alias across `o-machine-server`.
pub type Result<T> = std::result::Result<T, ServerError>;

/// Top-level startup, keystore, configuration, and runtime errors for `o-machine-server`.
#[derive(Debug, Error)]
pub enum ServerError {
    /// The first identity is durable. The caller must still deliver its offline recovery
    /// key even though a later startup step failed. The key redacts its debug representation.
    #[error("startup failed after creating the server identity: {source}")]
    FirstBoot {
        source: Box<Self>,
        recovery_key: kernel::identity::RecoveryKey,
    },

    /// Filesystem or network I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Configuration file read, TOML syntax, or environment expansion error.
    #[error("config error: {0}")]
    Config(String),

    /// Semantic configuration validation error (invalid bind address, timeout bounds, dangling routes, etc.).
    #[error("validation error: {0}")]
    Validation(String),

    /// Keystore initialization, `0600` permission check, or key integrity failure.
    #[error("keystore error: {0}")]
    Keystore(String),

    /// Underlying microkernel failure.
    #[error("kernel error: {0}")]
    Kernel(#[from] kernel::KernelError),

    /// Underlying transport gateway failure.
    #[error("gateway error: {0}")]
    Gateway(#[from] gateway::GatewayError),

    /// Shared host filesystem, permission, or terminal utility failure.
    #[error("{0}")]
    Host(#[from] host::HostError),

    /// Invalid CLI argument or runtime invocation.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Hot-upgrade readiness check failed and the previous healthy extension version was restored.
    #[error(
        "upgrade of extension '{id}' to v{failed_version} failed ({reason}); automatically rolled back to v{restored_version}"
    )]
    UpgradeRolledBack {
        /// Canonical extension identifier.
        id: String,
        /// Version that failed readiness probing.
        failed_version: String,
        /// Previous healthy version restored on disk and restarted.
        restored_version: String,
        /// Concrete startup/readiness failure detail.
        reason: String,
    },
}
