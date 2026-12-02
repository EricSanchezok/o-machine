// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `JobBudget` overlay merging, JSON wire omission of `None` ceilings, and `Heartbeat` cloning.

use kernel::worker::{Heartbeat, JobBudget};
use serde_json::json;

use crate::TestResult;

#[test]
fn job_budget_merges_explicit_overrides_and_omits_unset_wire_fields() -> TestResult {
    let default_budget = JobBudget::default();
    assert_eq!(serde_json::to_value(&default_budget)?, json!({}));

    let fallback = JobBudget {
        max_steps: Some(200),
        max_duration_ms: None,
        max_tokens: Some(500_000),
        max_cost_usd: Some(5.0),
    };
    let per_job = JobBudget {
        max_steps: None,
        max_duration_ms: Some(2_700_000),
        max_tokens: Some(100_000),
        max_cost_usd: None,
    };

    let merged = per_job.merged_with(&fallback);
    assert_eq!(merged.max_steps, Some(200));
    assert_eq!(merged.max_duration_ms, Some(2_700_000));
    assert_eq!(merged.max_tokens, Some(100_000));
    assert_eq!(merged.max_cost_usd, Some(5.0));

    let hb = Heartbeat::new();
    let hb_clone = hb.clone();
    hb_clone.touch();
    hb.touch();
    Ok(())
}
