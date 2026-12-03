// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for subprotocol negotiation, bearer parsing, RFC 9110 `Range`, and URL helpers.

use gateway::codec::CodecKind;
use gateway::error::GatewayError;
use gateway::protocol::{
    ByteRange, SUBPROTOCOL_GZIP, SUBPROTOCOL_JSON, build_ws_url, is_loopback_base_url,
    normalize_http_base_url, parse_bearer_authorization, parse_ws_subprotocols,
    sanitize_header_filename,
};

use crate::TestResult;

#[test]
fn subprotocol_negotiation_never_echoes_bearer_secret() -> TestResult {
    let offer = parse_ws_subprotocols(["o-machine.v1.gzip, bearer.super-secret-token"])?;
    assert_eq!(offer.codec, CodecKind::GzipJson);
    assert_eq!(offer.echo_subprotocol, Some(SUBPROTOCOL_GZIP));
    assert_eq!(offer.bearer_token.as_deref(), Some("super-secret-token"));

    // Bearer-only header falls back to JSON and echoes nothing (never echoes `bearer.*`).
    let bearer_only = parse_ws_subprotocols(["bearer.only-secret"])?;
    assert_eq!(bearer_only.codec, CodecKind::Json);
    assert_eq!(bearer_only.echo_subprotocol, None);
    assert_eq!(bearer_only.bearer_token.as_deref(), Some("only-secret"));

    // Honors first supported codec in client preference order across multiple header values.
    let multi = parse_ws_subprotocols(["o-machine.v1", "o-machine.v1.gzip"])?;
    assert_eq!(multi.codec, CodecKind::Json);
    assert_eq!(multi.echo_subprotocol, Some(SUBPROTOCOL_JSON));

    // Explicitly offering only an unknown subprotocol fails fast at handshake.
    let Err(err) = parse_ws_subprotocols(["o-machine.v99"]) else {
        return Err("unknown subprotocol must be rejected".into());
    };
    assert!(matches!(err, GatewayError::InvalidArgument(_)));
    Ok(())
}

#[test]
fn bearer_authorization_parsing_is_case_insensitive_and_strict() {
    assert_eq!(
        parse_bearer_authorization("Bearer tok-123").as_deref(),
        Some("tok-123")
    );
    assert_eq!(
        parse_bearer_authorization("  bearer   tok-456  ").as_deref(),
        Some("tok-456")
    );
    assert_eq!(parse_bearer_authorization("Basic dXNlcjpwYXNz"), None);
    assert_eq!(parse_bearer_authorization("Bearer   "), None);
    assert_eq!(parse_bearer_authorization(""), None);
}

#[test]
fn byte_range_parsing_covers_rfc9110_cases() -> TestResult {
    assert_eq!(
        ByteRange::parse("bytes=0-9", 100)?,
        ByteRange { start: 0, end: 9 }
    );
    assert_eq!(ByteRange::parse("bytes=0-9", 100)?.len(), 10);

    // Open-ended range `start-` extends to EOF.
    assert_eq!(
        ByteRange::parse("bytes=90-", 100)?,
        ByteRange { start: 90, end: 99 }
    );

    // Suffix range `-N` resolves last N bytes and clamps to start 0 when N > total.
    assert_eq!(
        ByteRange::parse("bytes=-15", 100)?,
        ByteRange { start: 85, end: 99 }
    );
    assert_eq!(
        ByteRange::parse("bytes=-500", 100)?,
        ByteRange { start: 0, end: 99 }
    );

    // Overshooting end clamps to `total - 1`.
    assert_eq!(
        ByteRange::parse("bytes=50-9999", 100)?,
        ByteRange { start: 50, end: 99 }
    );

    // Unsatisfiable ranges map to `RangeNotSatisfiable` (HTTP 416).
    assert!(matches!(
        ByteRange::parse("bytes=100-105", 100),
        Err(GatewayError::RangeNotSatisfiable { total_bytes: 100 })
    ));
    assert!(matches!(
        ByteRange::parse("bytes=0-0", 0),
        Err(GatewayError::RangeNotSatisfiable { total_bytes: 0 })
    ));
    assert!(matches!(
        ByteRange::parse("bytes=20-10", 100),
        Err(GatewayError::RangeNotSatisfiable { total_bytes: 100 })
    ));
    assert!(matches!(
        ByteRange::parse("bytes=-0", 100),
        Err(GatewayError::RangeNotSatisfiable { total_bytes: 100 })
    ));

    // Multi-range and non-bytes units are rejected as invalid arguments.
    assert!(matches!(
        ByteRange::parse("bytes=0-1, 4-5", 100),
        Err(GatewayError::InvalidArgument(_))
    ));
    assert!(matches!(
        ByteRange::parse("items=0-5", 100),
        Err(GatewayError::InvalidArgument(_))
    ));
    Ok(())
}

#[test]
fn url_normalization_and_header_filename_sanitization() -> TestResult {
    assert_eq!(
        normalize_http_base_url("http://127.0.0.1:8080/")?,
        "http://127.0.0.1:8080"
    );
    assert_eq!(
        normalize_http_base_url("wss://example.com/api/")?,
        "https://example.com/api"
    );
    assert_eq!(
        build_ws_url("http://127.0.0.1:8080", "/v1/data?kind=cli")?,
        "ws://127.0.0.1:8080/v1/data?kind=cli"
    );
    assert_eq!(
        build_ws_url("https://gateway.example.com/", "/v1/capability")?,
        "wss://gateway.example.com/v1/capability"
    );
    assert!(normalize_http_base_url("ftp://example.com").is_err());

    assert!(is_loopback_base_url("http://127.0.0.1:8080"));
    assert!(is_loopback_base_url("http://localhost:3000/api"));
    assert!(is_loopback_base_url("ws://[::1]:9000"));
    assert!(!is_loopback_base_url("https://gateway.example.com"));
    assert!(!is_loopback_base_url("https://10.0.0.5:8080"));

    assert_eq!(
        sanitize_header_filename("report\r\nX-Injected: 1.pdf").as_deref(),
        Some("reportX-Injected: 1.pdf")
    );
    assert_eq!(sanitize_header_filename("\r\n\t  "), None);
    Ok(())
}
