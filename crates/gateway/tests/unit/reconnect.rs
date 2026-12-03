// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for [`ReconnectPolicy`] Exponential Backoff + Full Jitter and token redaction.

use std::time::Duration;

use gateway::{GatewayClientConfig, ReconnectPolicy};

use crate::TestResult;

#[test]
fn reconnect_policy_respects_exponential_ceiling_and_max_attempts() -> TestResult {
    let policy = ReconnectPolicy {
        initial_delay: Duration::from_millis(100),
        max_delay: Duration::from_millis(1_000),
        max_attempts: Some(5),
    };

    for attempt in 0..5 {
        let cap_ms = 100_u64.saturating_mul(1_u64 << attempt).min(1_000);
        for _ in 0..32 {
            let Some(delay) = policy.next_delay(attempt) else {
                return Err("attempt below max_attempts must return Some".into());
            };
            assert!(
                delay <= Duration::from_millis(cap_ms),
                "jittered delay {delay:?} exceeded ceiling {cap_ms}ms on attempt {attempt}"
            );
        }
    }

    assert_eq!(policy.next_delay(5), None);
    assert_eq!(policy.next_delay(100), None);
    Ok(())
}

#[test]
fn client_config_debug_redacts_bearer_secret() {
    let cfg = GatewayClientConfig::new("http://127.0.0.1:8080", "om-super-secret-token-xyz");
    let rendered = format!("{cfg:?}");
    assert!(!rendered.contains("om-super-secret-token-xyz"));
    assert!(rendered.contains("[REDACTED]"));
}
