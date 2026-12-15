// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `CapabilityGroup`, `AgentExposure`, `<group>__<tool>` bijection, and `CapabilityCall` contracts.

use proto::CapabilityOutput;
use proto::SourceId;
use proto::capability::{
    AgentExposure, CapabilityCall, CapabilityEffect, CapabilityGroup, CapabilitySpec,
    GroupInstructions, InterruptPolicy, KERNEL_BUILTIN_CAPABILITIES, KERNEL_CAPABILITY_READ_BLOB,
    KERNEL_CAPABILITY_SEND, KERNEL_GROUP_NAME, MAX_RESOURCE_PATTERN_LEN, decode_capability_name,
    encode_capability_name, format_capability_error, is_valid_capability_name,
    is_valid_encoded_capability_name, is_valid_group_name, is_valid_resource_pattern,
    link_capability_template, link_schema_descriptions, resolve_effect_resources,
    resolve_lock_keys, resource_sets_overlap, resources_overlap, sanitize_group_segment,
    scope_resource,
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
        cli_capabilities: Vec::new(),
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

#[test]
fn capability_effect_serde_fail_closed_and_algebraic_invariants() -> TestResult {
    // Omitted `effect` defaults to fail-closed Immediate with empty resource sets and omits on wire.
    let default_spec = CapabilitySpec::new("charge", "Charge card", json!({"type": "object"}));
    assert!(default_spec.effect.is_default());
    assert!(default_spec.effect.is_immediate());
    assert!(!default_spec.effect.is_read_only());
    assert!(!default_spec.effect.is_deferrable());
    assert_eq!(default_spec.effect.reads(), &[] as &[String]);
    assert_eq!(default_spec.effect.writes(), &[] as &[String]);
    let default_json = serde_json::to_value(&default_spec)?;
    assert!(default_json.get("effect").is_none());
    assert_eq!(
        serde_json::from_value::<CapabilitySpec>(default_json)?,
        default_spec
    );

    // ReadOnly round-trips cleanly and rejects unknown `writes` fail-closed.
    let read_spec = CapabilitySpec::new("query_bots", "Query bots", json!({"type": "object"}))
        .with_effect(CapabilityEffect::read_only(vec!["bot:*".to_owned()]));
    assert!(read_spec.effect.is_read_only());
    assert_eq!(read_spec.effect.reads(), &["bot:*".to_owned()]);
    assert_eq!(read_spec.effect.writes(), &[] as &[String]);
    let read_json = serde_json::to_value(&read_spec)?;
    assert_eq!(
        read_json["effect"],
        json!({ "type": "read_only", "reads": ["bot:*"] })
    );
    assert_eq!(
        serde_json::from_value::<CapabilitySpec>(read_json)?,
        read_spec
    );
    assert!(
        serde_json::from_value::<CapabilityEffect>(json!({
            "type": "read_only",
            "writes": ["bot:coder"]
        }))
        .is_err(),
        "ReadOnly must fail-closed if wire JSON attempts to declare writes"
    );
    assert_eq!(
        serde_json::from_value::<CapabilityEffect>(json!({ "type": "read_only" }))?,
        CapabilityEffect::read_only(Vec::new())
    );

    // Deferrable round-trips cleanly with optional reads omitted.
    let defer_spec =
        CapabilitySpec::new("send", "Send message", json!({"type": "object"})).with_effect(
            CapabilityEffect::deferrable(Vec::new(), vec!["channel:{target}".to_owned()]),
        );
    assert!(defer_spec.effect.is_deferrable());
    let defer_json = serde_json::to_value(&defer_spec)?;
    assert_eq!(
        defer_json["effect"],
        json!({ "type": "deferrable", "writes": ["channel:{target}"] })
    );
    assert_eq!(
        serde_json::from_value::<CapabilitySpec>(defer_json)?,
        defer_spec
    );
    Ok(())
}

#[test]
fn resource_pattern_validation_resolution_scoping_and_overlap() -> TestResult {
    // Pattern validation matrix.
    for valid in [
        "*",
        "bot:*",
        "channel:{target}",
        "memory:{scope}*",
        "repo:{org}/{name}",
    ] {
        assert!(
            is_valid_resource_pattern(valid),
            "expected valid pattern: {valid}"
        );
    }
    let oversized = "a".repeat(MAX_RESOURCE_PATTERN_LEN + 1);
    for invalid in [
        "",
        " ",
        "bot: *",
        "bot:*:extra",
        "bot:a*b",
        "bot:{}",
        "bot:{unclosed",
        "bot:stray}",
        "bot:{{nested}}",
        "bot:{bad*}",
        "bot:line\nbreak",
        oversized.as_str(),
    ] {
        assert!(
            !is_valid_resource_pattern(invalid),
            "expected invalid pattern: {invalid:?}"
        );
    }

    // resolve_lock_keys preserves unresolved `{field}` verbatim.
    let patterns = vec![
        "repo:{path}".to_owned(),
        "port:{port}".to_owned(),
        "flag:{flag}".to_owned(),
        "missing:{absent}".to_owned(),
    ];
    let args = json!({ "path": "/srv/app", "port": 8080, "flag": true });
    assert_eq!(
        resolve_lock_keys(&patterns, &args),
        vec![
            "repo:/srv/app".to_owned(),
            "port:8080".to_owned(),
            "flag:true".to_owned(),
            "missing:{absent}".to_owned(),
        ]
    );

    // resolve_effect_resources widens unresolved/empty/non-scalar `{field}` fail-closed to `*`,
    // deduplicating and sorting deterministically.
    assert_eq!(
        resolve_effect_resources(
            &[
                "channel:{target}".to_owned(),
                "memory:{scope}".to_owned(),
                "memory:{empty}".to_owned(),
                "nested:{obj}:tail".to_owned(),
                "channel:{target}".to_owned(),
            ],
            &json!({ "target": "feishu:work", "empty": "   ", "obj": {"k": 1} }),
        ),
        vec![
            "channel:feishu:work".to_owned(),
            "memory:*".to_owned(),
            "nested:*".to_owned(),
        ]
    );
    assert_eq!(
        resolve_effect_resources(&["memory:{scope}*".to_owned()], &json!({})),
        vec!["memory:*".to_owned()]
    );

    // Automatic scoping isolates extension wildcards from kernel and sibling extensions.
    let ext_mem = SourceId::new("ext:memory")?;
    let ext_todo = SourceId::new("ext:todo")?;
    let k_bot = scope_resource(None, "bot:coder");
    let mem_all = scope_resource(Some(&ext_mem), "*");
    let mem_pref = scope_resource(Some(&ext_mem), "scope:prefs");
    let todo_all = scope_resource(Some(&ext_todo), "*");
    assert_eq!(k_bot, "kernel:bot:coder");
    assert_eq!(mem_all, "ext:memory:*");
    assert!(resources_overlap(&mem_all, &mem_pref));
    assert!(resources_overlap(&mem_pref, &mem_all));
    assert!(!resources_overlap(&mem_all, &k_bot));
    assert!(!resources_overlap(&mem_all, &todo_all));

    // All 4 exact/wildcard overlap combinations + symmetry.
    for (left, right, expected) in [
        ("kernel:bot:a", "kernel:bot:a", true),
        ("kernel:bot:a", "kernel:bot:b", false),
        ("kernel:bot:*", "kernel:bot:a", true),
        ("kernel:bot:a", "kernel:bot:*", true),
        ("kernel:bot:*", "kernel:channel:cli", false),
        ("ext:memory:*", "ext:memory:work/*", true),
        ("ext:memory:work/*", "ext:memory:*", true),
        ("ext:memory:work/*", "ext:memory:home/*", false),
        ("", "kernel:bot:a", false),
    ] {
        assert_eq!(
            resources_overlap(left, right),
            expected,
            "overlap({left:?}, {right:?})"
        );
        assert_eq!(
            resources_overlap(right, left),
            expected,
            "symmetry overlap({right:?}, {left:?})"
        );
    }

    assert!(resource_sets_overlap(
        &["kernel:bot:coder".to_owned()],
        &["kernel:channel:cli".to_owned(), "kernel:bot:*".to_owned()],
    ));
    assert!(!resource_sets_overlap(
        &["kernel:bot:coder".to_owned()],
        &["kernel:channel:cli".to_owned()],
    ));
    Ok(())
}

#[test]
fn capability_effect_kind_name_and_validate_patterns() {
    let ro = CapabilityEffect::read_only(vec!["bank:{bank}".to_owned()]);
    assert_eq!(ro.kind_name(), "read_only");
    assert_eq!(ro.validate_patterns(), Ok(()));

    let def = CapabilityEffect::deferrable(
        vec!["job:{job_id}".to_owned()],
        vec!["job:{key}".to_owned()],
    );
    assert_eq!(def.kind_name(), "deferrable");
    assert_eq!(def.validate_patterns(), Ok(()));

    let imm = CapabilityEffect::default();
    assert_eq!(imm.kind_name(), "immediate");
    assert_eq!(imm.validate_patterns(), Ok(()));

    let bad_read = CapabilityEffect::read_only(vec!["bad*mid".to_owned()]);
    assert_eq!(bad_read.validate_patterns(), Err(("reads", "bad*mid")));

    let bad_write =
        CapabilityEffect::deferrable(vec!["job:*".to_owned()], vec!["job:{}".to_owned()]);
    assert_eq!(bad_write.validate_patterns(), Err(("writes", "job:{}")));
}

#[test]
fn capability_group_contracts_enforce_cli_only_workspace_exec_and_bot_exposure()
-> Result<(), Box<dyn std::error::Error>> {
    use proto::capability::{
        AgentExposure, CapabilitySpec, InvocationSurface, requires_workspace_exec,
        validate_capability_group_contracts,
    };
    use proto::{InterfaceContract, InterfaceRequirement, SyscallScope};

    let ws_req = InterfaceRequirement {
        interface: InterfaceContract::parse("workspace@1.0")?,
        operations: vec!["exec".to_owned()],
    };
    let domain_iface = InterfaceContract::parse("minecraft@1.0")?;
    assert!(requires_workspace_exec(std::slice::from_ref(&ws_req)));

    let cli_spec = CapabilitySpec::new("design", "Design plan", json!({"type": "object"}))
        .with_surface(InvocationSurface::CliOnly);
    let direct_spec = CapabilitySpec::new("chat", "Send chat", json!({"type": "object"}));

    // Valid: Bot-only group with workspace@1.0 (exec) prerequisite and mixed Direct + CliOnly entries.
    validate_capability_group_contracts(
        "b_minecraft",
        Some(&domain_iface),
        std::slice::from_ref(&ws_req),
        &[direct_spec.clone(), cli_spec.clone()],
        AgentExposure::Bot,
    )?;

    // Rejected: CliOnly without workspace@1.0 (exec) prerequisite.
    assert!(
        validate_capability_group_contracts(
            "b_minecraft",
            Some(&domain_iface),
            &[],
            std::slice::from_ref(&cli_spec),
            AgentExposure::Bot,
        )
        .is_err()
    );

    // Rejected: CliOnly exposed to Foreground or Both.
    assert!(
        validate_capability_group_contracts(
            "b_minecraft",
            Some(&domain_iface),
            std::slice::from_ref(&ws_req),
            std::slice::from_ref(&cli_spec),
            AgentExposure::Both,
        )
        .is_err()
    );

    // Rejected: self-requiring own interface.
    let self_req = InterfaceRequirement {
        interface: domain_iface.clone(),
        operations: vec!["chat".to_owned()],
    };
    assert!(
        validate_capability_group_contracts(
            "b_minecraft",
            Some(&domain_iface),
            &[self_req],
            &[direct_spec],
            AgentExposure::Bot,
        )
        .is_err()
    );

    // SyscallScope::CapabilityInvoke round-trips cleanly.
    assert_eq!(SyscallScope::CapabilityInvoke.as_str(), "capability_invoke");
    assert!(SyscallScope::ALL.contains(&SyscallScope::CapabilityInvoke));
    let wire = serde_json::to_string(&SyscallScope::CapabilityInvoke)?;
    assert_eq!(wire, "\"capability_invoke\"");
    assert_eq!(
        serde_json::from_str::<SyscallScope>(&wire)?,
        SyscallScope::CapabilityInvoke
    );
    Ok(())
}

#[test]
fn derive_cli_group_aliases_is_globally_collision_free_across_passes_and_reserved_words()
-> Result<(), Box<dyn std::error::Error>> {
    use proto::{InterfaceContract, derive_cli_group_aliases};
    use std::collections::HashSet;

    let mc_iface = InterfaceContract::parse("minecraft@1.0")?;
    let list_iface = InterfaceContract::parse("list@1.0")?;

    // Pass 1 interface name (`minecraft`) would collide with Group A's raw group name (`minecraft`)
    // unless guarded; Pass 2 `ext_` stripping (`ext_ext_foo` -> `ext_foo`) would collide with
    // `ext_foo` unless guarded; reserved `list` interface must not be assigned.
    let aliases = derive_cli_group_aliases([
        ("minecraft", None),
        ("ext_embodied_b_mc", Some(&mc_iface)),
        ("ext_foo", None),
        ("ext_ext_foo", None),
        ("ext_reserved_list", Some(&list_iface)),
    ]);

    assert_eq!(
        aliases.get("minecraft").map(String::as_str),
        Some("minecraft")
    );
    assert_eq!(
        aliases.get("ext_embodied_b_mc").map(String::as_str),
        Some("embodied_b_mc")
    );
    assert_eq!(aliases.get("ext_foo").map(String::as_str), Some("foo"));
    assert_eq!(
        aliases.get("ext_ext_foo").map(String::as_str),
        Some("ext_ext_foo")
    );
    assert_eq!(
        aliases.get("ext_reserved_list").map(String::as_str),
        Some("reserved_list")
    );

    let unique: HashSet<&str> = aliases.values().map(String::as_str).collect();
    assert_eq!(
        unique.len(),
        aliases.len(),
        "derived aliases must be globally unique: {aliases:?}"
    );
    Ok(())
}
