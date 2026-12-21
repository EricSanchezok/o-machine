// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Machine-actionable transport, authentication, codec, and framing errors shared by
//! `gateway::server` and `gateway::client`.

use thiserror::Error;

/// Standard result alias across `crates/gateway`.
pub type Result<T> = std::result::Result<T, GatewayError>;

/// Structured transport and protocol failure modes for O-Machine's three-plane gateway.
#[derive(Debug, Error)]
pub enum GatewayError {
    /// Missing or invalid bearer token (`HTTP 401`).
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// Authenticated token lacks permission for the requested plane or operation (`HTTP 403`).
    #[error("forbidden: {0}")]
    Forbidden(String),

    /// Malformed URL, header, query parameter, or protocol argument (`HTTP 400`).
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Requested blob or endpoint resource was not found (`HTTP 404`).
    #[error("not found: {0}")]
    NotFound(String),

    /// Byte range header cannot be satisfied for the target blob (`HTTP 416`).
    #[error("range not satisfiable (total size {total_bytes} bytes)")]
    RangeNotSatisfiable {
        /// Authoritative byte length of the target blob.
        total_bytes: u64,
    },

    /// Encoded or decoded WebSocket frame exceeded configured safety ceiling (`WS 1009`).
    #[error("frame exceeds maximum allowed size ({max_bytes} bytes)")]
    FrameTooLarge {
        /// Configured byte ceiling.
        max_bytes: usize,
    },

    /// Binary upload exceeded configured body limit (`HTTP 413`).
    #[error("payload exceeds maximum allowed size ({max_bytes} bytes)")]
    PayloadTooLarge {
        /// Configured byte ceiling.
        max_bytes: usize,
    },

    /// Request was rejected by the gateway's rate limiter (`HTTP 429`).
    #[error("rate limited: {message}")]
    RateLimited {
        /// Optional server-advised retry delay in seconds (`Retry-After` header).
        retry_after_secs: Option<u64>,
        /// Diagnostic detail.
        message: String,
    },

    /// Client refused to transmit credentials over a non-loopback plaintext HTTP/WS endpoint.
    #[error("insecure endpoint: {0}")]
    InsecureEndpoint(String),

    /// Wire codec serialization, compression, or decompression failure (`WS 1007`).
    #[error("wire codec error: {0}")]
    Codec(String),

    /// Structured Control Plane RPC failure returned by the kernel or a remote extension (`ok == false`).
    #[error("{op} failed ({code}): {message}")]
    Control {
        /// Invoked Control Plane operation (`"<namespace>.<action>"`).
        op: String,
        /// Stable `snake_case` error code reported by the kernel or extension.
        code: String,
        /// Human-readable diagnostic detail.
        message: String,
        /// Whether retrying the operation may succeed.
        retryable: bool,
    },

    /// The transport failed before an HTTP request could be submitted.
    #[error("connection setup failed: {0}")]
    Connect(String),

    /// The server may have committed the operation despite a lost or incomplete response.
    #[error("operation outcome unknown, check server state before retrying: {0}")]
    OutcomeUnknown(String),

    /// Upstream HTTP endpoint returned an unexpected status code or transport error.
    #[error("http error ({status}): {message}")]
    Http {
        /// HTTP status code (`0` when transport failed before receiving a status).
        status: u16,
        /// Diagnostic detail.
        message: String,
    },

    /// WebSocket handshake, framing, or underlying socket transport failure.
    #[error("websocket error: {0}")]
    WebSocket(String),

    /// Operation, heartbeat pong, registration handshake, or frame write timed out.
    #[error("timeout: {0}")]
    Timeout(String),

    /// Target server's verified [`proto::MachineId`] did not match the pinned expected identity.
    #[error("machine identity mismatch: expected '{expected}', got '{actual}'")]
    IdentityMismatch {
        /// Pinned expected `MachineId`.
        expected: String,
        /// Actual `MachineId` presented by the peer.
        actual: String,
    },

    /// Cryptographic identity log, profile signature, or challenge verification failed.
    #[error("identity verification failed: {0}")]
    IdentityVerification(String),

    /// Connection or resilient client was cleanly closed.
    #[error("connection closed: {0}")]
    Closed(String),

    /// Underlying OS socket I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl GatewayError {
    /// Stable `snake_case` error code suitable for telemetry and client branching.
    #[inline]
    pub fn code(&self) -> &str {
        match self {
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::RangeNotSatisfiable { .. } => "range_not_satisfiable",
            Self::FrameTooLarge { .. } => "frame_too_large",
            Self::PayloadTooLarge { .. } => "payload_too_large",
            Self::RateLimited { .. } => "rate_limited",
            Self::InsecureEndpoint(_) => "insecure_endpoint",
            Self::Codec(_) => "codec_error",
            Self::Control { code, .. } => code.as_str(),
            Self::Connect(_) => "connect_error",
            Self::OutcomeUnknown(_) => "outcome_unknown",
            Self::Http { .. } => "http_error",
            Self::WebSocket(_) => "websocket_error",
            Self::Timeout(_) => "timeout",
            Self::IdentityMismatch { .. } => "identity_mismatch",
            Self::IdentityVerification(_) => "identity_verification_failed",
            Self::Closed(_) => "closed",
            Self::Io(_) => "io_error",
        }
    }

    /// Returns `true` when reconnecting or retrying with backoff may succeed.
    #[inline]
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Connect(_)
            | Self::WebSocket(_)
            | Self::Timeout(_)
            | Self::Io(_)
            | Self::RateLimited { .. } => true,
            Self::Control { retryable, .. } => *retryable,
            Self::Http { status, .. } => *status == 0 || *status == 429 || *status >= 500,
            Self::OutcomeUnknown(_)
            | Self::Unauthorized(_)
            | Self::Forbidden(_)
            | Self::InvalidArgument(_)
            | Self::NotFound(_)
            | Self::RangeNotSatisfiable { .. }
            | Self::FrameTooLarge { .. }
            | Self::PayloadTooLarge { .. }
            | Self::InsecureEndpoint(_)
            | Self::Codec(_)
            | Self::IdentityMismatch { .. }
            | Self::IdentityVerification(_)
            | Self::Closed(_) => false,
        }
    }
}
