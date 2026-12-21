// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for subprotocol negotiation, bearer parsing, RFC 9110 `Range`, and URL helpers.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use gateway::codec::CodecKind;
use gateway::error::GatewayError;
use gateway::protocol::{
    ByteRange, SUBPROTOCOL_GZIP, SUBPROTOCOL_JSON, build_ws_url,
    format_attachment_content_disposition, is_loopback_endpoint, is_secure_or_loopback_endpoint,
    normalize_endpoint_url, parse_bearer_authorization, parse_ip_net, parse_ws_subprotocols,
    percent_decode_utf8, percent_encode_utf8, resolve_client_ip_from_xff, sanitize_header_filename,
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

    let limit = std::num::NonZeroU64::new(4).ok_or("nonzero")?;
    for (spec, end) in [("bYtes=5-", 8), ("bytes=5-12", 12), ("bytes=-10", 99)] {
        assert_eq!(
            ByteRange::parse_with_open_end_limit(spec, 100, limit)?.end,
            end
        );
    }
    assert_eq!(ByteRange::parse("bytes=5-", u64::MAX)?.end, u64::MAX - 1);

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
fn manual_endpoints_keep_ws_aliases_but_http_services_require_http() -> TestResult {
    use gateway::protocol::{normalize_direct_endpoint_url, normalize_http_base_url};
    assert_eq!(
        normalize_direct_endpoint_url("wss://host.test/")?,
        "https://host.test"
    );
    assert!(normalize_http_base_url("wss://host.test/").is_err());
    let managed = format!("iroh://{}", "a".repeat(64));
    assert!(normalize_direct_endpoint_url(&managed).is_err());
    assert!(normalize_http_base_url(&managed).is_err());
    assert_eq!(normalize_endpoint_url(&managed)?, managed);
    assert_eq!(
        normalize_http_base_url("https://host.test/v1/")?,
        "https://host.test/v1"
    );
    Ok(())
}

#[test]
fn url_normalization_and_header_filename_sanitization() -> TestResult {
    assert_eq!(
        normalize_endpoint_url("http://127.0.0.1:8080/")?,
        "http://127.0.0.1:8080"
    );
    assert_eq!(
        normalize_endpoint_url("wss://example.com/api/")?,
        "https://example.com/api"
    );
    assert_eq!(
        build_ws_url("http://127.0.0.1:8080", "/v1/data?kind=cli")?,
        "ws://127.0.0.1:8080/v1/data?kind=cli"
    );
    assert_eq!(
        build_ws_url("https://gateway.example.com/", "/v1/extension")?,
        "wss://gateway.example.com/v1/extension"
    );
    assert!(normalize_endpoint_url("ftp://example.com").is_err());

    assert!(is_loopback_endpoint("http://127.0.0.1:8080"));
    assert!(is_loopback_endpoint("HTTP://LOCALHOST:3000/api"));
    assert!(is_loopback_endpoint("http://localhost.:3000/api"));
    assert!(is_loopback_endpoint("ws://[::1]:9000"));
    assert!(is_loopback_endpoint("http://[0:0:0:0:0:0:0:1]:8080"));
    assert!(is_loopback_endpoint("http://[::ffff:127.0.0.1]:8080"));
    assert!(!is_loopback_endpoint("http://127.0.0.1.evil.com"));
    assert!(!is_loopback_endpoint("http://127.0.0.1.evil.com:8080/v1"));
    assert!(!is_loopback_endpoint("http://[::1]evil.com"));
    assert!(!is_loopback_endpoint("http://127.0.0.1@evil.com"));
    assert!(!is_loopback_endpoint("https://gateway.example.com"));
    assert!(!is_loopback_endpoint("https://10.0.0.5:8080"));

    assert_eq!(
        sanitize_header_filename("report\r\nX-Injected: 1.pdf").as_deref(),
        Some("reportX-Injected: 1.pdf")
    );
    assert_eq!(sanitize_header_filename("\r\n\t  "), None);

    let utf8_name = "录屏 2026-12-13 (测试).mov";
    let encoded = percent_encode_utf8(utf8_name);
    assert!(encoded.is_ascii());
    assert_eq!(percent_decode_utf8(&encoded), utf8_name);
    assert_eq!(percent_decode_utf8("plain-report.pdf"), "plain-report.pdf");
    assert_eq!(percent_decode_utf8("100% done.txt"), "100% done.txt");

    assert_eq!(
        format_attachment_content_disposition("report.bin"),
        "attachment; filename=\"report.bin\""
    );
    let cd_utf8 = format_attachment_content_disposition("录屏2026-12-13.mov");
    assert!(cd_utf8.is_ascii());
    assert!(cd_utf8.starts_with("attachment; filename=\"2026-12-13.mov\"; filename*=UTF-8''"));
    assert!(cd_utf8.contains("%E5%BD%95%E5%B1%8F"));
    let cd_all_cjk = format_attachment_content_disposition("中文报告.docx");
    assert!(cd_all_cjk.starts_with("attachment; filename=\"download.docx\"; filename*=UTF-8''"));

    // Path traversal segments and directory separators must be stripped fail-closed (RFC 6266 §4.3).
    assert_eq!(
        sanitize_header_filename("../../etc/passwd").as_deref(),
        Some("passwd")
    );
    assert_eq!(
        sanitize_header_filename("测试/../../evil.sh").as_deref(),
        Some("evil.sh")
    );
    assert_eq!(
        sanitize_header_filename("..\\..\\evil.exe").as_deref(),
        Some("evil.exe")
    );
    assert_eq!(sanitize_header_filename(".."), None);
    assert_eq!(sanitize_header_filename("/../.."), None);
    assert_eq!(sanitize_header_filename("."), None);
    assert_eq!(
        format_attachment_content_disposition("../../etc/passwd"),
        "attachment; filename=\"passwd\""
    );
    assert_eq!(
        format_attachment_content_disposition("..\\..\\evil.exe"),
        "attachment; filename=\"evil.exe\""
    );
    assert_eq!(
        format_attachment_content_disposition("测试/../../evil.sh"),
        "attachment; filename=\"evil.sh\""
    );

    // Malformed percent sequences and invalid UTF-8 bytes fall back lossily without panicking.
    assert_eq!(percent_decode_utf8("bad%ZZname.txt"), "bad%ZZname.txt");
    assert_eq!(percent_decode_utf8("%FF%FE.bin"), "\u{FFFD}\u{FFFD}.bin");

    // Oversized UTF-8 filenames are truncated on valid char boundaries to MAX_BLOB_NAME_BYTES.
    let huge_cjk = "中文文件名".repeat(40); // 600 UTF-8 bytes
    let truncated = sanitize_header_filename(&huge_cjk).ok_or("expected truncated filename")?;
    assert!(truncated.len() <= gateway::protocol::MAX_BLOB_NAME_BYTES);
    Ok(())
}

#[test]
fn secure_or_loopback_endpoint_guardrail_distinguishes_tls_and_loopback() {
    assert!(is_secure_or_loopback_endpoint(
        "https://om.example.com:8443"
    ));
    assert!(is_secure_or_loopback_endpoint("wss://om.example.com/v1"));
    assert!(is_secure_or_loopback_endpoint("http://127.0.0.1:8080"));
    assert!(is_secure_or_loopback_endpoint("http://localhost:8080"));
    assert!(is_secure_or_loopback_endpoint("ws://[::1]:8080"));
    assert!(is_secure_or_loopback_endpoint("  https://a.test/api "));
    let valid_iroh = "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef?relay=https://relay.example.com";
    assert!(is_secure_or_loopback_endpoint(valid_iroh));
    assert!(!is_secure_or_loopback_endpoint("iroh://not-hex"));
    assert_eq!(
        normalize_endpoint_url(
            "IROH://0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF?relay=https://RELAY.EXAMPLE.COM/"
        )
        .ok()
        .as_deref(),
        Some(valid_iroh)
    );
    assert_eq!(
        build_ws_url(valid_iroh, "/v1/data?kind=cli")
            .ok()
            .as_deref(),
        Some("ws://iroh.invalid/v1/data?kind=cli")
    );

    assert!(!is_secure_or_loopback_endpoint("http://203.0.113.5:8080"));
    assert!(!is_secure_or_loopback_endpoint("http://om.example.com"));
    assert!(!is_secure_or_loopback_endpoint("http://127.0.0.1.evil.com"));
    assert!(!is_secure_or_loopback_endpoint("ws://10.0.0.5:8080"));
    assert!(!is_secure_or_loopback_endpoint("ftp://127.0.0.1:8080"));
    assert!(!is_secure_or_loopback_endpoint(""));
}

#[test]
fn ip_net_parsing_and_xff_resolution_prevent_spoofing() -> TestResult {
    let v4_single = parse_ip_net("127.0.0.1")?;
    assert_eq!(v4_single.to_string(), "127.0.0.1/32");
    assert!(v4_single.contains(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(!v4_single.contains(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2))));

    let v4_cidr = parse_ip_net("10.0.0.0/8")?;
    assert!(v4_cidr.contains(IpAddr::V4(Ipv4Addr::new(10, 42, 1, 9))));
    assert!(!v4_cidr.contains(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));
    // IPv4-mapped IPv6 address canonicalizes cleanly to IPv4.
    let mapped_v6: IpAddr = "::ffff:10.9.8.7".parse()?;
    assert!(v4_cidr.contains(mapped_v6));
    let mapped_cidr = parse_ip_net("::ffff:10.0.0.0/104")?;
    assert_eq!(mapped_cidr, v4_cidr);

    let v6_cidr = parse_ip_net("fc00::/7")?;
    assert!(v6_cidr.contains("fd12:3456::1".parse()?));
    assert!(!v6_cidr.contains(IpAddr::V6(Ipv6Addr::LOCALHOST)));

    assert!(parse_ip_net("").is_err());
    assert!(parse_ip_net("10.0.0.0/33").is_err());
    assert!(parse_ip_net("::ffff:10.0.0.0/24").is_err());
    assert!(parse_ip_net("fc00::/129").is_err());
    assert!(parse_ip_net("not-an-ip/24").is_err());

    let peer_direct: IpAddr = "198.51.100.7".parse()?;
    let peer_proxy: IpAddr = "10.0.0.2".parse()?;
    let trusted = vec![parse_ip_net("10.0.0.0/8")?, parse_ip_net("127.0.0.1/32")?];

    // No trusted proxies -> XFF ignored unconditionally.
    assert_eq!(
        resolve_client_ip_from_xff(peer_proxy, &["203.0.113.9"], &[]),
        peer_proxy
    );
    // Untrusted peer attempting XFF spoofing -> XFF ignored unconditionally.
    assert_eq!(
        resolve_client_ip_from_xff(peer_direct, &["203.0.113.9"], &trusted),
        peer_direct
    );
    // Trusted reverse proxy with attacker-spoofed left-most entry -> selects right-most untrusted hop.
    assert_eq!(
        resolve_client_ip_from_xff(peer_proxy, &["1.1.1.1, 203.0.113.9"], &trusted),
        "203.0.113.9".parse::<IpAddr>()?
    );
    // Chained trusted proxies -> skips trusted intermediate hop and stops at real client IP.
    assert_eq!(
        resolve_client_ip_from_xff(
            peer_proxy,
            &["1.1.1.1, 203.0.113.9", "10.0.0.5, 127.0.0.1"],
            &trusted
        ),
        "203.0.113.9".parse::<IpAddr>()?
    );
    // Malformed XFF hop stops safely at last trusted fallback without panicking.
    assert_eq!(
        resolve_client_ip_from_xff(peer_proxy, &["not-an-ip, 10.0.0.9"], &trusted),
        "10.0.0.9".parse::<IpAddr>()?
    );
    // Byte-level XFF parsing resists non-UTF-8 obs-text injection on the left AND supports ip:port hops.
    assert_eq!(
        gateway::resolve_client_ip_from_xff_bytes(
            peer_proxy,
            &[b"\xff\xfe, 203.0.113.42:54321, 10.0.0.5"],
            &trusted
        ),
        "203.0.113.42".parse::<IpAddr>()?
    );
    assert_eq!(
        gateway::resolve_client_ip_from_xff_bytes(
            peer_proxy,
            &[b"[2001:db8::5]:443, 127.0.0.1:8080"],
            &trusted
        ),
        "2001:db8::5".parse::<IpAddr>()?
    );
    Ok(())
}

#[cfg(feature = "server")]
#[test]
fn rate_limiter_enforces_token_bucket_refill_auth_shedding_and_bounded_memory() -> TestResult {
    use gateway::{RateLimitBucket, RateLimitConfig, RateLimiter};

    let cfg = RateLimitConfig {
        enabled: true,
        identity_per_min: 3,
        pair_redeem_per_min: 2,
        auth_failures_per_min: 2,
        ..RateLimitConfig::default()
    };
    let limiter = RateLimiter::new(&cfg);
    let ip_a: IpAddr = "198.51.100.1".parse()?;
    let ip_b: IpAddr = "198.51.100.2".parse()?;

    // Identity bucket: burst of 3 passes, 4th returns retry_after >= 1s, refills after 20s.
    for _ in 0..3 {
        assert!(
            limiter
                .check_and_consume_at(RateLimitBucket::Identity, ip_a, 0)
                .is_ok()
        );
    }
    let retry_secs = limiter
        .check_and_consume_at(RateLimitBucket::Identity, ip_a, 0)
        .err()
        .ok_or("expected 4th identity request to be rate-limited")?;
    assert!(retry_secs >= 1);

    // Distinct IP is isolated.
    assert!(
        limiter
            .check_and_consume_at(RateLimitBucket::Identity, ip_b, 0)
            .is_ok()
    );

    // Auth failure shedding: valid checks never consume budget; 2 penalties shed 3rd attempt.
    for _ in 0..10 {
        assert!(limiter.check_auth_allowed_at(ip_a, 0).is_ok());
    }
    limiter.record_auth_failure_at(ip_a, 0);
    assert!(limiter.check_auth_allowed_at(ip_a, 0).is_ok());
    limiter.record_auth_failure_at(ip_a, 0);
    assert!(limiter.check_auth_allowed_at(ip_a, 0).is_err());
    // Refills after 30_000ms at 2/min.
    assert!(limiter.check_auth_allowed_at(ip_a, 30_000).is_ok());

    // Disabled config bypasses all limits.
    let disabled = RateLimiter::new(&RateLimitConfig::disabled());
    for _ in 0..100 {
        assert!(
            disabled
                .check_and_consume_at(RateLimitBucket::PairRedeem, ip_a, 0)
                .is_ok()
        );
        disabled.record_auth_failure_at(ip_a, 0);
        assert!(disabled.check_auth_allowed_at(ip_a, 0).is_ok());
    }

    // Bounded memory eviction: inserting > 4096 distinct active IPs triggers both stale pruning
    // and least-penalized eviction without unbounded growth or panics.
    let bounded = RateLimiter::new(&RateLimitConfig::default());
    for idx in 0_u32..4_200 {
        let oct2 = u8::try_from((idx >> 8) & 0xFF).unwrap_or(0);
        let oct3 = u8::try_from(idx & 0xFF).unwrap_or(0);
        let synthetic = IpAddr::V4(Ipv4Addr::new(100, 64, oct2, oct3));
        bounded.record_auth_failure_at(synthetic, u64::from(idx));
        assert!(
            bounded
                .check_and_consume_at(RateLimitBucket::Identity, synthetic, u64::from(idx) * 250)
                .is_ok()
        );
    }
    Ok(())
}

#[cfg(feature = "server")]
#[test]
fn rate_limiter_keys_ipv6_by_64_and_refills_without_drift() -> TestResult {
    use gateway::{RateLimitBucket, RateLimitConfig, RateLimiter};

    let limiter = RateLimiter::new(&RateLimitConfig {
        enabled: true,
        identity_per_min: 3,
        pair_redeem_per_min: 2,
        auth_failures_per_min: 2,
        ..RateLimitConfig::default()
    });
    let v6_a: IpAddr = "2001:db8:abcd:1234::1".parse()?;
    let v6_b: IpAddr = "2001:db8:abcd:1234::dead:beef".parse()?;
    let v6_other_64: IpAddr = "2001:db8:abcd:5678::1".parse()?;
    for _ in 0..2 {
        assert!(
            limiter
                .check_and_consume_at(RateLimitBucket::PairRedeem, v6_a, 0)
                .is_ok()
        );
    }
    assert!(
        limiter
            .check_and_consume_at(RateLimitBucket::PairRedeem, v6_b, 0)
            .is_err(),
        "sibling IPv6 address in same /64 must share rate-limit budget"
    );
    assert!(
        limiter
            .check_and_consume_at(RateLimitBucket::PairRedeem, v6_other_64, 0)
            .is_ok()
    );

    // Exact refill without integer truncation drift: 20_000 ms at 3/min = 1 full token (60_000 units).
    let drift_ip: IpAddr = "198.51.100.77".parse()?;
    for _ in 0..3 {
        assert!(
            limiter
                .check_and_consume_at(RateLimitBucket::Identity, drift_ip, 0)
                .is_ok()
        );
    }
    assert!(
        limiter
            .check_and_consume_at(RateLimitBucket::Identity, drift_ip, 19_999)
            .is_err()
    );
    assert!(
        limiter
            .check_and_consume_at(RateLimitBucket::Identity, drift_ip, 20_000)
            .is_ok()
    );
    Ok(())
}
