// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `KernelError`, `StoreErrorKind`, and `OracleErrorKind` classification, codes, and retryability.

use kernel::{KernelError, OracleErrorKind, StoreErrorKind};
use proto::{BlobId, BotId, SourceId};

use crate::TestResult;

#[test]
fn error_codes_and_retryability_match_failure_semantics() -> TestResult {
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

    let timed_out = KernelError::CapabilityTimeout {
        name: "browser__render".to_owned(),
        timeout_ms: 5_000,
    };
    assert_eq!(timed_out.code(), "capability_timeout");
    assert!(timed_out.is_retryable());

    let missing_blob = KernelError::BlobNotFound(BlobId::new("sha256:abc")?);
    assert_eq!(missing_blob.code(), "blob_not_found");
    assert!(!missing_blob.is_retryable());

    let bot_id = BotId::new("bot_1")?;
    assert_eq!(
        KernelError::BotNotFound(bot_id.clone()).code(),
        "bot_not_found"
    );
    assert_eq!(KernelError::BotClosed(bot_id).code(), "bot_closed");
    assert_eq!(
        KernelError::BotHopLimitExceeded { max_hops: 8 }.code(),
        "bot_hop_limit_exceeded"
    );
    assert_eq!(
        KernelError::GuardrailExceeded {
            actor: "bot_1".to_owned(),
            reason: "stuck".to_owned(),
        }
        .code(),
        "guardrail_exceeded"
    );

    let saturated = KernelError::InboxSaturated { max_depth: 1024 };
    assert_eq!(saturated.code(), "inbox_saturated");
    assert!(saturated.is_retryable());
    Ok(())
}
