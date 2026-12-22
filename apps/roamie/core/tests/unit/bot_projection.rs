// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::contract::bot::BotActivity;
use proto::store::BotSummary;
use serde_json::json;

use super::fixtures::TestResult;

#[test]
fn activity_projection_omits_private_bot_configuration() -> TestResult {
    let summary: BotSummary = serde_json::from_value(json!({
        "id": "bot:1",
        "name": "Research",
        "role": "internal instructions",
        "model": "private route",
        "labels": {"project": "private label"},
        "status": "running",
        "status_note": "Reading",
        "updated_at": 42
    }))?;
    assert_eq!(
        serde_json::to_value(BotActivity::from(&summary))?,
        json!({
            "bot_id": "bot:1",
            "name": "Research",
            "status": "running",
            "status_note": "Reading",
            "updated_at_ms": 42
        })
    );
    Ok(())
}
