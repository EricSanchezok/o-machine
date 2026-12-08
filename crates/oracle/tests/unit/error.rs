// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for HTTP status, `Retry-After`, and vendor context-overflow classification.

use std::time::{Duration, SystemTime};

use kernel::{KernelError, OracleErrorKind};
use oracle::error::{
    StreamErrorPayload, classify_http_error, classify_stream_error, is_context_overflow,
    parse_retry_after_ms,
};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

use crate::TestResult;

#[test]
fn http_errors_classify_auth_rate_limit_timeout_unavailable_and_overflow() {
    let empty = HeaderMap::new();
    assert!(matches!(
        classify_http_error("openai", StatusCode::UNAUTHORIZED, &empty, "{}"),
        KernelError::Oracle {
            kind: OracleErrorKind::AuthFailed,
            ..
        }
    ));
    assert!(matches!(
        classify_http_error("openai", StatusCode::GATEWAY_TIMEOUT, &empty, ""),
        KernelError::Oracle {
            kind: OracleErrorKind::Timeout,
            ..
        }
    ));
    assert!(matches!(
        classify_http_error("openai", StatusCode::SERVICE_UNAVAILABLE, &empty, ""),
        KernelError::Oracle {
            kind: OracleErrorKind::Unavailable,
            ..
        }
    ));

    let overflow_body =
        r#"{"error":{"message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#;
    assert!(matches!(
        classify_http_error("anthropic", StatusCode::BAD_REQUEST, &empty, overflow_body),
        KernelError::Oracle {
            kind: OracleErrorKind::ContextOverflow,
            ..
        }
    ));
    assert!(is_context_overflow("context_length_exceeded"));
    assert!(is_context_overflow(
        "Input token count exceeds the maximum number of tokens"
    ));
    assert!(!is_context_overflow("invalid JSON schema for tool"));

    let mut headers = HeaderMap::new();
    headers.insert(RETRY_AFTER, HeaderValue::from_static("2.5"));
    assert!(matches!(
        classify_http_error(
            "openai",
            StatusCode::TOO_MANY_REQUESTS,
            &headers,
            "slow down"
        ),
        KernelError::Oracle {
            kind: OracleErrorKind::RateLimited {
                retry_after_ms: Some(2_500)
            },
            ..
        }
    ));
}

#[test]
fn retry_after_parses_ms_header_seconds_and_http_date() -> TestResult {
    let mut ms_headers = HeaderMap::new();
    ms_headers.insert("retry-after-ms", HeaderValue::from_static("750"));
    assert_eq!(parse_retry_after_ms(&ms_headers), Some(750));

    let future = SystemTime::now() + Duration::from_secs(30);
    let formatted = httpdate::fmt_http_date(future);
    let mut date_headers = HeaderMap::new();
    date_headers.insert(RETRY_AFTER, HeaderValue::from_str(&formatted)?);
    let parsed = parse_retry_after_ms(&date_headers).ok_or("expected http-date retry_after")?;
    assert!((25_000..=35_000).contains(&parsed));
    Ok(())
}

fn assert_stream_kind(
    provider: &str,
    status: Option<u16>,
    code: Option<&str>,
    kind: Option<&str>,
    message: &str,
    expected: OracleErrorKind,
) {
    let payload = StreamErrorPayload {
        status,
        code,
        kind,
        message,
    };
    let err = classify_stream_error(provider, payload);
    assert!(
        matches!(err, KernelError::Oracle { kind: actual, .. } if actual == expected),
        "provider={provider} payload={payload:?} expected={expected:?} got={err:?}"
    );
}

#[test]
fn stream_errors_classify_structured_vendor_codes_across_all_protocols() {
    let rate_limit = OracleErrorKind::RateLimited {
        retry_after_ms: None,
    };
    assert_stream_kind(
        "anthropic",
        None,
        None,
        Some("rate_limit_error"),
        "slow",
        rate_limit,
    );
    assert_stream_kind(
        "anthropic",
        None,
        None,
        Some("overloaded_error"),
        "busy",
        OracleErrorKind::Unavailable,
    );
    assert_stream_kind(
        "anthropic",
        None,
        None,
        Some("invalid_request_error"),
        "bad",
        OracleErrorKind::InvalidRequest,
    );
    assert_stream_kind(
        "anthropic",
        None,
        None,
        Some("authentication_error"),
        "key",
        OracleErrorKind::AuthFailed,
    );
    assert_stream_kind(
        "openai",
        None,
        Some("context_length_exceeded"),
        Some("invalid_request_error"),
        "long",
        OracleErrorKind::ContextOverflow,
    );
    assert_stream_kind(
        "openai",
        None,
        Some("rate_limit_exceeded"),
        None,
        "slow",
        rate_limit,
    );
    assert_stream_kind(
        "openai",
        None,
        Some("insufficient_quota"),
        None,
        "quota",
        OracleErrorKind::InvalidRequest,
    );
    assert_stream_kind(
        "gemini",
        Some(429),
        None,
        Some("RESOURCE_EXHAUSTED"),
        "quota",
        rate_limit,
    );
    assert_stream_kind(
        "gemini",
        Some(504),
        None,
        Some("DEADLINE_EXCEEDED"),
        "timeout",
        OracleErrorKind::Timeout,
    );
    assert_stream_kind(
        "gemini",
        Some(400),
        None,
        Some("INVALID_ARGUMENT"),
        "bad",
        OracleErrorKind::InvalidRequest,
    );
    assert_stream_kind(
        "custom",
        None,
        None,
        None,
        "transient backend blip",
        OracleErrorKind::Unavailable,
    );
}
