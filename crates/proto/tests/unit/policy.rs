// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure declarative policy algebra tests: `PolicyRule<S>`, `CapabilitySelector`, `HookSelector`,
//! `SlotSelector`, `SkillSelector`, `BotPolicyLayer`, `BotPolicy`, `BotPolicyPatch`, `BotPatch`,
//! and strict JSON checks.

use std::collections::BTreeMap;

use proto::SourceId;
use proto::capability::KERNEL_GROUP_NAME;
use proto::identity::FieldPatch;
use proto::policy::{
    BotPolicy, BotPolicyLayer, BotPolicyPatch, CapabilitySelector, HookSelector, MAX_POLICY_LAYERS,
    MAX_POLICY_SELECTORS, MOUNT_POLICY_LAYER, PolicyRule, SkillSelector, SlotSelector,
    is_valid_policy_layer_name,
};
use proto::store::BotPatch;
use serde_json::json;

use crate::TestResult;

#[test]
fn bot_policy_four_way_layers_intersect_across_capabilities_hooks_slots_and_skills() -> TestResult {
    assert!(is_valid_policy_layer_name("mount"));
    assert!(is_valid_policy_layer_name("privacy.v2-strict_1"));
    assert!(!is_valid_policy_layer_name(""));
    assert!(!is_valid_policy_layer_name("UpperCase"));

    let cloud = SourceId::new("node:cloud")?;
    let mcp = SourceId::new("ext:mcp")?;
    let memory = SourceId::new("ext:memory")?;

    let mut policy = BotPolicy::default();
    assert!(policy.is_unrestricted_capabilities());
    assert!(policy.is_unrestricted_static_slots());
    assert!(policy.is_unrestricted_skills());
    assert!(policy.in_roster);

    // Mount layer constrains capabilities and skills; privacy layer constrains all four dimensions.
    policy.layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::AllowOnly {
                allow: vec![
                    CapabilitySelector::Group(KERNEL_GROUP_NAME.to_owned()),
                    CapabilitySelector::Source(cloud.clone()),
                    CapabilitySelector::Group("ext_mcp_cal".to_owned()),
                ],
                deny: Vec::new(),
            }),
            skills: Some(PolicyRule::AllowOnly {
                allow: vec![
                    SkillSelector::Skill("pdf-report".to_owned()),
                    SkillSelector::Skill("internal-audit".to_owned()),
                    SkillSelector::Source(mcp.clone()),
                ],
                deny: Vec::new(),
            }),
            ..BotPolicyLayer::default()
        },
    );
    policy.layers.insert(
        "privacy".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::All {
                deny: vec![
                    CapabilitySelector::Source(cloud.clone()),
                    CapabilitySelector::Tool("query_bots".to_owned()),
                    CapabilitySelector::Tool("ext_mcp_cal__create_event".to_owned()),
                ],
            }),
            before_infer_hooks: Some(PolicyRule::AllowOnly {
                allow: vec![HookSelector::Owner("ext:memory".to_owned())],
                deny: vec![HookSelector::Hook {
                    owner: "ext:memory".to_owned(),
                    hook_id: "private_recall".to_owned(),
                }],
            }),
            static_slots: Some(PolicyRule::AllowOnly {
                allow: vec![
                    SlotSelector::Slot("public_bio".to_owned()),
                    SlotSelector::Source(memory.clone()),
                ],
                deny: vec![SlotSelector::Slot("ext:memory:secret".to_owned())],
            }),
            skills: Some(PolicyRule::All {
                deny: vec![
                    SkillSelector::Skill("internal-audit".to_owned()),
                    SkillSelector::Source(mcp.clone()),
                ],
            }),
        },
    );
    assert!(!policy.is_unrestricted_skills());

    // Capabilities intersection.
    assert!(policy.allows_capability("talk", KERNEL_GROUP_NAME, None));
    assert!(!policy.allows_capability("query_bots", KERNEL_GROUP_NAME, None));
    assert!(!policy.allows_capability("node_cloud_ws__exec", "node_cloud_ws", Some(&cloud)));
    assert!(policy.allows_capability("ext_mcp_cal__free_slots", "ext_mcp_cal", Some(&mcp)));
    assert!(!policy.allows_capability("ext_mcp_cal__create_event", "ext_mcp_cal", Some(&mcp)));
    assert!(!policy.allows_capability("ext_mcp_feishu__send", "ext_mcp_feishu", Some(&mcp)));

    // BeforeInfer hooks intersection.
    assert!(policy.allows_before_infer_hook("ext:memory", "public_recall"));
    assert!(!policy.allows_before_infer_hook("ext:memory", "private_recall"));
    assert!(!policy.allows_before_infer_hook("ext:diary", "notes"));

    // StaticSlot intersection (`Source("ext:memory")` matches `ext:memory:*` prefix).
    assert!(policy.allows_static_slot("public_bio"));
    assert!(policy.allows_static_slot("ext:memory:profile"));
    assert!(!policy.allows_static_slot("ext:memory:secret"));
    assert!(!policy.allows_static_slot("persona"));

    // Skills intersection (`pdf-report` allowed by mount & not denied by privacy; others denied).
    assert!(policy.allows_skill("pdf-report", None));
    assert!(!policy.allows_skill("internal-audit", None));
    assert!(!policy.allows_skill("mcp-remote", Some(&mcp)));
    assert!(!policy.allows_skill("unmounted-skill", None));
    Ok(())
}

#[test]
fn bot_policy_patch_merges_layers_folds_empty_layers_and_enforces_limits() -> TestResult {
    let mut policy = BotPolicy::default();
    policy.layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer::mount_groups(["kernel", "repo_a", "repo_a"]),
    );
    policy = policy.normalize().map_err(std::io::Error::other)?;
    let Some(PolicyRule::AllowOnly { allow, deny }) = policy
        .layers
        .get(MOUNT_POLICY_LAYER)
        .and_then(|l| l.capabilities.as_ref())
    else {
        return Err("expected normalized mount AllowOnly".into());
    };
    assert_eq!(
        allow,
        &vec![
            CapabilitySelector::Group(KERNEL_GROUP_NAME.to_owned()),
            CapabilitySelector::Group("repo_a".to_owned()),
        ]
    );
    assert!(deny.is_empty(), "unexpected mount deny selectors: {deny:?}");

    // Patch removes `mount` (null), adds `read_only` + an empty `noop` layer (which folds away),
    // clears instructions, and sets `in_roster = false`.
    let patch: BotPatch = serde_json::from_value(json!({
        "name": "bob-avatar",
        "instructions": null,
        "policy": {
            "layers": {
                "mount": null,
                "noop": {},
                "read_only": {
                    "capabilities": {
                        "mode": "all",
                        "deny": [{ "kind": "tool", "value": "talk" }]
                    },
                    "before_infer_hooks": {
                        "mode": "allow_only",
                        "allow": []
                    }
                }
            },
            "in_roster": false
        }
    }))?;
    assert!(!patch.is_empty());
    assert_eq!(patch.instructions, FieldPatch::Clear);
    let policy_patch = patch.policy.as_ref().ok_or("expected policy patch")?;
    policy.apply_patch(policy_patch);
    let policy = policy.normalize().map_err(std::io::Error::other)?;
    assert!(!policy.layers.contains_key(MOUNT_POLICY_LAYER));
    assert!(!policy.layers.contains_key("noop"));
    assert!(policy.layers.contains_key("read_only"));
    assert!(!policy.allows_capability("talk", KERNEL_GROUP_NAME, None));
    assert!(!policy.allows_before_infer_hook("ext:memory", "any"));
    assert!(policy.allows_static_slot("persona"));
    assert!(!policy.in_roster);

    // Exceeding MAX_POLICY_LAYERS or MAX_POLICY_SELECTORS fails validation.
    let mut oversized_layers = BotPolicy::default();
    for idx in 0..=MAX_POLICY_LAYERS {
        oversized_layers.layers.insert(
            format!("layer_{idx}"),
            BotPolicyLayer {
                capabilities: Some(PolicyRule::All { deny: Vec::new() }),
                ..BotPolicyLayer::default()
            },
        );
    }
    assert!(oversized_layers.normalize().is_err());

    let too_many_slots = (0..=MAX_POLICY_SELECTORS)
        .map(|idx| SlotSelector::Slot(format!("slot_{idx}")))
        .collect();
    let mut oversized_selectors = BotPolicy::default();
    oversized_selectors.layers.insert(
        "big".to_owned(),
        BotPolicyLayer {
            static_slots: Some(PolicyRule::AllowOnly {
                allow: too_many_slots,
                deny: Vec::new(),
            }),
            ..BotPolicyLayer::default()
        },
    );
    assert!(oversized_selectors.normalize().is_err());

    // Serde round-trip of BotPolicyPatch preserves explicit null deletion vs omitted keys.
    let mut map = BTreeMap::new();
    map.insert(MOUNT_POLICY_LAYER.to_owned(), None);
    let pp = BotPolicyPatch {
        layers: map,
        ..BotPolicyPatch::default()
    };
    let round_trip: BotPolicyPatch = serde_json::from_value(serde_json::to_value(&pp)?)?;
    assert_eq!(round_trip, pp);
    Ok(())
}

#[test]
fn bot_policy_and_patch_reject_unknown_fields_and_invalid_selectors() {
    assert!(serde_json::from_value::<BotPolicy>(json!({ "unknown_field": true })).is_err());
    assert!(serde_json::from_value::<BotPolicyLayer>(json!({ "unknown_field": true })).is_err());
    assert!(serde_json::from_value::<BotPolicyPatch>(json!({ "unknown_field": true })).is_err());
    assert!(
        serde_json::from_value::<BotPatch>(json!({
            "polcy": { "in_roster": false }
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<PolicyRule<SlotSelector>>(json!({
            "mode": "allow_only",
            "allow": [],
            "extra": true
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<HookSelector>(json!({
            "kind": "hook",
            "value": { "owner": "ext:memory", "hook_id": "rag", "typo": 1 }
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<SkillSelector>(json!({
            "kind": "skill",
            "value": "pdf-report",
            "extra": 1
        }))
        .is_err()
    );
    assert!(
        PolicyRule::allow_skills(["Invalid_Skill"])
            .normalize(SkillSelector::normalize)
            .is_err()
    );
}

#[test]
fn plane_access_contains_enforces_monotonic_subset_lattice() {
    use proto::PlaneAccess;

    let none = PlaneAccess::default();
    assert!(PlaneAccess::FULL.contains(PlaneAccess::FULL));
    assert!(PlaneAccess::FULL.contains(PlaneAccess::CONTROL_ONLY));
    assert!(PlaneAccess::FULL.contains(PlaneAccess::DATA_ONLY));
    assert!(PlaneAccess::FULL.contains(PlaneAccess::EXTENSION));
    assert!(PlaneAccess::FULL.contains(none));

    assert!(PlaneAccess::CONTROL_ONLY.contains(PlaneAccess::CONTROL_ONLY));
    assert!(PlaneAccess::CONTROL_ONLY.contains(none));
    assert!(!PlaneAccess::CONTROL_ONLY.contains(PlaneAccess::FULL));
    assert!(!PlaneAccess::CONTROL_ONLY.contains(PlaneAccess::DATA_ONLY));
    assert!(!PlaneAccess::CONTROL_ONLY.contains(PlaneAccess::EXTENSION));

    let dc = PlaneAccess {
        data: true,
        control: true,
        extension: false,
    };
    assert!(dc.contains(PlaneAccess::DATA_ONLY));
    assert!(dc.contains(PlaneAccess::CONTROL_ONLY));
    assert!(!dc.contains(PlaneAccess::EXTENSION));
    assert!(!dc.contains(PlaneAccess::FULL));
}

#[test]
fn token_policy_validate_enforces_symmetric_extension_invariants()
-> Result<(), Box<dyn std::error::Error>> {
    use proto::{ExtensionId, ExtensionPermissions, PlaneAccess, SourceId, TokenPolicy};

    let cli_src = SourceId::new("cli:owner")?;
    assert!(TokenPolicy::full(cli_src.clone()).validate().is_ok());
    assert!(TokenPolicy::data_only(cli_src.clone()).validate().is_ok());
    assert!(TokenPolicy::control_only(cli_src).validate().is_ok());

    let perms = ExtensionPermissions::minimal(ExtensionId::new("browser")?);
    let ext_policy = TokenPolicy::extension(perms.clone());
    assert_eq!(ext_policy.planes, PlaneAccess::EXTENSION);
    assert_eq!(ext_policy.source_id.as_str(), "ext:browser");
    assert!(ext_policy.validate().is_ok());

    // Unscoped non-FULL Extension Plane tokens are strictly forbidden.
    for bad_planes in [
        PlaneAccess {
            data: false,
            control: false,
            extension: true,
        },
        PlaneAccess {
            data: false,
            control: true,
            extension: true,
        },
        PlaneAccess {
            data: true,
            control: false,
            extension: true,
        },
    ] {
        let unscoped = TokenPolicy {
            source_id: SourceId::new("node:sidecar")?,
            planes: bad_planes,
            label: None,
            extension: None,
        };
        assert!(
            unscoped.validate().is_err(),
            "unscoped non-FULL extension planes '{bad_planes}' must be rejected"
        );
    }

    // Scoped extension tokens must use PlaneAccess::EXTENSION and canonical ext:<id> source_id.
    let bad_scoped_planes = TokenPolicy {
        source_id: perms.extension_id.source_id(),
        planes: PlaneAccess::FULL,
        label: None,
        extension: Some(perms.clone()),
    };
    assert!(bad_scoped_planes.validate().is_err());

    let bad_scoped_source = TokenPolicy {
        source_id: SourceId::new("node:browser")?,
        planes: PlaneAccess::EXTENSION,
        label: None,
        extension: Some(perms),
    };
    assert!(bad_scoped_source.validate().is_err());
    Ok(())
}

#[test]
fn mounted_scope_serde_and_dimension_isolated_summaries() -> Result<(), Box<dyn std::error::Error>>
{
    use proto::MountedScope;

    for (scope, expected_json) in [
        (MountedScope::All, json!("all")),
        (
            MountedScope::AllowList(vec!["ext_todo_todo".to_owned()]),
            json!(["ext_todo_todo"]),
        ),
        (
            MountedScope::AllExcept(vec!["ext_ops_control".to_owned()]),
            json!({ "except": ["ext_ops_control"] }),
        ),
        (MountedScope::CustomPolicy, json!("custom_policy")),
    ] {
        let serialized = serde_json::to_value(&scope)?;
        assert_eq!(serialized, expected_json);
        let decoded: MountedScope = serde_json::from_value(serialized)?;
        assert_eq!(decoded, scope);
    }

    // Sibling layer restricting ONLY hooks must NOT turn `mounted_groups_summary` into `CustomPolicy`.
    let mut policy = BotPolicy::default();
    policy.layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer::mount_groups(["ext_embodied_body", "ext_todo_todo"]),
    );
    policy.layers.insert(
        "privacy".to_owned(),
        BotPolicyLayer {
            before_infer_hooks: Some(PolicyRule::deny_all()),
            ..BotPolicyLayer::default()
        },
    );
    assert_eq!(
        policy.mounted_groups_summary(),
        MountedScope::AllowList(vec![
            "ext_embodied_body".to_owned(),
            "ext_todo_todo".to_owned()
        ])
    );
    assert_eq!(policy.mounted_skills_summary(), MountedScope::All);

    // `All { deny: [Group(...)] }` projects cleanly as `AllExcept`.
    let mut deny_policy = BotPolicy::default();
    deny_policy.layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::All {
                deny: vec![CapabilitySelector::Group("ext_ops_control".to_owned())],
            }),
            ..BotPolicyLayer::default()
        },
    );
    assert_eq!(
        deny_policy.mounted_groups_summary(),
        MountedScope::AllExcept(vec!["ext_ops_control".to_owned()])
    );
    Ok(())
}
