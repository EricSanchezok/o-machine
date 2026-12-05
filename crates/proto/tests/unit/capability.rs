// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`, `CapabilityExposure`, `<group>__<tool>` bijection, and `CapabilityCall` contracts.

use proto::capability::{
    CapabilityCall, CapabilityExposure, CapabilityGroup, CapabilitySpec, InterruptPolicy,
    KERNEL_GROUP_NAME, decode_capability_name, encode_capability_name, is_valid_capability_name,
    is_valid_encoded_capability_name, is_valid_group_name, sanitize_group_segment,
};
use serde_json::json;

use crate::TestResult;

#[test]
fn capability_group_and_exposure_round_trip_with_clean_defaults() -> TestResult {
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

    assert!(CapabilityExposure::Foreground.allows_foreground());
    assert!(!CapabilityExposure::Foreground.allows_bot());
    assert!(!CapabilityExposure::Bot.allows_foreground());
    assert!(CapabilityExposure::Bot.allows_bot());
    assert!(CapabilityExposure::Both.allows_foreground());
    assert!(CapabilityExposure::Both.allows_bot());

    let group: CapabilityGroup = serde_json::from_value(json!({
        "name": "minecraft",
        "claim": "Control Minecraft client to join worlds, mine, and build",
        "instructions": "Check inventory before crafting.",
        "entries": [{
            "name": "join_world",
            "description": "Connect to Java server",
            "params_schema": { "type": "object" }
        }]
    }))?;
    assert_eq!(group.exposure, CapabilityExposure::Bot);
    assert_eq!(group.entries.len(), 1);
    let spec: &CapabilitySpec = &group.entries[0];
    assert_eq!(spec.locks, Vec::<String>::new());
    assert_eq!(spec.interrupt_policy, InterruptPolicy::Cancel);

    let call = CapabilityCall {
        call_id: "call_01".to_owned(),
        name: encode_capability_name("minecraft", "join_world"),
        args: json!({ "port": 25565 }),
    };
    assert_eq!(call.name, "minecraft__join_world");
    assert_eq!(
        serde_json::from_value::<CapabilityCall>(serde_json::to_value(&call)?)?,
        call
    );
    Ok(())
}

#[test]
fn group_and_tool_name_encoding_is_bijective_and_provider_safe() {
    assert!(is_valid_group_name("minecraft"));
    assert!(is_valid_group_name("node_macbook_shell"));
    assert!(!is_valid_group_name(""));
    assert!(!is_valid_group_name("bad__double"));
    assert!(!is_valid_group_name("bad:colon"));
    assert!(!is_valid_group_name("bad/slash"));

    assert!(is_valid_capability_name("join_world"));
    assert!(!is_valid_capability_name(""));
    assert!(!is_valid_capability_name("bad:tool"));

    assert_eq!(encode_capability_name(KERNEL_GROUP_NAME, "talk"), "talk");
    assert_eq!(decode_capability_name("talk"), (KERNEL_GROUP_NAME, "talk"));

    let encoded = encode_capability_name("minecraft", "join_world");
    assert_eq!(encoded, "minecraft__join_world");
    assert_eq!(
        decode_capability_name(&encoded),
        ("minecraft", "join_world")
    );

    assert_eq!(
        sanitize_group_segment("node:macbook/dev"),
        "node_macbook_dev"
    );
    assert_eq!(sanitize_group_segment(":::"), "remote");

    assert!(is_valid_encoded_capability_name("talk"));
    assert!(is_valid_encoded_capability_name("node_cloud_ws__exec"));
    assert!(!is_valid_encoded_capability_name("kernel__talk"));
    assert!(!is_valid_encoded_capability_name("bad:tool"));
}
