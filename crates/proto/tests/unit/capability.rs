// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`, `AgentExposure`, `<group>__<tool>` bijection, and `CapabilityCall` contracts.

use proto::CapabilityOutput;
use proto::capability::{
    AgentExposure, CapabilityCall, CapabilityGroup, CapabilitySpec, InterruptPolicy,
    KERNEL_GROUP_NAME, decode_capability_name, encode_capability_name, format_capability_error,
    is_valid_capability_name, is_valid_encoded_capability_name, is_valid_group_name,
    sanitize_group_segment,
};
use proto::event::Part;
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

    assert!(AgentExposure::Foreground.allows_foreground());
    assert!(!AgentExposure::Foreground.allows_bot());
    assert!(!AgentExposure::Bot.allows_foreground());
    assert!(AgentExposure::Bot.allows_bot());
    assert!(AgentExposure::Both.allows_foreground());
    assert!(AgentExposure::Both.allows_bot());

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
    assert_eq!(group.exposure, AgentExposure::Bot);
    assert_eq!(group.entries.len(), 1);
    let spec: &CapabilitySpec = &group.entries[0];
    assert_eq!(spec.locks, Vec::<String>::new());
    assert_eq!(spec.interrupt_policy, InterruptPolicy::Cancel);

    let call = CapabilityCall::new(
        "call_01",
        encode_capability_name("minecraft", "join_world"),
        json!({ "port": 25565 }),
    );
    assert_eq!(call.name, "minecraft__join_world");
    assert_eq!(call.args_parse_error, None);
    let call_json = serde_json::to_value(&call)?;
    assert!(
        call_json.get("args_parse_error").is_none(),
        "empty args_parse_error must be omitted on the wire"
    );
    assert_eq!(serde_json::from_value::<CapabilityCall>(call_json)?, call);

    let malformed_call = CapabilityCall {
        call_id: "call_bad".to_owned(),
        name: "exec".to_owned(),
        args: json!({}),
        args_parse_error: Some("EOF while parsing an object".to_owned()),
    };
    let bad_json = serde_json::to_value(&malformed_call)?;
    assert_eq!(
        bad_json["args_parse_error"],
        json!("EOF while parsing an object")
    );
    assert_eq!(
        serde_json::from_value::<CapabilityCall>(bad_json)?,
        malformed_call
    );

    let ok_out = CapabilityOutput::text("done");
    assert!(!ok_out.is_error);
    assert_eq!(ok_out.parts, vec![Part::text("done")]);

    let err_out = CapabilityOutput::error_text("invalid_argument", "invalid argument: missing cmd");
    assert!(err_out.is_error);
    assert_eq!(
        err_out.parts,
        vec![Part::text("[invalid_argument] missing cmd")]
    );
    assert_eq!(
        serde_json::from_value::<CapabilityOutput>(serde_json::to_value(&err_out)?)?,
        err_out
    );
    Ok(())
}

#[test]
fn format_capability_error_strips_stutter_and_handles_edge_cases() {
    assert_eq!(
        format_capability_error("invalid_argument", "invalid argument: missing 'cmd'"),
        "[invalid_argument] missing 'cmd'"
    );
    assert_eq!(
        format_capability_error("not_found", "Not Found: bot 'bot_1'"),
        "[not_found] bot 'bot_1'"
    );
    assert_eq!(
        format_capability_error(
            "tab_paused_handoff",
            "conflict (tab_paused_handoff): tab is paused for human takeover"
        ),
        "[tab_paused_handoff] tab is paused for human takeover"
    );
    assert_eq!(
        format_capability_error("unauthorized", "[unauthorized] already tagged"),
        "[unauthorized] already tagged"
    );
    assert_eq!(
        format_capability_error("", "boom"),
        "[capability_error] boom"
    );
    assert_eq!(format_capability_error("timeout", "   "), "[timeout]");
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
