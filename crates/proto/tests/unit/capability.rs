// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`, `CapabilityExposure`, `<group>__<tool>` bijection, and `CapabilityCall` contracts.

use std::collections::BTreeMap;

use proto::SourceId;
use proto::capability::{
    CapabilityCall, CapabilityExposure, CapabilityGroup, CapabilityRule, CapabilitySelector,
    CapabilitySpec, InterruptPolicy, KERNEL_GROUP_NAME, MAX_POLICY_LAYERS, MOUNT_POLICY_LAYER,
    decode_capability_name, encode_capability_name, is_valid_capability_name,
    is_valid_encoded_capability_name, is_valid_group_name, is_valid_policy_layer_name,
    sanitize_group_segment,
};
use proto::identity::FieldPatch;
use proto::store::{BotPatch, BotPolicy, BotPolicyPatch};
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
}

#[test]
fn bot_policy_named_layers_intersect_selectors_and_patch_cleanly() -> TestResult {
    assert!(is_valid_policy_layer_name("mount"));
    assert!(is_valid_policy_layer_name("privacy.v2-strict_1"));
    assert!(!is_valid_policy_layer_name(""));
    assert!(!is_valid_policy_layer_name("UpperCase"));
    assert!(is_valid_encoded_capability_name("talk"));
    assert!(is_valid_encoded_capability_name("node_cloud_ws__exec"));
    assert!(!is_valid_encoded_capability_name("kernel__talk"));
    assert!(!is_valid_encoded_capability_name("bad:tool"));

    let cloud = SourceId::new("node:cloud")?;
    let mcp = SourceId::new("ext:mcp")?;

    let mut policy = BotPolicy::default();
    assert!(policy.is_unrestricted_capabilities());
    assert!(policy.inherit_static_slots);
    assert!(policy.inherit_before_infer_hooks);
    assert!(policy.in_roster);

    // Mount layer allows kernel + node:cloud + ext_mcp_cal; privacy layer denies node:cloud,
    // query_bots, and ext_mcp_cal__create_event -> strict AND intersection!
    policy.capability_layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        CapabilityRule::AllowOnly {
            allow: vec![
                CapabilitySelector::Group(KERNEL_GROUP_NAME.to_owned()),
                CapabilitySelector::Source(cloud.clone()),
                CapabilitySelector::Group("ext_mcp_cal".to_owned()),
            ],
            deny: Vec::new(),
        },
    );
    policy.capability_layers.insert(
        "privacy".to_owned(),
        CapabilityRule::All {
            deny: vec![
                CapabilitySelector::Source(cloud.clone()),
                CapabilitySelector::Tool("query_bots".to_owned()),
                CapabilitySelector::Tool("ext_mcp_cal__create_event".to_owned()),
            ],
        },
    );

    assert!(policy.allows_capability("talk", KERNEL_GROUP_NAME, None));
    assert!(!policy.allows_capability("query_bots", KERNEL_GROUP_NAME, None));
    assert!(!policy.allows_capability("node_cloud_ws__exec", "node_cloud_ws", Some(&cloud)));
    assert!(policy.allows_capability("ext_mcp_cal__free_slots", "ext_mcp_cal", Some(&mcp)));
    assert!(!policy.allows_capability("ext_mcp_cal__create_event", "ext_mcp_cal", Some(&mcp)));
    assert!(!policy.allows_capability("ext_mcp_feishu__send", "ext_mcp_feishu", Some(&mcp)));

    // Patching removes `mount` (JSON null) while keeping `privacy` intact and toggling flags.
    let patch: BotPatch = serde_json::from_value(json!({
        "name": "bob-avatar",
        "instructions": null,
        "policy": {
            "capability_layers": {
                "mount": null,
                "read_only": {
                    "mode": "all",
                    "deny": [{ "kind": "tool", "value": "talk" }]
                }
            },
            "inherit_static_slots": false,
            "inherit_before_infer_hooks": false,
            "in_roster": false
        }
    }))?;
    assert!(!patch.is_empty());
    assert_eq!(patch.instructions, FieldPatch::Clear);
    let policy_patch = patch.policy.as_ref().ok_or("expected policy patch")?;
    policy.apply_patch(policy_patch);
    assert!(!policy.capability_layers.contains_key(MOUNT_POLICY_LAYER));
    assert!(policy.capability_layers.contains_key("privacy"));
    assert!(policy.capability_layers.contains_key("read_only"));
    assert!(!policy.allows_capability("talk", KERNEL_GROUP_NAME, None));
    assert!(!policy.inherit_static_slots);
    assert!(!policy.inherit_before_infer_hooks);
    assert!(!policy.in_roster);

    // Exceeding MAX_POLICY_LAYERS fails validation.
    let mut oversized = BotPolicy::default();
    for idx in 0..=MAX_POLICY_LAYERS {
        oversized.capability_layers.insert(
            format!("layer_{idx}"),
            CapabilityRule::All { deny: Vec::new() },
        );
    }
    assert!(oversized.normalize().is_err());

    // `allow_groups_with_kernel` deduplicates `kernel` and custom groups cleanly.
    let rule = CapabilityRule::allow_groups_with_kernel(["kernel", "repo_a", "repo_a"]);
    let CapabilityRule::AllowOnly { allow, deny } = rule else {
        return Err("expected AllowOnly".into());
    };
    assert_eq!(
        allow,
        vec![
            CapabilitySelector::Group(KERNEL_GROUP_NAME.to_owned()),
            CapabilitySelector::Group("repo_a".to_owned()),
        ]
    );
    assert!(deny.is_empty(), "unexpected deny selectors: {deny:?}");

    // Serde round-trip of BotPolicyPatch preserving explicit null removal vs omitted untouched.
    let mut map = BTreeMap::new();
    map.insert("mount".to_owned(), None);
    let pp = BotPolicyPatch {
        capability_layers: map,
        ..BotPolicyPatch::default()
    };
    let round_trip: BotPolicyPatch = serde_json::from_value(serde_json::to_value(&pp)?)?;
    assert_eq!(round_trip, pp);
    Ok(())
}
