// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed error boundary shared across `kernel` subdomains.

use proto::{BlobId, IdError, JobId, SourceId};
use thiserror::Error;

/// Standard result alias across all microkernel operations.
pub type Result<T> = std::result::Result<T, KernelError>;

/// Structured failure modes across microkernel boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KernelError {
    /// Domain identifier validation failed.
    #[error("invalid identifier: {0}")]
    InvalidId(#[from] IdError),

    /// Caller supplied malformed or out-of-range arguments.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Gateway authentication or `SourceId` authorization check failed.
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// Persistence operation failed in `EventStore`, `StateStore`, or `BlobStore`.
    #[error("storage error: {0}")]
    Store(String),

    /// Referenced binary asset was not found or has expired in `BlobStore`.
    #[error("blob not found: {0}")]
    BlobNotFound(BlobId),

    /// Requested model route or model identifier is not registered in `Oracle`.
    #[error("model not found: {0}")]
    ModelNotFound(String),

    /// External inference provider failed.
    #[error("oracle error: {0}")]
    Oracle(String),

    /// Target capability could not be resolved in `CapabilityRegistry`.
    #[error("capability '{name}' not found (target: {target:?})")]
    CapabilityNotFound {
        name: String,
        target: Option<SourceId>,
    },

    /// Remote capability node disconnected before completing an in-flight call.
    #[error("remote node '{source_id}' disconnected during call '{call_id}'")]
    CapabilityDisconnected {
        source_id: SourceId,
        call_id: String,
    },

    /// Capability invocation returned an execution failure.
    #[error("capability failed: {0}")]
    CapabilityFailed(String),

    /// Referenced background job does not exist or has already finished.
    #[error("job not found: {0}")]
    JobNotFound(JobId),

    /// Attempted to `steer` a direct `Capability` job rather than a `SubTask`.
    #[error("job '{0}' does not accept mid-flight steer instructions")]
    JobNotSteerable(JobId),

    /// Background `SubTask` exceeded its step or wall-clock budget guardrail.
    #[error("job '{job_id}' exceeded guardrail: {reason}")]
    BudgetExceeded { job_id: JobId, reason: String },

    /// Operation was preempted or cancelled via `CancelToken`.
    #[error("operation cancelled")]
    Cancelled,

    /// Microkernel is shutting down and rejecting new work.
    #[error("kernel is shutting down")]
    ShuttingDown,
}
