// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Normalized mapping from HTTP responses, vendor JSON error bodies, and transport errors into
//! [`kernel::OracleErrorKind`].

use std::time::SystemTime;

use kernel::{KernelError, OracleErrorKind};
use reqwest::StatusCode;
use reqwest::header::HeaderMap;

const MAX_ERROR_BODY_CHARS: usize = 512;

/// Structured vendor error frame parsed from an SSE stream across all four wire protocols.
#[derive(Debug, Clone, Copy, Default)]
pub struct StreamErrorPayload<'a> {
    /// Optional numeric HTTP/status code embedded in the JSON error object (e.g. Gemini `code: 429`).
    pub status: Option<u16>,
    /// Optional machine error code (e.g. `OpenAI` `"rate_limit_exceeded"`, `"context_length_exceeded"`).
    pub code: Option<&'a str>,
    /// Optional vendor error type or status token (e.g. Anthropic `"overloaded_error"`, Gemini `"RESOURCE_EXHAUSTED"`).
    pub kind: Option<&'a str>,
    /// Human-readable error message (or raw trimmed frame when structured message is absent).
    pub message: &'a str,
}

/// Classifies an upstream non-2xx HTTP response into a machine-actionable [`KernelError::Oracle`].
pub fn classify_http_error(
    provider: &str,
    status: StatusCode,
    headers: &HeaderMap,
    body: &str,
) -> KernelError {
    let summary = summarize_body(body);
    let code = status.as_u16();
    let kind = match code {
        401 | 403 => OracleErrorKind::AuthFailed,
        429 => OracleErrorKind::RateLimited {
            retry_after_ms: parse_retry_after_ms(headers),
        },
        408 | 504 => OracleErrorKind::Timeout,
        500..=599 => OracleErrorKind::Unavailable,
        400 | 413 | 422 if is_context_overflow(body) => OracleErrorKind::ContextOverflow,
        _ => OracleErrorKind::InvalidRequest,
    };

    KernelError::oracle(
        kind,
        format!("provider '{provider}' HTTP {code}: {summary}"),
    )
}

/// Classifies a structured vendor error frame received inside an SSE stream into [`KernelError::Oracle`].
pub fn classify_stream_error(provider: &str, payload: StreamErrorPayload<'_>) -> KernelError {
    let summary = summarize_body(payload.message);
    let code = payload
        .code
        .map(|raw| raw.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let vendor_kind = payload
        .kind
        .map(|raw| raw.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let matches_any = |candidates: &[&str]| {
        code.as_deref().is_some_and(|val| candidates.contains(&val))
            || vendor_kind
                .as_deref()
                .is_some_and(|val| candidates.contains(&val))
    };

    let kind = if is_context_overflow(payload.message)
        || matches_any(&["context_length_exceeded", "request_too_large"])
    {
        OracleErrorKind::ContextOverflow
    } else if matches!(payload.status, Some(401 | 403))
        || matches_any(&[
            "authentication_error",
            "permission_error",
            "unauthenticated",
            "permission_denied",
            "invalid_api_key",
        ])
    {
        OracleErrorKind::AuthFailed
    } else if payload.status == Some(429)
        || matches_any(&[
            "rate_limit_error",
            "rate_limit_exceeded",
            "resource_exhausted",
            "too_many_requests",
        ])
    {
        OracleErrorKind::RateLimited {
            retry_after_ms: None,
        }
    } else if matches!(payload.status, Some(408 | 504))
        || matches_any(&["timeout", "request_timeout", "deadline_exceeded"])
    {
        OracleErrorKind::Timeout
    } else if payload.status.is_some_and(|s| (500..=599).contains(&s))
        || matches_any(&[
            "overloaded_error",
            "api_error",
            "server_error",
            "unavailable",
            "internal",
            "internal_error",
            "service_unavailable",
        ])
    {
        OracleErrorKind::Unavailable
    } else if payload.status.is_some_and(|s| (400..=499).contains(&s))
        || matches_any(&[
            "invalid_request_error",
            "invalid_argument",
            "not_found_error",
            "not_found",
            "insufficient_quota",
            "billing_hard_limit_reached",
            "bad_request",
        ])
    {
        OracleErrorKind::InvalidRequest
    } else {
        OracleErrorKind::Unavailable
    };

    KernelError::oracle(
        kind,
        format!("provider '{provider}' stream error: {summary}"),
    )
}

/// Classifies an upstream transport / streaming failure from `reqwest`.
pub fn classify_reqwest_error(
    provider: &str,
    err: &reqwest::Error,
    emitted_any_delta: bool,
) -> KernelError {
    let kind = if emitted_any_delta {
        OracleErrorKind::StreamInterrupted
    } else if err.is_timeout() {
        OracleErrorKind::Timeout
    } else {
        OracleErrorKind::Unavailable
    };
    KernelError::oracle(
        kind,
        format!("provider '{provider}' transport error: {err}"),
    )
}

/// Parses RFC 9110 `Retry-After` (delta-seconds or HTTP-date) and vendor `retry-after-ms` headers.
pub fn parse_retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    if let Some(ms_val) = headers
        .get("retry-after-ms")
        .and_then(|val| val.to_str().ok())
        .map(str::trim)
        && let Some(ms) = parse_non_negative_ms(ms_val, 1.0)
    {
        return Some(ms);
    }

    let raw = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|val| val.to_str().ok())?
        .trim();
    if let Some(ms) = parse_non_negative_ms(raw, 1_000.0) {
        return Some(ms);
    }

    let target = httpdate::parse_http_date(raw).ok()?;
    let delta = target.duration_since(SystemTime::now()).unwrap_or_default();
    Some(u64::try_from(delta.as_millis()).unwrap_or(u64::MAX))
}

/// Checks whether a 4xx vendor error payload indicates context-window overflow.
pub fn is_context_overflow(body: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "context_length_exceeded",
        "maximum context length",
        "exceeds the context window",
        "prompt is too long",
        "input is too long",
        "exceed context limit",
        "exceeds the maximum number of tokens",
        "token count exceeds",
        "input token count",
        "too many tokens",
        "request_too_large",
    ];
    let lower = body.to_ascii_lowercase();
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn parse_non_negative_ms(raw: &str, scale: f64) -> Option<u64> {
    if let Ok(int_val) = raw.parse::<u64>() {
        let factor = if scale >= 1_000.0 { 1_000 } else { 1 };
        return Some(int_val.saturating_mul(factor));
    }
    let float_val: f64 = raw.parse().ok()?;
    if !float_val.is_finite() || float_val < 0.0 {
        return None;
    }
    let scaled = (float_val * scale).round();
    if scaled >= 18_446_744_073_709_551_615.0 {
        return Some(u64::MAX);
    }
    let formatted = format!("{scaled:.0}");
    formatted.parse::<u64>().ok()
}

fn summarize_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "(empty response body)".to_owned();
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(msg) = val
            .pointer("/error/message")
            .or_else(|| val.pointer("/message"))
            .and_then(serde_json::Value::as_str)
    {
        return truncate_chars(msg.trim(), MAX_ERROR_BODY_CHARS);
    }
    truncate_chars(trimmed, MAX_ERROR_BODY_CHARS)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}
