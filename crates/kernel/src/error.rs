// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Structured, machine-actionable error boundary shared across `kernel` subdomains.

use proto::{BlobId, BotId, IdError, SourceId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Standard result alias across all microkernel operations.
pub type Result<T> = std::result::Result<T, KernelError>;

/// Machine-actionable classification for persistence failures (`EventStore`, `BotStore`, `StateStore`, `BlobStore`).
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

/// Authoritative recovery disposition for an [`OracleErrorKind`].
///
/// Enforces strict layer ownership across the microkernel via an exhaustive `match` on
/// [`OracleErrorKind::recovery_class`]:
/// - `Transient` is handled exclusively inside `crates/oracle` (backoff retry + route failover).
/// - `ContextHealing` is handled exclusively inside `crates/kernel::runtime::recovery`.
/// - `Terminal` aborts immediately without retry or context mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryClass {
    /// Unmodified request may succeed after jittered backoff or route failover (`crates/oracle`).
    Transient,
    /// Request requires mutating `Context` (compaction/trimming) before retrying (`kernel::runtime::recovery`).
    ContextHealing,
    /// Unrecoverable without external intervention or unsafe to repeat; abort immediately.
    Terminal,
}

impl RecoveryClass {
    /// Stable lowercase identifier matching serde and telemetry payloads.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::ContextHealing => "context_healing",
            Self::Terminal => "terminal",
        }
    }
}

/// Machine-actionable classification for inference provider failures (`Oracle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OracleErrorKind {
    /// Provider returned HTTP 429 or stream rate-limit / quota exhaustion (eligible for pre-delta backoff or failover).
    RateLimited {
        /// Optional provider-supplied `Retry-After` hint in milliseconds.
        retry_after_ms: Option<u64>,
    },
    /// Connection, header, or pre-first-delta stream idle timed out (eligible for pre-delta backoff or failover).
    Timeout,
    /// Provider returned HTTP 5xx/529 overloaded, pre-delta transient stream error, or network transport error.
    Unavailable,
    /// Input prompt + media exceeded the model's context window (triggers `ContextHealing`, never blind retry).
    ContextOverflow,
    /// Upstream API credential rejected (HTTP 401/403 or vendor auth error; non-retryable until reconfigured).
    AuthFailed,
    /// Model hit `max_tokens` while emitting capability calls (incomplete tool arguments refused).
    OutputTruncated,
    /// Upstream safety/content filter blocked generation (`FinishReason::ContentFilter`).
    ContentFiltered,
    /// Malformed request parameters, schema, or unrecoverable 4xx policy rejection.
    InvalidRequest,
    /// Stream broke after emitting at least one `InferDelta` (must never retry or splice across targets).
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
            Self::OutputTruncated => "oracle_output_truncated",
            Self::ContentFiltered => "oracle_content_filtered",
            Self::InvalidRequest => "oracle_invalid_request",
            Self::StreamInterrupted => "oracle_stream_interrupted",
        }
    }

    /// Authoritative [`RecoveryClass`] governing which architectural layer owns recovery.
    #[inline]
    #[must_use]
    pub const fn recovery_class(self) -> RecoveryClass {
        match self {
            Self::RateLimited { .. } | Self::Timeout | Self::Unavailable => {
                RecoveryClass::Transient
            }
            Self::ContextOverflow => RecoveryClass::ContextHealing,
            Self::AuthFailed
            | Self::OutputTruncated
            | Self::ContentFiltered
            | Self::InvalidRequest
            | Self::StreamInterrupted => RecoveryClass::Terminal,
        }
    }

    /// Returns `true` when pre-first-delta backoff retry or route failover is safe.
    #[inline]
    pub const fn is_retryable(self) -> bool {
        matches!(self.recovery_class(), RecoveryClass::Transient)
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

    /// Persistence operation failed in `EventStore`, `BotStore`, `StateStore`, or `BlobStore`.
    #[error("storage error ({}): {message}", kind.code())]
    Store {
        /// Machine-actionable storage failure classification.
        kind: StoreErrorKind,
        /// Diagnostic detail message.
        message: String,
    },

    /// Requested resource was not found.
    #[error("not found: {0}")]
    NotFound(String),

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
    #[error("capability '{name}' not found")]
    CapabilityNotFound {
        /// Requested capability name.
        name: String,
    },

    /// Remote extension or node disconnected before completing an in-flight call.
    #[error("extension '{source_id}' disconnected during call '{call_id}'")]
    ExtensionDisconnected {
        /// Disconnected extension or node identifier.
        source_id: SourceId,
        /// In-flight invocation identifier.
        call_id: String,
    },

    /// Capability invocation exceeded its sliding idle timeout.
    #[error("capability '{name}' timed out after {timeout_ms}ms without progress")]
    CapabilityTimeout {
        /// Timed-out capability name.
        name: String,
        /// Configured idle timeout threshold in milliseconds.
        timeout_ms: u64,
    },

    /// Capability invocation returned an execution failure.
    #[error("capability failed: {0}")]
    CapabilityFailed(String),

    /// Synchronous boundary hook returned a failure (or breached a `FailClosed` contract).
    #[error("hook '{hook_id}' failed: {message}")]
    HookFailed {
        /// Identifier of the failing hook.
        hook_id: String,
        /// Diagnostic failure detail.
        message: String,
    },

    /// Extension or host Control Plane handler returned an execution failure.
    #[error("control '{namespace}.{action}' failed: {message}")]
    ControlFailed {
        /// Control Plane namespace.
        namespace: String,
        /// Action suffix within `namespace`.
        action: String,
        /// Diagnostic failure detail.
        message: String,
    },

    /// Remote Control Plane handler shed load because its admission queue was saturated.
    #[error("control '{namespace}.{action}' overloaded: {message}")]
    ControlOverloaded {
        /// Control Plane namespace.
        namespace: String,
        /// Action suffix within `namespace`.
        action: String,
        /// Diagnostic overload detail.
        message: String,
    },

    /// Remote Control Plane handler exceeded its execution timeout.
    #[error("control '{namespace}.{action}' timed out after {timeout_ms}ms")]
    ControlTimeout {
        /// Control Plane namespace.
        namespace: String,
        /// Action suffix within `namespace`.
        action: String,
        /// Configured timeout threshold in milliseconds.
        timeout_ms: u64,
    },

    /// Cross-extension Control Plane RPC chain exceeded configured `control_max_hops`.
    #[error("cross-extension control call exceeded control_max_hops ({max_hops})")]
    ControlHopLimitExceeded {
        /// Configured cross-extension Control Plane relay hop limit.
        max_hops: u8,
    },

    /// Cross-extension Control Plane RPC formed a synchronous re-entrant cycle (`A -> ... -> A`).
    #[error("synchronous cross-extension control cycle detected: {chain}")]
    ControlCycleDetected {
        /// Human-readable cycle chain (e.g. `"ext:a -> ext:b -> ext:a"`).
        chain: String,
    },

    /// Asynchronous custom signal reaction chain exceeded configured `signal_max_hops`.
    #[error("custom signal chain exceeded signal_max_hops ({max_hops})")]
    SignalHopLimitExceeded {
        /// Configured causal relay hop ceiling for custom signals.
        max_hops: u8,
    },

    /// Extension or operator exceeded configured sliding 60-second custom `signal.emit` rate limit.
    #[error(
        "exceeded signal_max_emits_per_minute ({max_per_minute}); retry after {retry_after_secs}s"
    )]
    SignalRateLimited {
        /// Configured sliding-window custom emit limit per minute.
        max_per_minute: u32,
        /// Exact minimum seconds until the oldest in-window emit expires (`>= 1`).
        retry_after_secs: u64,
    },

    /// Referenced specialist `Bot` does not exist in `BotStore`.
    #[error("bot not found: {0}")]
    BotNotFound(BotId),

    /// Referenced specialist `Bot` has already been retired via `close`.
    #[error("bot '{0}' is closed and no longer accepts messages")]
    BotClosed(BotId),

    /// Peer-to-peer Bot `talk` relay exceeded `max_bot_hops`.
    #[error(
        "bot-to-bot talk relay exceeded max_bot_hops ({max_hops}); coordinate via 'foreground'"
    )]
    BotHopLimitExceeded {
        /// Configured peer relay hop limit.
        max_hops: u8,
    },

    /// Agent turn tripped a behavioral stuck-loop detector or optional resource guardrail.
    #[error("actor '{actor}' exceeded guardrail: {reason}")]
    GuardrailExceeded {
        /// Guardrailed actor identifier (`"foreground"` or `"bot:<id>"`).
        actor: String,
        /// Human-readable breach reason.
        reason: String,
    },

    /// Agent `PriorityInbox` reached its configured `max_depth` backpressure limit.
    #[error("priority inbox saturated at max depth ({max_depth}); retry shortly")]
    InboxSaturated {
        /// Configured non-`Urgent` queue depth ceiling.
        max_depth: usize,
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
            Self::NotFound(_) => "not_found",
            Self::BlobNotFound(_) => "blob_not_found",
            Self::ModelNotFound(_) => "model_not_found",
            Self::Oracle { kind, .. } => kind.code(),
            Self::CapabilityNotFound { .. } => "capability_not_found",
            Self::ExtensionDisconnected { .. } => "extension_disconnected",
            Self::CapabilityTimeout { .. } => "capability_timeout",
            Self::CapabilityFailed(_) => "capability_failed",
            Self::HookFailed { .. } => "hook_failed",
            Self::ControlFailed { .. } => "control_failed",
            Self::ControlOverloaded { .. } => "overloaded",
            Self::ControlTimeout { .. } => "control_timeout",
            Self::ControlHopLimitExceeded { .. } => "control_hop_limit_exceeded",
            Self::ControlCycleDetected { .. } => "control_cycle_detected",
            Self::SignalHopLimitExceeded { .. } => "signal_hop_limit_exceeded",
            Self::SignalRateLimited { .. } => "signal_rate_limited",
            Self::BotNotFound(_) => "bot_not_found",
            Self::BotClosed(_) => "bot_closed",
            Self::BotHopLimitExceeded { .. } => "bot_hop_limit_exceeded",
            Self::GuardrailExceeded { .. } => "guardrail_exceeded",
            Self::InboxSaturated { .. } => "inbox_saturated",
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
            Self::ExtensionDisconnected { .. }
            | Self::CapabilityTimeout { .. }
            | Self::ControlOverloaded { .. }
            | Self::ControlTimeout { .. }
            | Self::SignalRateLimited { .. }
            | Self::InboxSaturated { .. } => true,
            Self::InvalidId(_)
            | Self::InvalidArgument(_)
            | Self::Unauthorized(_)
            | Self::NotFound(_)
            | Self::BlobNotFound(_)
            | Self::ModelNotFound(_)
            | Self::CapabilityNotFound { .. }
            | Self::CapabilityFailed(_)
            | Self::HookFailed { .. }
            | Self::ControlFailed { .. }
            | Self::ControlHopLimitExceeded { .. }
            | Self::ControlCycleDetected { .. }
            | Self::SignalHopLimitExceeded { .. }
            | Self::BotNotFound(_)
            | Self::BotClosed(_)
            | Self::BotHopLimitExceeded { .. }
            | Self::GuardrailExceeded { .. }
            | Self::Cancelled
            | Self::ShuttingDown => false,
        }
    }

    /// Returns the authoritative [`RecoveryClass`] when this error is a [`KernelError::Oracle`].
    #[inline]
    #[must_use]
    pub const fn oracle_recovery_class(&self) -> Option<RecoveryClass> {
        match self {
            Self::Oracle { kind, .. } => Some(kind.recovery_class()),
            _ => None,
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
