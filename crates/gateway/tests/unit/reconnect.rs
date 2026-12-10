// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for [`ReconnectPolicy`] Exponential Backoff + Full Jitter and token redaction.

use std::time::Duration;

use gateway::{ClientConfig, GatewayError, OMachineClient, ReconnectPolicy};

use crate::TestResult;

#[test]
fn reconnect_policy_respects_exponential_ceiling_and_max_attempts() {
    let policy = ReconnectPolicy {
        initial_delay: Duration::from_millis(100),
        max_delay: Duration::from_millis(1_000),
        max_attempts: Some(5),
    };

    for (attempt, expected_cap_ms) in [100_u64, 200, 400, 800, 1_000].into_iter().enumerate() {
        let attempt = u32::try_from(attempt).unwrap_or(u32::MAX);
        assert_eq!(policy.compute_delay(attempt, 0.0), Some(Duration::ZERO));
        assert_eq!(
            policy.compute_delay(attempt, 0.5),
            Some(Duration::from_millis(expected_cap_ms / 2))
        );
        assert_eq!(
            policy.compute_delay(attempt, 1.0),
            Some(Duration::from_millis(expected_cap_ms))
        );
        // Out-of-range and NaN jitter inputs clamp safely into [0, ceiling].
        assert_eq!(policy.compute_delay(attempt, -0.5), Some(Duration::ZERO));
        assert_eq!(
            policy.compute_delay(attempt, 2.0),
            Some(Duration::from_millis(expected_cap_ms))
        );
        assert_eq!(
            policy.compute_delay(attempt, f64::NAN),
            Some(Duration::from_millis(expected_cap_ms))
        );
    }

    assert_eq!(policy.next_delay(5), None);
    assert_eq!(policy.next_delay(100), None);
}

#[test]
fn client_config_debug_redacts_bearer_secret() {
    let cfg = ClientConfig::new("http://127.0.0.1:8080", "om-super-secret-token-xyz");
    let rendered = format!("{cfg:?}");
    assert!(!rendered.contains("om-super-secret-token-xyz"));
    assert!(rendered.contains("[REDACTED]"));
}

#[tokio::test]
async fn wss_connect_never_panics_under_dual_rustls_providers() -> TestResult {
    // Regression guard: when built under `--workspace`, feature unification enables both
    // `rustls/ring` and `rustls/aws-lc-rs`. Dialing `wss://` via `gateway` must use an explicit
    // `rustls::ClientConfig` rather than panicking on implicit process CryptoProvider discovery.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let accept_task = tokio::spawn(async move {
        let _ = listener.accept().await;
    });

    let mut cfg = ClientConfig::new(format!("https://127.0.0.1:{}", addr.port()), "om1_test");
    cfg.connect_timeout = Duration::from_secs(3);
    let client = OMachineClient::new(cfg)?;
    let Err(err) = client.connect_data("test").await else {
        return Err("unexpected TLS success against plain TCP socket".into());
    };
    let _ = accept_task.await;
    assert!(
        matches!(err, GatewayError::WebSocket(_) | GatewayError::Timeout(_)),
        "expected clean transport error instead of panic, got: {err:?}"
    );
    Ok(())
}
