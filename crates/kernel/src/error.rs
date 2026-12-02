// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Structured, machine-actionable error boundary shared across `kernel` subdomains.

use proto::{BlobId, IdError, JobId, SourceId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Standard result alias across all microkernel operations.
pub type Result<T> = std::result::Result<T, KernelError>;

/// Machine-actionable classification for persistence failures (`EventStore`, `StateStore`, `BlobStore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreErrorKind {
    /// Storage backend or connection pool is temporarily unreachable (safe to retry).
    Unavailable,
    /// Optimistic concurrency or uniqueness conflict requiring caller state reload.
    Conflict,
    /// Payload failed JSON serialization, deserialization, or integrity verification.
    Serialization,
    /// Unclassified internal storage engine failure.
    Internal,
}

impl StoreErrorKind {
    /// Stable machine-readable error code for this storage failure kind.
    #[inline]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "store_unavailable",
            Self::Conflict => "store_conflict",
            Self::Serialization => "store_serialization",
            Self::Internal => "store_internal",
        }
    }

    /// Returns `true` when repeating the operation after backoff can succeed without changing inputs.
    #[inline]
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Unavailable)
    }
}

/// Machine-actionable classification for inference provider failures (`Oracle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OracleErrorKind {
    /// Provider returned HTTP 429 rate-limit / quota exhaustion (eligible for pre-delta failover or backoff).
    RateLimited {
        /// Optional provider-supplied `Retry-After` hint in milliseconds.
        retry_after_ms: Option<u64>,
    },
    /// Connection or pre-completion request timed out (eligible for pre-delta failover).
    Timeout,
    /// Provider returned HTTP 5xx or transient network transport error (eligible for pre-delta failover).
    Unavailable,
    /// Input prompt + media exceeded the model's context window (triggers emergency trim, never blind retry).
    ContextOverflow,
    /// Upstream API credential rejected (HTTP 401/403; non-retryable until reconfigured).
    AuthFailed,
    /// Malformed request parameters, schema, or policy rejection (HTTP 400; non-retryable).
    InvalidRequest,
    /// Stream broke after emitting at least one `InferDelta` (must never silently splice across fallback models).
    StreamInterrupted,
}

impl OracleErrorKind {
    /// Stable machine-readable error code for this inference failure kind.
    #[inline]
    pub const fn code(self) -> &'static str {
        match self {
            Self::RateLimited { .. } => "oracle_rate_limited",
            Self::Timeout => "oracle_timeout",
            Self::Unavailable => "oracle_unavailable",
            Self::ContextOverflow => "oracle_context_overflow",
            Self::AuthFailed => "oracle_auth_failed",
            Self::InvalidRequest => "oracle_invalid_request",
            Self::StreamInterrupted => "oracle_stream_interrupted",
        }
    }

    /// Returns `true` when pre-first-delta failover or backoff retry is safe.
    #[inline]
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. } | Self::Timeout | Self::Unavailable
        )
    }
}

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
    #[error("storage error ({}): {message}", kind.code())]
    Store {
        /// Machine-actionable storage failure classification.
        kind: StoreErrorKind,
        /// Diagnostic detail message.
        message: String,
    },

    /// Referenced binary asset was not found or has expired in `BlobStore`.
    #[error("blob not found: {0}")]
    BlobNotFound(BlobId),

    /// Requested model route or model identifier is not registered in `Oracle`.
    #[error("model not found: {0}")]
    ModelNotFound(String),

    /// External inference provider failed.
    #[error("oracle error ({}): {message}", kind.code())]
    Oracle {
        /// Machine-actionable inference failure classification.
        kind: OracleErrorKind,
        /// Diagnostic detail message.
        message: String,
    },

    /// Target capability could not be resolved in `CapabilityRegistry`.
    #[error("capability '{name}' not found (target: {target:?})")]
    CapabilityNotFound {
        /// Requested capability name.
        name: String,
        /// Optional target scope filter.
        target: Option<SourceId>,
    },

    /// Remote capability node disconnected before completing an in-flight call.
    #[error("remote node '{source_id}' disconnected during call '{call_id}'")]
    CapabilityDisconnected {
        /// Disconnected remote node identifier.
        source_id: SourceId,
        /// In-flight invocation identifier.
        call_id: String,
    },

    /// Capability invocation exceeded its execution timeout.
    #[error("capability '{name}' timed out after {timeout_ms}ms")]
    CapabilityTimeout {
        /// Timed-out capability name.
        name: String,
        /// Configured timeout threshold in milliseconds.
        timeout_ms: u64,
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

    /// Foreground or background `SubTask` exceeded its step or wall-clock budget guardrail.
    #[error("job '{job_id}' exceeded guardrail: {reason}")]
    BudgetExceeded {
        /// Guardrailed job identifier.
        job_id: JobId,
        /// Human-readable budget breach reason.
        reason: String,
    },

    /// Operation was preempted or cancelled via `CancelToken`.
    #[error("operation cancelled")]
    Cancelled,

    /// Microkernel is shutting down and rejecting new work.
    #[error("kernel is shutting down")]
    ShuttingDown,
}

impl KernelError {
    /// Constructs a classified [`KernelError::Store`] failure.
    #[inline]
    pub fn store(kind: StoreErrorKind, message: impl Into<String>) -> Self {
        Self::Store {
            kind,
            message: message.into(),
        }
    }

    /// Constructs a classified [`KernelError::Oracle`] failure.
    #[inline]
    pub fn oracle(kind: OracleErrorKind, message: impl Into<String>) -> Self {
        Self::Oracle {
            kind,
            message: message.into(),
        }
    }

    /// Returns a stable, `snake_case` machine-readable error code suitable for Control Plane JSON
    /// responses, structured telemetry traces, and client branching.
    #[inline]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidId(_) => "invalid_id",
            Self::InvalidArgument(_) => "invalid_argument",
            Self::Unauthorized(_) => "unauthorized",
            Self::Store { kind, .. } => kind.code(),
            Self::BlobNotFound(_) => "blob_not_found",
            Self::ModelNotFound(_) => "model_not_found",
            Self::Oracle { kind, .. } => kind.code(),
            Self::CapabilityNotFound { .. } => "capability_not_found",
            Self::CapabilityDisconnected { .. } => "capability_disconnected",
            Self::CapabilityTimeout { .. } => "capability_timeout",
            Self::CapabilityFailed(_) => "capability_failed",
            Self::JobNotFound(_) => "job_not_found",
            Self::JobNotSteerable(_) => "job_not_steerable",
            Self::BudgetExceeded { .. } => "budget_exceeded",
            Self::Cancelled => "cancelled",
            Self::ShuttingDown => "shutting_down",
        }
    }

    /// Returns `true` if this failure represents a transient condition eligible for retry or failover.
    #[inline]
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Store { kind, .. } => kind.is_retryable(),
            Self::Oracle { kind, .. } => kind.is_retryable(),
            Self::CapabilityDisconnected { .. } | Self::CapabilityTimeout { .. } => true,
            Self::InvalidId(_)
            | Self::InvalidArgument(_)
            | Self::Unauthorized(_)
            | Self::BlobNotFound(_)
            | Self::ModelNotFound(_)
            | Self::CapabilityNotFound { .. }
            | Self::CapabilityFailed(_)
            | Self::JobNotFound(_)
            | Self::JobNotSteerable(_)
            | Self::BudgetExceeded { .. }
            | Self::Cancelled
            | Self::ShuttingDown => false,
        }
    }

    /// Returns `true` if inference failed specifically because the context window overflowed.
    #[inline]
    pub const fn is_context_overflow(&self) -> bool {
        matches!(
            self,
            Self::Oracle {
                kind: OracleErrorKind::ContextOverflow,
                ..
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use proto::{BlobId, JobId, SourceId};

    use super::{KernelError, OracleErrorKind, StoreErrorKind};

    #[test]
    fn error_codes_and_retryability_match_failure_semantics()
    -> std::result::Result<(), proto::IdError> {
        let rate_limited = KernelError::oracle(
            OracleErrorKind::RateLimited {
                retry_after_ms: Some(1_500),
            },
            "HTTP 429 quota exceeded",
        );
        assert_eq!(rate_limited.code(), "oracle_rate_limited");
        assert!(rate_limited.is_retryable());
        assert!(!rate_limited.is_context_overflow());

        let overflow = KernelError::oracle(
            OracleErrorKind::ContextOverflow,
            "prompt tokens 210000 > 200000",
        );
        assert_eq!(overflow.code(), "oracle_context_overflow");
        assert!(!overflow.is_retryable());
        assert!(overflow.is_context_overflow());

        let mid_stream =
            KernelError::oracle(OracleErrorKind::StreamInterrupted, "peer reset after delta");
        assert_eq!(mid_stream.code(), "oracle_stream_interrupted");
        assert!(!mid_stream.is_retryable());

        let store_transient = KernelError::store(StoreErrorKind::Unavailable, "pg pool timed out");
        assert_eq!(store_transient.code(), "store_unavailable");
        assert!(store_transient.is_retryable());

        let store_corrupt =
            KernelError::store(StoreErrorKind::Serialization, "unexpected EOF at line 1");
        assert_eq!(store_corrupt.code(), "store_serialization");
        assert!(!store_corrupt.is_retryable());

        let disconnected = KernelError::CapabilityDisconnected {
            source_id: SourceId::new("node:desk")?,
            call_id: "c_1".to_owned(),
        };
        assert_eq!(disconnected.code(), "capability_disconnected");
        assert!(disconnected.is_retryable());

        let missing_blob = KernelError::BlobNotFound(BlobId::new("sha256:abc")?);
        assert_eq!(missing_blob.code(), "blob_not_found");
        assert!(!missing_blob.is_retryable());

        let missing_job = KernelError::JobNotFound(JobId::new("job_1")?);
        assert_eq!(missing_job.code(), "job_not_found");
        assert!(!missing_job.is_retryable());
        Ok(())
    }
}
