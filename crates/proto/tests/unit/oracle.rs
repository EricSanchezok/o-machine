// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `proto::oracle` (`RetryPolicy` and `MediaPolicy`) bounds, serialization, and
//! Full-Jitter backoff math.

use proto::oracle::{
    DEFAULT_ORACLE_MAX_IMAGE_BYTES, DEFAULT_ORACLE_MAX_INLINE_BLOBS_PER_REQUEST,
    DEFAULT_ORACLE_MAX_INLINE_TOTAL_BYTES, DEFAULT_ORACLE_MAX_OTHER_MEDIA_BYTES,
    DEFAULT_ORACLE_MAX_PDF_BYTES, DEFAULT_ORACLE_MAX_PDF_PAGES,
    DEFAULT_ORACLE_MAX_RETRIES_PER_TARGET, DEFAULT_ORACLE_MAX_RETRY_AFTER_MS,
    DEFAULT_ORACLE_RETRY_INITIAL_DELAY_MS, DEFAULT_ORACLE_RETRY_MAX_DELAY_MS,
    DEFAULT_ORACLE_TARGET_IMAGE_BYTES, MAX_ORACLE_IMAGE_BYTES, MAX_ORACLE_IMAGE_EDGE_PX,
    MAX_ORACLE_INLINE_BLOBS_PER_REQUEST, MAX_ORACLE_INLINE_TOTAL_BYTES,
    MAX_ORACLE_OTHER_MEDIA_BYTES, MAX_ORACLE_PDF_BYTES, MAX_ORACLE_PDF_PAGES,
    MAX_ORACLE_RETRIES_PER_TARGET, MAX_ORACLE_RETRY_AFTER_MS, MAX_ORACLE_RETRY_DELAY_MS,
    MIN_ORACLE_IMAGE_EDGE_PX, MediaPolicy, RetryPolicy,
};

use crate::TestResult;

#[test]
fn retry_policy_defaults_round_trip_and_validate() -> TestResult {
    let default = RetryPolicy::default();
    assert_eq!(
        default.max_retries_per_target,
        DEFAULT_ORACLE_MAX_RETRIES_PER_TARGET
    );
    assert_eq!(
        default.initial_delay_ms,
        DEFAULT_ORACLE_RETRY_INITIAL_DELAY_MS
    );
    assert_eq!(default.max_delay_ms, DEFAULT_ORACLE_RETRY_MAX_DELAY_MS);
    assert_eq!(
        default.max_retry_after_ms,
        DEFAULT_ORACLE_MAX_RETRY_AFTER_MS
    );
    assert!(default.validate().is_ok());

    let parsed: RetryPolicy = serde_json::from_str("{}")?;
    assert_eq!(parsed, default);

    let disabled = RetryPolicy::disabled();
    assert_eq!(disabled.max_retries_per_target, 0);
    assert!(disabled.validate().is_ok());
    assert_eq!(disabled.compute_delay_ms(0, None, 0.5), None);
    Ok(())
}

#[test]
fn retry_policy_rejects_out_of_range_bounds() {
    let too_many = RetryPolicy {
        max_retries_per_target: MAX_ORACLE_RETRIES_PER_TARGET + 1,
        ..RetryPolicy::default()
    };
    assert!(too_many.validate().is_err());

    let inverted_delays = RetryPolicy {
        initial_delay_ms: 5_000,
        max_delay_ms: 1_000,
        ..RetryPolicy::default()
    };
    assert!(inverted_delays.validate().is_err());

    let excessive_delay = RetryPolicy {
        max_delay_ms: MAX_ORACLE_RETRY_DELAY_MS + 1,
        ..RetryPolicy::default()
    };
    assert!(excessive_delay.validate().is_err());

    let excessive_retry_after = RetryPolicy {
        max_retry_after_ms: MAX_ORACLE_RETRY_AFTER_MS + 1,
        ..RetryPolicy::default()
    };
    assert!(excessive_retry_after.validate().is_err());
}

#[test]
fn retry_policy_full_jitter_and_retry_after_floor_behave_deterministically() {
    let policy = RetryPolicy {
        max_retries_per_target: 3,
        initial_delay_ms: 500,
        max_delay_ms: 1_500,
        max_retry_after_ms: 5_000,
    };

    // Attempt 0 ceiling = 500ms; Attempt 1 ceiling = 1000ms; Attempt 2 ceiling = 1500ms (clamped).
    assert_eq!(policy.compute_delay_ms(0, None, 0.0), Some(0));
    assert_eq!(policy.compute_delay_ms(0, None, 0.5), Some(250));
    assert_eq!(policy.compute_delay_ms(0, None, 1.0), Some(500));
    assert_eq!(policy.compute_delay_ms(1, None, 1.0), Some(1_000));
    assert_eq!(policy.compute_delay_ms(2, None, 1.0), Some(1_500));
    assert_eq!(policy.compute_delay_ms(3, None, 0.5), None);

    // Non-finite or out-of-range jitter inputs clamp safely into [0.0, 1.0].
    assert_eq!(policy.compute_delay_ms(0, None, f64::NAN), Some(0));
    assert_eq!(policy.compute_delay_ms(0, None, -0.5), Some(0));
    assert_eq!(policy.compute_delay_ms(0, None, 2.5), Some(500));

    // Retry-After acts as a floor up to max_retry_after_ms and disqualifies above it.
    assert_eq!(policy.compute_delay_ms(0, Some(2_000), 0.5), Some(2_000));
    assert_eq!(policy.compute_delay_ms(1, Some(100), 1.0), Some(1_000));
    assert_eq!(policy.compute_delay_ms(0, Some(5_000), 0.0), Some(5_000));
    assert_eq!(policy.compute_delay_ms(0, Some(5_001), 0.5), None);
}

#[test]
fn media_policy_defaults_round_trip_and_validate() -> TestResult {
    let default = MediaPolicy::default();
    assert_eq!(
        default.target_image_bytes,
        DEFAULT_ORACLE_TARGET_IMAGE_BYTES
    );
    assert_eq!(default.max_image_bytes, DEFAULT_ORACLE_MAX_IMAGE_BYTES);
    assert_eq!(default.max_image_edge_px, None);
    assert_eq!(default.max_pdf_bytes, DEFAULT_ORACLE_MAX_PDF_BYTES);
    assert_eq!(default.max_pdf_pages, DEFAULT_ORACLE_MAX_PDF_PAGES);
    assert_eq!(
        default.max_other_media_bytes,
        DEFAULT_ORACLE_MAX_OTHER_MEDIA_BYTES
    );
    assert_eq!(
        default.max_inline_blobs_per_request,
        DEFAULT_ORACLE_MAX_INLINE_BLOBS_PER_REQUEST
    );
    assert_eq!(
        default.max_inline_total_bytes,
        DEFAULT_ORACLE_MAX_INLINE_TOTAL_BYTES
    );
    assert!(default.validate().is_ok());

    let parsed: MediaPolicy = serde_json::from_str("{}")?;
    assert_eq!(parsed, default);

    let unknown: Result<MediaPolicy, _> = serde_json::from_str(r#"{"unknown_field": 1}"#);
    assert!(unknown.is_err());

    let explicit_edge = MediaPolicy {
        max_image_edge_px: Some(1_568),
        max_inline_blobs_per_request: 0,
        ..MediaPolicy::default()
    };
    assert!(explicit_edge.validate().is_ok());
    Ok(())
}

#[test]
fn media_policy_rejects_out_of_range_and_inverted_bounds() {
    let invalid_cases = [
        MediaPolicy {
            target_image_bytes: 0,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            target_image_bytes: 4 * 1024 * 1024,
            max_image_bytes: 3 * 1024 * 1024,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_image_bytes: 0,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_image_bytes: MAX_ORACLE_IMAGE_BYTES + 1,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_image_edge_px: Some(MIN_ORACLE_IMAGE_EDGE_PX - 1),
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_image_edge_px: Some(MAX_ORACLE_IMAGE_EDGE_PX + 1),
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_pdf_bytes: 0,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_pdf_bytes: MAX_ORACLE_PDF_BYTES + 1,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_pdf_pages: 0,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_pdf_pages: MAX_ORACLE_PDF_PAGES + 1,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_other_media_bytes: 0,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_other_media_bytes: MAX_ORACLE_OTHER_MEDIA_BYTES + 1,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_inline_blobs_per_request: MAX_ORACLE_INLINE_BLOBS_PER_REQUEST + 1,
            ..MediaPolicy::default()
        },
        MediaPolicy {
            max_inline_total_bytes: MAX_ORACLE_INLINE_TOTAL_BYTES + 1,
            ..MediaPolicy::default()
        },
    ];
    for policy in invalid_cases {
        assert!(
            policy.validate().is_err(),
            "expected invalid MediaPolicy to fail validation: {policy:?}"
        );
    }
}
