// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`, `AgentExposure`, `<group>__<tool>` bijection, and `CapabilityCall` contracts.

use proto::CapabilityOutput;
use proto::capability::{
    AgentExposure, CapabilityCall, CapabilityGroup, CapabilitySpec, GroupInstructions,
    InterruptPolicy, KERNEL_BUILTIN_CAPABILITIES, KERNEL_CAPABILITY_READ_BLOB,
    KERNEL_CAPABILITY_SEND, KERNEL_GROUP_NAME, decode_capability_name, encode_capability_name,
    format_capability_error, is_valid_capability_name, is_valid_encoded_capability_name,
    is_valid_group_name, link_capability_template, link_schema_descriptions,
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

#[test]
fn capability_template_linker_resolves_known_symbols_and_preserves_foreign_templates() -> TestResult
{
    assert_eq!(KERNEL_BUILTIN_CAPABILITIES.len(), 9);

    let linked = link_capability_template(
        "Group {{group}}: call {{tool:exec}} then {{tool:proc}}, notify via {{builtin:send}}, inspect with {{builtin:read_blob}}, keep {{user.name}} and {{ steps.build.id }} intact.",
        "node_macbook_ws",
        &["exec", "proc"],
    );
    assert_eq!(linked.unresolved, Vec::<String>::new());
    assert_eq!(
        linked.text,
        format!(
            "Group node_macbook_ws: call node_macbook_ws__exec then node_macbook_ws__proc, notify via {KERNEL_CAPABILITY_SEND}, inspect with {KERNEL_CAPABILITY_READ_BLOB}, keep {{{{user.name}}}} and {{{{ steps.build.id }}}} intact."
        )
    );

    // Kernel group omits double-underscore prefix for built-in tools.
    let kernel_link = link_capability_template(
        "Use {{tool:send}} in {{group}}",
        KERNEL_GROUP_NAME,
        &["send"],
    );
    assert_eq!(kernel_link.unresolved, Vec::<String>::new());
    assert_eq!(kernel_link.text, "Use send in kernel");

    // Unknown tool / builtin targets are flagged in `unresolved` and preserved verbatim;
    // unbalanced `{{` before a valid token does not swallow the valid token.
    let diag = link_capability_template(
        "prefix {{ dangling then {{group}} + {{tool:missing}} + {{builtin:unknown}} + {{tool:}} + {{unclosed",
        "ext_demo_ops",
        &["run"],
    );
    assert_eq!(
        diag.unresolved,
        vec![
            "{{tool:missing}}".to_owned(),
            "{{builtin:unknown}}".to_owned(),
            "{{tool:}}".to_owned(),
        ]
    );
    assert_eq!(
        diag.text,
        "prefix {{ dangling then ext_demo_ops + {{tool:missing}} + {{builtin:unknown}} + {{tool:}} + {{unclosed"
    );

    // JSON Schema description linking updates nested `"description"` strings including inside a
    // property literally named `"description"`, while never touching `enum`, `const`, `default`,
    // `examples`, or `pattern`.
    let mut schema = json!({
        "type": "object",
        "description": "Root for {{group}}",
        "properties": {
            "mode": {
                "type": "string",
                "enum": ["{{tool:exec}}", "fast"],
                "const": "{{group}}",
                "default": { "description": "{{tool:exec}}" },
                "examples": [{ "description": "{{builtin:send}}" }],
                "pattern": "^{{group}}$",
                "description": "Follow up with {{tool:proc}} or {{builtin:read_blob}}"
            },
            "description": {
                "type": "string",
                "description": "Literal field named description referencing {{tool:exec}}"
            },
            "default": {
                "type": "string",
                "description": "Literal field named default referencing {{tool:proc}}"
            }
        }
    });
    let unresolved = link_schema_descriptions(&mut schema, "ext_workspace_ws", &["exec", "proc"]);
    assert_eq!(unresolved, Vec::<String>::new());
    assert_eq!(schema["description"], "Root for ext_workspace_ws");
    assert_eq!(
        schema["properties"]["mode"]["description"],
        "Follow up with ext_workspace_ws__proc or read_blob"
    );
    assert_eq!(
        schema["properties"]["description"]["description"],
        "Literal field named description referencing ext_workspace_ws__exec"
    );
    assert_eq!(
        schema["properties"]["default"]["description"],
        "Literal field named default referencing ext_workspace_ws__proc"
    );
    assert_eq!(schema["properties"]["mode"]["enum"][0], "{{tool:exec}}");
    assert_eq!(schema["properties"]["mode"]["const"], "{{group}}");
    assert_eq!(
        schema["properties"]["mode"]["default"]["description"],
        "{{tool:exec}}"
    );
    assert_eq!(
        schema["properties"]["mode"]["examples"][0]["description"],
        "{{builtin:send}}"
    );
    assert_eq!(schema["properties"]["mode"]["pattern"], "^{{group}}$");

    // GroupInstructions round-trips with capabilities list.
    let gi = GroupInstructions {
        group: "ext_scheduler_jobs".to_owned(),
        capabilities: vec!["ext_scheduler_jobs__create".to_owned()],
        instructions: "Use ext_scheduler_jobs__create".to_owned(),
    };
    let encoded = serde_json::to_value(&gi)?;
    assert_eq!(serde_json::from_value::<GroupInstructions>(encoded)?, gi);
    Ok(())
}

#[test]
fn agent_exposure_intersect_and_spec_exposure_wire_round_trip() -> TestResult {
    assert_eq!(
        AgentExposure::Both.intersect(AgentExposure::Foreground),
        Some(AgentExposure::Foreground)
    );
    assert_eq!(
        AgentExposure::Both.intersect(AgentExposure::Bot),
        Some(AgentExposure::Bot)
    );
    assert_eq!(
        AgentExposure::Foreground.intersect(AgentExposure::Both),
        Some(AgentExposure::Foreground)
    );
    assert_eq!(
        AgentExposure::Foreground.intersect(AgentExposure::Foreground),
        Some(AgentExposure::Foreground)
    );
    assert_eq!(
        AgentExposure::Bot.intersect(AgentExposure::Bot),
        Some(AgentExposure::Bot)
    );
    assert_eq!(
        AgentExposure::Foreground.intersect(AgentExposure::Bot),
        None
    );
    assert_eq!(
        AgentExposure::Bot.intersect(AgentExposure::Foreground),
        None
    );

    let inherited = CapabilitySpec::new("recall", "Search memories", json!({"type": "object"}));
    let inherited_json = serde_json::to_value(&inherited)?;
    assert!(inherited_json.get("exposure").is_none());
    assert_eq!(
        serde_json::from_value::<CapabilitySpec>(inherited_json)?,
        inherited
    );

    let narrowed = CapabilitySpec::new("forget", "Invalidate memory", json!({"type": "object"}))
        .with_exposure(AgentExposure::Foreground);
    let narrowed_json = serde_json::to_value(&narrowed)?;
    assert_eq!(narrowed_json["exposure"], "foreground");
    assert_eq!(
        serde_json::from_value::<CapabilitySpec>(narrowed_json)?,
        narrowed
    );
    Ok(())
}
