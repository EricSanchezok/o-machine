// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Disjoint `Usage` token math, `NaN`/negative cost sanitization, and `UsageSummary` accumulation.

use kernel::telemetry::{Usage, UsageSummary};

#[test]
fn disjoint_token_partitions_and_cost_sanitization_prevent_double_counting_and_nan_poison() {
    let usage = Usage {
        model: "claude-sonnet-4-5".to_owned(),
        vendor: "anthropic".to_owned(),
        input_tokens: 500,
        cached_read_tokens: 10_000,
        cached_write_tokens: 2_000,
        output_tokens: 300,
        reasoning_tokens: 1_200,
        cost_usd: Some(0.045),
        ttft_ms: Some(180),
        latency_ms: 950,
    };

    assert_eq!(usage.total_input_tokens(), 12_500);
    assert_eq!(usage.total_output_tokens(), 1_500);
    assert_eq!(usage.total_context_tokens(), 14_000);

    let mut summary = UsageSummary::default();
    summary.accumulate(&usage);

    // Poisoned NaN / negative / Infinite cost entries must never corrupt running totals.
    for bad_cost in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -5.0] {
        summary.accumulate(&Usage {
            cost_usd: Some(bad_cost),
            ..usage.clone()
        });
    }

    assert_eq!(summary.calls, 5);
    assert_eq!(summary.cached_write_tokens, 10_000);
    assert_eq!(summary.reasoning_tokens, 6_000);
    assert!((summary.cost_usd - 0.045).abs() < 1e-12);
}
