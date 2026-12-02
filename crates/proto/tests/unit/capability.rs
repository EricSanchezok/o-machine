// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InterruptPolicy`, `CapabilitySpec`, and `CapabilityCall` wire defaults and omitting rules.

use proto::SourceId;
use proto::capability::{CapabilityCall, CapabilitySpec, InterruptPolicy};
use serde_json::json;

use crate::TestResult;

#[test]
fn capability_spec_and_call_round_trip_with_minimal_json() -> TestResult {
    for (policy, tag) in [
        (InterruptPolicy::Cancel, "cancel"),
        (InterruptPolicy::Detach, "detach"),
        (InterruptPolicy::Atomic, "atomic"),
    ] {
        assert_eq!(serde_json::to_value(policy)?, json!(tag));
        assert_eq!(
            serde_json::from_value::<InterruptPolicy>(json!(tag))?,
            policy
        );
    }

    let spec: CapabilitySpec = serde_json::from_value(json!({
        "name": "shell_exec",
        "description": "Execute command on node",
        "params_schema": { "type": "object" }
    }))?;
    assert_eq!(spec.scope, None);
    assert_eq!(spec.locks, Vec::<String>::new());
    assert_eq!(spec.interrupt_policy, InterruptPolicy::Cancel);
    assert_eq!(
        serde_json::to_value(&spec)?,
        json!({
            "name": "shell_exec",
            "description": "Execute command on node",
            "params_schema": { "type": "object" },
            "interrupt_policy": "cancel"
        })
    );

    let scoped_call = CapabilityCall {
        call_id: "call_01".to_owned(),
        name: "shell_exec".to_owned(),
        target: Some(SourceId::new("node:macbook")?),
        args: json!({ "cmd": "cargo test" }),
    };
    let encoded = serde_json::to_value(&scoped_call)?;
    assert_eq!(encoded["target"], json!("node:macbook"));
    assert_eq!(
        serde_json::from_value::<CapabilityCall>(encoded)?,
        scoped_call
    );
    Ok(())
}
