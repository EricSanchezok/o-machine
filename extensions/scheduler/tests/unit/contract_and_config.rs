// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `extension.toml` manifest permissions, declarative config snapshots, env fallback
//! parsing, ownership scopes, and pure contract validators.

use std::collections::BTreeMap;
use std::error::Error;

use om_ext_scheduler::env::{
    ENV_SPECS, OMACHINE_SCHEDULER_CIRCUIT_BREAKER_THRESHOLD, OMACHINE_SCHEDULER_DEFAULT_TIMEZONE,
    OMACHINE_SCHEDULER_HEARTBEAT_ENABLED, OMACHINE_SCHEDULER_QUIET_HOURS_ENABLED,
    load_fallback_config_from,
};
use om_ext_scheduler::{
    CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD, CONFIG_KEY_DEFAULT_TIMEZONE, CONFIG_KEY_HEARTBEAT_CRON,
    CONFIG_KEY_HEARTBEAT_ENABLED, CONFIG_KEY_QUIET_HOURS_END, CONFIG_KEY_QUIET_HOURS_START,
    JobUpdateRequest, OWNER_SCOPE_USER, SchedulerRuntimeConfig, TargetSpec, actor_owner_scope,
    format_unconfigured_utc_notice, is_admin_actor, is_utc_timezone, payload_matches, validate_key,
    validate_metadata, validate_signal_trigger_pattern, validate_tags, validate_tick_slug,
    validate_title,
};
use proto::actor::Actor;
use proto::permissions::{SyscallScope, UpcallKind};
use proto::{BotId, ExtensionConfigSnapshot, ExtensionId, ExtensionManifest, SourceId};
use serde_json::json;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn extension_manifest_is_valid_and_strictly_least_privilege() -> TestResult {
    let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
    manifest.validate()?;
    let ext_id = manifest.default_extension_id()?;
    assert_eq!(manifest.extension.package.as_str(), "omachine/scheduler");
    assert_eq!(ext_id.as_str(), "scheduler");

    let perms = manifest.bind_permissions(&ext_id)?;
    assert!(perms.allows_upcall(UpcallKind::Capability));
    assert!(perms.allows_upcall(UpcallKind::Hook));
    assert!(perms.allows_upcall(UpcallKind::Signal));
    assert!(perms.allows_upcall(UpcallKind::Control));

    assert!(perms.allows_syscall(SyscallScope::TimelineSubmit));
    assert!(perms.allows_syscall(SyscallScope::BotControl));

    // Strictly forbidden scopes per ADR 0020 & Spec 0021.
    assert!(!perms.allows_syscall(SyscallScope::TimelineRead));
    assert!(!perms.allows_syscall(SyscallScope::TimelineAppend));
    assert!(!perms.allows_syscall(SyscallScope::Inference));
    assert!(!perms.allows_syscall(SyscallScope::Prompt));
    assert!(!perms.allows_syscall(SyscallScope::Secrets));
    assert!(perms.control_call.is_empty());

    // Zero unsatisfied required config fields so `om ext install scheduler` starts immediately.
    let cfg = &manifest.config;
    assert_eq!(cfg.test_action.as_deref(), Some("$self.test_config"));
    assert_eq!(
        cfg.resolve_test_action(&ext_id)?.as_deref(),
        Some("scheduler.test_config")
    );
    assert!(cfg.fields.iter().all(|f| !f.required));
    Ok(())
}

#[test]
fn runtime_config_resolves_snapshots_and_rejects_invalid_values() -> TestResult {
    let defaults = SchedulerRuntimeConfig::default();
    assert!(defaults.heartbeat_enabled);
    assert!(defaults.quiet_hours_enabled);
    assert!(defaults.validate().is_ok());

    let mut values = BTreeMap::new();
    values.insert(CONFIG_KEY_DEFAULT_TIMEZONE.to_owned(), json!("Asia/Tokyo"));
    values.insert(CONFIG_KEY_HEARTBEAT_ENABLED.to_owned(), json!(false));
    values.insert(CONFIG_KEY_HEARTBEAT_CRON.to_owned(), json!("0 8 * * *"));
    values.insert(CONFIG_KEY_QUIET_HOURS_START.to_owned(), json!("22:30"));
    values.insert(CONFIG_KEY_QUIET_HOURS_END.to_owned(), json!("07:15"));
    values.insert(CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD.to_owned(), json!(3));

    let snap = ExtensionConfigSnapshot {
        extension_id: "scheduler".to_owned(),
        schema_version: 1,
        revision: 4,
        values,
        secrets: BTreeMap::new(),
    };
    let resolved = SchedulerRuntimeConfig::from_snapshot(&snap, &defaults)?;
    assert_eq!(resolved.default_timezone.as_deref(), Some("Asia/Tokyo"));
    assert!(!resolved.heartbeat_enabled);
    assert_eq!(resolved.quiet_hours_start, "22:30");
    assert_eq!(resolved.quiet_hours_end, "07:15");
    assert_eq!(resolved.circuit_breaker_threshold, 3);

    // Invalid timezone rejected
    let mut bad_tz = BTreeMap::new();
    bad_tz.insert(
        CONFIG_KEY_DEFAULT_TIMEZONE.to_owned(),
        json!("Mars/Olympus"),
    );
    let bad_snap = ExtensionConfigSnapshot {
        extension_id: "scheduler".to_owned(),
        schema_version: 1,
        revision: 5,
        values: bad_tz,
        secrets: BTreeMap::new(),
    };
    assert!(SchedulerRuntimeConfig::from_snapshot(&bad_snap, &defaults).is_err());

    // Identical quiet start/end rejected when enabled
    let bad_quiet = SchedulerRuntimeConfig {
        quiet_hours_enabled: true,
        quiet_hours_start: "23:00".to_owned(),
        quiet_hours_end: "23:00".to_owned(),
        ..SchedulerRuntimeConfig::default()
    };
    assert!(bad_quiet.validate().is_err());
    Ok(())
}

#[test]
fn env_fallback_loader_parses_all_override_vars() -> TestResult {
    assert_ne!(ENV_SPECS, []);
    let cfg = load_fallback_config_from(|k| match k {
        OMACHINE_SCHEDULER_DEFAULT_TIMEZONE => Some("UTC".to_owned()),
        OMACHINE_SCHEDULER_QUIET_HOURS_ENABLED | OMACHINE_SCHEDULER_HEARTBEAT_ENABLED => {
            Some("false".to_owned())
        }
        OMACHINE_SCHEDULER_CIRCUIT_BREAKER_THRESHOLD => Some("7".to_owned()),
        _ => None,
    })?;
    assert_eq!(cfg.default_timezone.as_deref(), Some("UTC"));
    assert!(!cfg.quiet_hours_enabled);
    assert!(!cfg.heartbeat_enabled);
    assert_eq!(cfg.circuit_breaker_threshold, 7);
    Ok(())
}

#[test]
fn actor_owner_scope_unifies_foreground_and_control_and_isolates_bots_and_extensions() -> TestResult
{
    let fg = Actor::Foreground;
    let ctrl = Actor::Control {
        source_id: SourceId::new("cli:laptop")?,
    };
    let bot = Actor::Bot {
        id: BotId::new("bot_abc")?,
        name: "worker".to_owned(),
        role: None,
        hop: 0,
    };
    let ext = Actor::Extension {
        id: ExtensionId::new("memory")?,
    };

    assert_eq!(actor_owner_scope(&fg), OWNER_SCOPE_USER);
    assert_eq!(actor_owner_scope(&ctrl), OWNER_SCOPE_USER);
    assert_eq!(actor_owner_scope(&bot), "bot:bot_abc");
    assert_eq!(actor_owner_scope(&ext), "ext:memory");

    assert!(is_admin_actor(&fg));
    assert!(is_admin_actor(&ctrl));
    assert!(!is_admin_actor(&bot));
    assert!(!is_admin_actor(&ext));
    Ok(())
}

#[test]
fn pure_validators_and_payload_matcher_enforce_bounds() -> TestResult {
    assert_eq!(validate_title("  Drink water\nnow  ")?, "Drink water now");
    assert!(validate_title("   ").is_err());

    assert_eq!(validate_key("daily:briefing", false)?, "daily:briefing");
    assert!(validate_key("system:heartbeat", false).is_err());
    assert!(validate_key("system:heartbeat", true).is_ok());
    assert!(validate_key("bad key!", false).is_err());

    assert!(validate_tick_slug("nightly_sync").is_ok());
    assert!(validate_tick_slug("a.b").is_err());
    assert!(validate_tick_slug("").is_err());

    assert!(validate_signal_trigger_pattern("ci.build.finished").is_ok());
    assert!(validate_signal_trigger_pattern("scheduler.run.fired").is_err());
    assert!(validate_signal_trigger_pattern("scheduler.*").is_err());

    assert_eq!(
        validate_tags(&["work".to_owned(), "work".to_owned(), "urgent".to_owned()])?,
        vec!["work".to_owned(), "urgent".to_owned()]
    );
    assert!(validate_tags(&(0..9).map(|i| format!("t{i}")).collect::<Vec<_>>()).is_err());

    let mut big_meta = serde_json::Map::new();
    big_meta.insert("blob".to_owned(), json!("x".repeat(5_000)));
    assert!(validate_metadata(&big_meta).is_err());

    assert!(
        TargetSpec::Signal {
            slug: "bad.slug".to_owned(),
            data: json!({})
        }
        .validate()
        .is_err()
    );

    let payload = json!({ "proc": { "id": "p1", "exit_code": 0 }, "tag": "train" });
    let ok_filter = json!({ "proc.id": "p1", "proc.exit_code": 0 })
        .as_object()
        .ok_or("expected json object")?
        .clone();
    let bad_filter = json!({ "proc.exit_code": 1 })
        .as_object()
        .ok_or("expected json object")?
        .clone();
    assert!(payload_matches(&payload, Some(&ok_filter)));
    assert!(!payload_matches(&payload, Some(&bad_filter)));
    assert!(payload_matches(&payload, None));
    Ok(())
}

#[test]
fn job_update_request_distinguishes_omitted_null_and_present_double_options() -> TestResult {
    let omitted: JobUpdateRequest = serde_json::from_value(json!({ "job_id": "job_1" }))?;
    assert_eq!(omitted.max_runs, None);
    assert_eq!(omitted.expires_at, None);

    let cleared: JobUpdateRequest = serde_json::from_value(json!({
        "job_id": "job_1",
        "max_runs": null,
        "expires_at": null
    }))?;
    assert_eq!(cleared.max_runs, Some(None));
    assert_eq!(cleared.expires_at, Some(None));

    let updated: JobUpdateRequest = serde_json::from_value(json!({
        "job_id": "job_1",
        "max_runs": 5,
        "expires_at": "2027-01-01T00:00:00Z"
    }))?;
    assert_eq!(updated.max_runs, Some(Some(5)));
    assert_eq!(
        updated.expires_at,
        Some(Some("2027-01-01T00:00:00Z".to_owned()))
    );
    Ok(())
}

#[test]
fn scheduler_capability_groups_and_heartbeat_prompt_link_cleanly_without_cross_ext_hardcodes()
-> TestResult {
    use om_ext_scheduler::{
        DEFAULT_HEARTBEAT_PROMPT, SCHEDULER_JOBS_GROUP, SCHEDULER_WAKE_GROUP, SchedulerManager,
        TOOL_JOBS_CANCEL, TOOL_JOBS_CREATE, TOOL_JOBS_LIST, TOOL_JOBS_UPDATE, TOOL_WAKE_SET,
    };
    use proto::capability::{
        KERNEL_CAPABILITY_SEND, KERNEL_CAPABILITY_SPAWN, KERNEL_CAPABILITY_TALK,
        encode_remote_capability_name, link_capability_template, link_schema_descriptions,
        namespace_remote_group,
    };

    for raw_source in ["ext:scheduler", "ext:scheduler-work"] {
        let source_id = SourceId::new(raw_source)?;
        for group in SchedulerManager::capability_groups() {
            let namespaced = namespace_remote_group(&source_id, &group.name);
            let raw_names: Vec<&str> = group.entries.iter().map(|e| e.name.as_str()).collect();

            if let Some(claim) = &group.claim {
                let linked = link_capability_template(claim, &namespaced, &raw_names);
                assert_eq!(linked.unresolved, Vec::<String>::new());
                assert!(!linked.text.contains("sleep Idle"));
            }
            let inst = group
                .instructions
                .as_deref()
                .ok_or("missing instructions")?;
            let linked_inst = link_capability_template(inst, &namespaced, &raw_names);
            assert!(
                linked_inst.unresolved.is_empty(),
                "group '{}' unresolved: {:?}",
                group.name,
                linked_inst.unresolved
            );
            assert!(!linked_inst.text.contains("sleep Idle"));
            if group.name == SCHEDULER_JOBS_GROUP {
                let create_wire = encode_remote_capability_name(
                    &source_id,
                    SCHEDULER_JOBS_GROUP,
                    TOOL_JOBS_CREATE,
                );
                assert!(linked_inst.text.contains(&create_wire));
                assert!(linked_inst.text.contains(KERNEL_CAPABILITY_SEND));
            } else if group.name == SCHEDULER_WAKE_GROUP {
                let set_wire =
                    encode_remote_capability_name(&source_id, SCHEDULER_WAKE_GROUP, TOOL_WAKE_SET);
                assert!(linked_inst.text.contains(&set_wire));
                assert!(linked_inst.text.contains(KERNEL_CAPABILITY_TALK));
                assert!(!linked_inst.text.contains("[source: ext:scheduler]"));
            }

            for entry in &group.entries {
                let desc = link_capability_template(&entry.description, &namespaced, &raw_names);
                assert_eq!(desc.unresolved, Vec::<String>::new());
                let mut schema = entry.params_schema.clone();
                let schema_unresolved =
                    link_schema_descriptions(&mut schema, &namespaced, &raw_names);
                assert_eq!(schema_unresolved, Vec::<String>::new());
                assert_all_schema_properties_described(&schema, &entry.name)?;
                assert!(!schema.to_string().contains("config.min_interval_secs"));
            }
        }

        let jobs_ns = namespace_remote_group(&source_id, SCHEDULER_JOBS_GROUP);
        let linked_hb = link_capability_template(
            DEFAULT_HEARTBEAT_PROMPT,
            &jobs_ns,
            &[
                TOOL_JOBS_CREATE,
                TOOL_JOBS_LIST,
                TOOL_JOBS_UPDATE,
                TOOL_JOBS_CANCEL,
            ],
        );
        assert!(
            linked_hb.unresolved.is_empty(),
            "heartbeat unresolved: {:?}",
            linked_hb.unresolved
        );
        let create_wire =
            encode_remote_capability_name(&source_id, SCHEDULER_JOBS_GROUP, TOOL_JOBS_CREATE);
        assert!(linked_hb.text.contains(&create_wire));
        assert!(linked_hb.text.contains(KERNEL_CAPABILITY_SEND));
        assert!(linked_hb.text.contains(KERNEL_CAPABILITY_SPAWN));
        // Zero cross-extension hardcodes!
        for forbidden in ["self_private", "memory__recall", "`browser`", "`workspace`"] {
            assert!(
                !linked_hb.text.contains(forbidden),
                "heartbeat prompt must not hardcode '{forbidden}': {}",
                linked_hb.text
            );
        }
    }
    Ok(())
}

fn assert_all_schema_properties_described(schema: &serde_json::Value, path: &str) -> TestResult {
    let Some(props) = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(());
    };
    for (name, prop) in props {
        let field_path = format!("{path}.{name}");
        let desc = prop
            .get("description")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if desc.trim().is_empty() {
            return Err(format!("schema property '{field_path}' is missing a description").into());
        }
        assert_all_schema_properties_described(prop, &field_path)?;
    }
    Ok(())
}

#[test]
fn scheduler_capability_effects_are_valid_and_semantically_honest() -> TestResult {
    use om_ext_scheduler::{
        SCHEDULER_JOBS_GROUP, SCHEDULER_WAKE_GROUP, SchedulerManager, TOOL_JOBS_CANCEL,
        TOOL_JOBS_CREATE, TOOL_JOBS_LIST, TOOL_JOBS_UPDATE, TOOL_WAKE_LIST,
    };
    use proto::capability::{CapabilityEffect, resolve_effect_resources, resource_sets_overlap};
    use serde_json::json;

    let groups = SchedulerManager::capability_groups();
    for group in &groups {
        for entry in &group.entries {
            assert_eq!(
                entry.effect.validate_patterns(),
                Ok(()),
                "invalid effect pattern on scheduler tool '{}::{}'",
                group.name,
                entry.name
            );
        }
    }

    let jobs = groups
        .iter()
        .find(|g| g.name == SCHEDULER_JOBS_GROUP)
        .ok_or("missing jobs group")?;
    let job_effect = |name: &str| {
        jobs.entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| &e.effect)
            .ok_or_else(|| format!("missing jobs tool {name}"))
    };

    assert_eq!(
        job_effect(TOOL_JOBS_LIST)?,
        &CapabilityEffect::read_only(vec!["job:*".to_owned()])
    );
    assert_eq!(
        job_effect(TOOL_JOBS_CREATE)?,
        &CapabilityEffect::deferrable(Vec::new(), vec!["job:{key}".to_owned()])
    );
    assert_eq!(
        job_effect(TOOL_JOBS_UPDATE)?,
        &CapabilityEffect::deferrable(
            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
        )
    );
    assert_eq!(
        job_effect(TOOL_JOBS_CANCEL)?,
        &CapabilityEffect::deferrable(
            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
            vec!["job:{job_id}".to_owned(), "job:{key}".to_owned()],
        )
    );

    // Distinct keyed creates commute; updating by job_id (omitting key) widens to job:* fail-closed.
    let c1 = resolve_effect_resources(
        job_effect(TOOL_JOBS_CREATE)?.writes(),
        &json!({ "key": "a" }),
    );
    let c2 = resolve_effect_resources(
        job_effect(TOOL_JOBS_CREATE)?.writes(),
        &json!({ "key": "b" }),
    );
    let u_by_id = resolve_effect_resources(
        job_effect(TOOL_JOBS_UPDATE)?.writes(),
        &json!({ "job_id": "job_123" }),
    );
    assert!(!resource_sets_overlap(&c1, &c2));
    assert!(resource_sets_overlap(&c1, &u_by_id));

    let wake = groups
        .iter()
        .find(|g| g.name == SCHEDULER_WAKE_GROUP)
        .ok_or("missing wake group")?;
    for entry in &wake.entries {
        if entry.name == TOOL_WAKE_LIST {
            assert_eq!(
                entry.effect,
                CapabilityEffect::read_only(vec!["job:*".to_owned()])
            );
        } else {
            assert!(
                entry.effect.is_immediate(),
                "Bot wake mutation '{}' must stay Immediate",
                entry.name
            );
        }
    }
    Ok(())
}

#[test]
fn flat_scheduler_tool_schemas_omit_ops_knobs_and_nullable_patch_distinguishes_null() -> TestResult
{
    use om_ext_scheduler::{
        JobUpdateRequest, SCHEDULER_JOBS_GROUP, SchedulerManager, TOOL_JOBS_CREATE,
        TOOL_JOBS_UPDATE,
    };

    let groups = SchedulerManager::capability_groups();
    let jobs = groups
        .iter()
        .find(|g| g.name == SCHEDULER_JOBS_GROUP)
        .ok_or("missing jobs group")?;

    for tool_name in [TOOL_JOBS_CREATE, TOOL_JOBS_UPDATE] {
        let spec = jobs
            .entries
            .iter()
            .find(|e| e.name == tool_name)
            .ok_or_else(|| format!("missing tool '{tool_name}'"))?;
        let schema_str = spec.params_schema.to_string();
        assert!(
            !schema_str.contains("oneOf") && !schema_str.contains("anyOf"),
            "{tool_name} must stay flat without oneOf/anyOf"
        );
        let props = spec.params_schema["properties"]
            .as_object()
            .ok_or("missing properties object")?;
        for expected in [
            "title",
            "prompt",
            "after_secs",
            "at",
            "cron",
            "tz",
            "every_secs",
            "idle_secs",
            "on_signal",
        ] {
            assert!(
                props.contains_key(expected),
                "{tool_name} must expose flat '{expected}'"
            );
        }
        for removed in [
            "trigger",
            "target",
            "overlap_policy",
            "misfire_policy",
            "jitter_secs",
            "cooldown_secs",
            "metadata",
            "on_bot_close",
            "data",
        ] {
            assert!(
                !props.contains_key(removed),
                "{tool_name} must not expose legacy/ops field '{removed}'"
            );
        }
    }

    let omitted: JobUpdateRequest = serde_json::from_value(json!({ "key": "k" }))?;
    assert_eq!(omitted.max_runs, None);
    assert_eq!(omitted.expires_at, None);

    let cleared: JobUpdateRequest =
        serde_json::from_value(json!({ "key": "k", "max_runs": null, "expires_at": null }))?;
    assert_eq!(cleared.max_runs, Some(None));
    assert_eq!(cleared.expires_at, Some(None));

    let updated: JobUpdateRequest = serde_json::from_value(json!({
        "key": "k",
        "max_runs": 5,
        "expires_at": "2030-01-01T00:00:00Z"
    }))?;
    assert_eq!(updated.max_runs, Some(Some(5)));
    assert_eq!(
        updated.expires_at,
        Some(Some("2030-01-01T00:00:00Z".to_owned()))
    );
    Ok(())
}

#[test]
fn unconfigured_utc_timezone_notice_and_manifest_min_interval_description_are_aligned() -> TestResult
{
    assert!(is_utc_timezone("UTC"));
    assert!(is_utc_timezone("Etc/UTC"));
    assert!(!is_utc_timezone("Asia/Shanghai"));

    assert_eq!(
        format_unconfigured_utc_notice("Etc/UTC", false).as_deref(),
        Some(
            "timezone=Etc/UTC (unconfigured host fallback — confirm the user's local timezone before scheduling local wall-clock times)"
        )
    );
    assert!(format_unconfigured_utc_notice("UTC", false).is_some());
    assert!(format_unconfigured_utc_notice("UTC", true).is_none());
    assert!(format_unconfigured_utc_notice("Etc/UTC", true).is_none());
    assert!(format_unconfigured_utc_notice("Asia/Shanghai", false).is_none());

    let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
    let min_interval = manifest
        .config
        .fields
        .iter()
        .find(|f| f.key == "min_interval_secs")
        .ok_or("missing min_interval_secs field in extension.toml")?;
    let desc = min_interval.description.as_deref().unwrap_or_default();
    assert!(
        desc.contains("every") && desc.contains("idle") && !desc.contains("wake_set"),
        "min_interval_secs description must match normalize_trigger semantics: {desc}"
    );
    Ok(())
}
