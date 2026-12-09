// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;

use om_ext_todo::env::{
    CLI_ENV_SPECS, DAEMON_ENV_SPECS, ENV_SPECS, OMACHINE_TODO_ARCHIVE_RETENTION_DAYS,
    OMACHINE_TODO_MAX_INJECT_BYTES, OMACHINE_TODO_MAX_ITEMS, TODO_ENV_SPECS,
    load_fallback_config_from,
};
use om_ext_todo::{
    ArchiveReason, CONFIG_KEY_ARCHIVE_RETENTION_DAYS, CONFIG_KEY_MAX_INJECT_BYTES,
    CONFIG_KEY_MAX_ITEMS, CONTROL_CLEAR, CONTROL_EXPORT, CONTROL_GET, CONTROL_HISTORY_GET,
    CONTROL_HISTORY_LIST, CONTROL_LIST, CONTROL_SET, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    CONTROL_UPDATE, DEFAULT_ARCHIVE_RETENTION_DAYS, DEFAULT_MAX_INJECT_BYTES, DEFAULT_MAX_ITEMS,
    MAX_GOAL_CHARS, MAX_NOTE_CHARS, MAX_REF_CHARS, MAX_REFS_PER_ITEM, MAX_TITLE_CHARS,
    SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED, TODO_CONTROL_INTERFACE, TODO_CONTROL_NAMESPACE,
    TODO_EXTENSION_ID, TODO_GROUP, TOOL_SET, TOOL_UPDATE, TodoItemStatus, TodoListState,
    TodoManager, TodoRuntimeConfig, clamp_list_limit, normalize_goal, normalize_note,
    normalize_refs, normalize_title,
};
use proto::hook::HookPoint;
use proto::{ExtensionConfigSnapshot, ExtensionManifest, UpcallKind};
use serde_json::json;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn manifest_declares_zero_syscalls_and_valid_hot_config() -> TestResult {
    let raw = include_str!("../../extension.toml");
    let manifest: ExtensionManifest = toml::from_str(raw)?;
    manifest.validate()?;

    let ext_id = manifest.default_extension_id()?;
    assert_eq!(manifest.extension.package.as_str(), "omachine/todo");
    assert_eq!(ext_id.as_str(), TODO_EXTENSION_ID);
    assert_eq!(
        manifest.extension.protocol,
        proto::wire::EXTENSION_PROTOCOL_VERSION
    );
    assert_eq!(
        manifest.permissions.upcalls,
        BTreeSet::from([
            UpcallKind::Capability,
            UpcallKind::Hook,
            UpcallKind::Signal,
            UpcallKind::Control,
        ])
    );
    assert_eq!(
        manifest.permissions.hook_points,
        BTreeSet::from([HookPoint::BeforeInfer])
    );
    assert_eq!(
        manifest.permissions.control_provide,
        BTreeSet::from(["$self".to_owned()])
    );
    assert_eq!(
        manifest.permissions.signal_emit,
        BTreeSet::from(["$self".to_owned()])
    );
    let perms = manifest.bind_permissions(&ext_id)?;
    assert_eq!(
        perms.control_provide,
        BTreeSet::from([TODO_CONTROL_NAMESPACE.to_owned()])
    );
    assert_eq!(
        perms.signal_emit,
        BTreeSet::from([TODO_CONTROL_NAMESPACE.to_owned()])
    );
    assert!(
        manifest.permissions.syscalls.is_empty(),
        "todo extension must declare zero kernel syscalls"
    );

    let cfg_schema = &manifest.config;
    assert_eq!(cfg_schema.test_action.as_deref(), Some("$self.test_config"));
    assert_eq!(
        cfg_schema.resolve_test_action(&ext_id)?.as_deref(),
        Some("todo.test_config")
    );
    assert_eq!(cfg_schema.fields.len(), 3);
    assert!(
        cfg_schema.fields.iter().all(|f| !f.required),
        "todo extension must start immediately without NeedsConfig"
    );
    Ok(())
}

#[test]
fn capability_group_control_service_and_signals_follow_agent_native_laws() -> TestResult {
    let groups = TodoManager::capability_groups();
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group.name, TODO_GROUP);
    assert_eq!(group.exposure, proto::AgentExposure::Bot);

    let names: Vec<&str> = group.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec![TOOL_SET, TOOL_UPDATE]);

    let claim = group.claim.as_deref().ok_or("missing group claim")?;
    let instructions = group
        .instructions
        .as_deref()
        .ok_or("missing group instructions")?;
    assert!(instructions.contains("{{tool:set}}"));
    assert!(instructions.contains("{{tool:update}}"));
    assert!(instructions.contains("{{builtin:talk}}"));

    for forbidden in ["Zone ", "EventStore", "BotRecord", "Timeline::", "OMS"] {
        assert!(
            !claim.contains(forbidden) && !instructions.contains(forbidden),
            "model-facing prose leaked internal jargon '{forbidden}'"
        );
    }

    let services = TodoManager::control_services();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].namespace, TODO_CONTROL_NAMESPACE);
    assert_eq!(
        services[0].interface,
        Some(proto::InterfaceContract::new(
            TODO_CONTROL_INTERFACE,
            proto::ContractVersion::new(1, 0),
        )?)
    );
    let action_names: Vec<&str> = services[0]
        .actions
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(
        action_names,
        vec![
            CONTROL_STATUS,
            CONTROL_TEST_CONFIG,
            CONTROL_LIST,
            CONTROL_GET,
            CONTROL_SET,
            CONTROL_UPDATE,
            CONTROL_CLEAR,
            CONTROL_HISTORY_LIST,
            CONTROL_HISTORY_GET,
            CONTROL_EXPORT,
        ]
    );
    assert!(
        services[0].actions.iter().all(|a| a.input_schema.is_some()),
        "every control action must expose an explicit JSON input_schema"
    );

    let signals = TodoManager::signal_specs();
    let sig_names: Vec<&str> = signals.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(sig_names, vec![SIGNAL_LIST_CHANGED, SIGNAL_LIST_ARCHIVED]);
    assert!(signals.iter().all(|s| s.payload_schema.is_some()));
    Ok(())
}

#[test]
fn env_specs_compose_without_duplicates_and_fallback_parser_works() -> TestResult {
    let mut seen = HashSet::new();
    for spec in ENV_SPECS {
        assert!(
            seen.insert(spec.name),
            "duplicate ENV_SPECS entry '{}'",
            spec.name
        );
    }
    for spec in DAEMON_ENV_SPECS
        .iter()
        .chain(TODO_ENV_SPECS.iter())
        .chain(CLI_ENV_SPECS.iter())
    {
        assert!(
            seen.contains(spec.name),
            "ENV_SPECS missing '{}'",
            spec.name
        );
    }

    let map = HashMap::from([
        (OMACHINE_TODO_MAX_ITEMS, "20".to_owned()),
        (OMACHINE_TODO_MAX_INJECT_BYTES, "8192".to_owned()),
        (OMACHINE_TODO_ARCHIVE_RETENTION_DAYS, "45".to_owned()),
    ]);
    let cfg = load_fallback_config_from(|k| map.get(k).cloned())?;
    assert_eq!(cfg.max_items, 20);
    assert_eq!(cfg.max_inject_bytes, 8192);
    assert_eq!(cfg.archive_retention_days, 45);

    assert!(
        load_fallback_config_from(|k| {
            (k == OMACHINE_TODO_MAX_ITEMS).then(|| "not-an-int".to_owned())
        })
        .is_err()
    );
    Ok(())
}

#[test]
fn validators_normalize_whitespace_and_enforce_bounds() -> TestResult {
    assert_eq!(
        normalize_goal("  Ship   v1\nnow ")?,
        Some("Ship v1 now".to_owned())
    );
    assert_eq!(normalize_goal("   \n\t ")?, None);
    assert!(normalize_goal(&"x".repeat(MAX_GOAL_CHARS + 1)).is_err());

    assert_eq!(normalize_title("  Run\tunit   tests ")?, "Run unit tests");
    assert!(normalize_title("   ").is_err());
    assert!(normalize_title(&"t".repeat(MAX_TITLE_CHARS + 1)).is_err());

    assert_eq!(
        normalize_note("  line1\n  line2 ")?,
        Some("line1 line2".to_owned())
    );
    assert_eq!(normalize_note("")?, None);
    assert!(normalize_note(&"n".repeat(MAX_NOTE_CHARS + 1)).is_err());

    let refs = normalize_refs(&[
        "  /workspace/out.csv ".to_owned(),
        "blob:b_123".to_owned(),
        "/workspace/out.csv".to_owned(),
    ])?;
    assert_eq!(refs, vec!["/workspace/out.csv", "blob:b_123"]);
    assert!(normalize_refs(&[" ".to_owned()]).is_err());
    assert!(normalize_refs(&["line1\nline2".to_owned()]).is_err());
    assert!(normalize_refs(&["r".repeat(MAX_REF_CHARS + 1)]).is_err());
    let too_many: Vec<String> = (0..=MAX_REFS_PER_ITEM)
        .map(|i| format!("blob:b_{i}"))
        .collect();
    assert!(normalize_refs(&too_many).is_err());

    assert_eq!(clamp_list_limit(None), 20);
    assert_eq!(clamp_list_limit(Some(0)), 1);
    assert_eq!(clamp_list_limit(Some(999)), 100);
    Ok(())
}

#[test]
fn enums_roundtrip_and_config_validates_bounds() -> TestResult {
    for status in [
        TodoItemStatus::Pending,
        TodoItemStatus::InProgress,
        TodoItemStatus::Blocked,
        TodoItemStatus::Done,
        TodoItemStatus::Skipped,
    ] {
        assert_eq!(TodoItemStatus::parse(status.as_str())?, status);
    }
    assert!(TodoItemStatus::parse("invalid").is_err());

    for state in [
        TodoListState::Active,
        TodoListState::Paused,
        TodoListState::Completed,
    ] {
        assert_eq!(TodoListState::parse(state.as_str())?, state);
    }
    assert!(TodoListState::parse("unknown").is_err());

    for reason in [
        ArchiveReason::Completed,
        ArchiveReason::Replaced,
        ArchiveReason::Cleared,
        ArchiveReason::BotClosed,
        ArchiveReason::OperatorCleared,
    ] {
        assert_eq!(ArchiveReason::parse(reason.as_str())?, reason);
    }

    let defaults = TodoRuntimeConfig::default();
    assert_eq!(defaults.max_items, DEFAULT_MAX_ITEMS);
    assert_eq!(defaults.max_inject_bytes, DEFAULT_MAX_INJECT_BYTES);
    assert_eq!(
        defaults.archive_retention_days,
        DEFAULT_ARCHIVE_RETENTION_DAYS
    );

    let mut values = BTreeMap::new();
    values.insert(CONFIG_KEY_MAX_ITEMS.to_owned(), json!(25));
    values.insert(CONFIG_KEY_MAX_INJECT_BYTES.to_owned(), json!(2048));
    values.insert(CONFIG_KEY_ARCHIVE_RETENTION_DAYS.to_owned(), json!(14));
    let snapshot = ExtensionConfigSnapshot {
        extension_id: TODO_EXTENSION_ID.to_owned(),
        schema_version: 1,
        revision: 3,
        values,
        secrets: BTreeMap::new(),
    };
    let parsed = TodoRuntimeConfig::from_snapshot(&snapshot, &defaults)?;
    assert_eq!(parsed.max_items, 25);
    assert_eq!(parsed.max_inject_bytes, 2048);
    assert_eq!(parsed.archive_retention_days, 14);

    let mut bad = serde_json::Map::new();
    bad.insert(CONFIG_KEY_MAX_ITEMS.to_owned(), json!(0));
    assert!(TodoRuntimeConfig::from_values(&bad, &defaults).is_err());

    let mut bad_bytes = serde_json::Map::new();
    bad_bytes.insert(CONFIG_KEY_MAX_INJECT_BYTES.to_owned(), json!(100));
    assert!(TodoRuntimeConfig::from_values(&bad_bytes, &defaults).is_err());

    let mut bad_days = serde_json::Map::new();
    bad_days.insert(CONFIG_KEY_ARCHIVE_RETENTION_DAYS.to_owned(), json!(400));
    assert!(TodoRuntimeConfig::from_values(&bad_days, &defaults).is_err());
    Ok(())
}
