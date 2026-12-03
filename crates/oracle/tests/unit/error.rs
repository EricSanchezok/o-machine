// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for HTTP status, `Retry-After`, and vendor context-overflow classification.

use std::time::{Duration, SystemTime};

use kernel::{KernelError, OracleErrorKind};
use oracle::error::{classify_http_error, is_context_overflow, parse_retry_after_ms};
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
