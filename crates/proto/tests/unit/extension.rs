// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure contract round-trip tests for `proto::hook`, `proto::signal`, `ExtensionId`,
//! `namespace_remote_group`, `ExtensionPermissions`, and `ExtensionManifest`.

use std::collections::BTreeSet;

use proto::capability::namespace_remote_group;
use proto::event::{Event, EventKind, EventStream, Part, Priority, Source, StreamFrame};
use proto::extension::{
    EXTENSION_MANIFEST_SCHEMA_VERSION, ExtensionManifest, ExtensionMetaSection,
    ExtensionPermissionsSection, ExtensionRuntimeSection, ExtensionRuntimeTarget,
    current_platform_target, is_forbidden_pass_env_key, is_valid_platform_target,
};
use proto::hook::{
    AfterCapabilityOutput, AfterCapabilityPayload, BeforeCapabilityPayload,
    BeforeCapabilityVerdict, BeforeInferOutput, BeforeInferPayload, BeforeInputPayload,
    BeforeInputVerdict, HookInput, HookOutput, HookPoint, is_valid_hook_id,
};
use proto::permissions::{
    is_valid_control_call_pattern, is_valid_control_namespace, is_valid_extension_id,
    is_valid_signal_name, is_valid_signal_namespace, is_valid_signal_pattern,
    resolve_extension_control_namespace, signal_pattern_matches,
};
use proto::runtime::{ExtensionInferenceGuardrails, RuntimeConfigPatch};
use proto::signal::{
    CustomSignal, MAX_SIGNAL_FILTER_BOT_IDS, MAX_SIGNAL_FILTER_PATTERNS, Signal, SignalChannel,
    SignalEmitRequest, SignalFilter, SignalTopic,
};
use proto::{Actor, ExtensionId, ExtensionPermissions, Map, SourceId, SyscallScope, UpcallKind};
use serde_json::json;

use crate::TestResult;

#[test]
fn hook_identifiers_and_point_mappings_validate() -> TestResult {
    assert!(is_valid_hook_id("memory.recall_v1"));
    assert!(!is_valid_hook_id(""));
    assert!(!is_valid_hook_id("BadHook"));
    assert!(!is_valid_hook_id(&"a".repeat(65)));

    let pairs = [
        (
            HookInput::BeforeInput(BeforeInputPayload {
                source: Source::new(SourceId::new("cli:dev")?, "cli"),
                parts: vec![Part::text("hi")],
                priority: Priority::High,
                reply_to: Some(7),
                meta: Map::new(),
            }),
            HookOutput::BeforeInput(BeforeInputVerdict::Rewrite {
                parts: vec![Part::text("HI")],
                priority: Some(Priority::Urgent),
                meta: None,
            }),
        ),
        (
            HookInput::BeforeInfer(BeforeInferPayload {
                actor: Actor::Foreground,
                model_id: "smart".to_owned(),
                trigger_parts: vec![Part::text("hi")],
                turn_id: Some(42),
                trigger_sources: vec![Source::new(SourceId::new("cli:dev")?, "cli")],
                now_ms: 1_700_000_000_000,
                remaining_bytes: 16_384,
            }),
            HookOutput::BeforeInfer(BeforeInferOutput {
                inject_texts: vec!["remembered fact".to_owned()],
            }),
        ),
        (
            HookInput::BeforeCapability(BeforeCapabilityPayload {
                actor: Actor::Foreground,
                call_id: "c1".to_owned(),
                name: "shell__exec".to_owned(),
                args: json!({ "cmd": "ls" }),
            }),
            HookOutput::BeforeCapability(BeforeCapabilityVerdict::Deny {
                reason: "needs approval".to_owned(),
            }),
        ),
        (
            HookInput::AfterCapability(AfterCapabilityPayload {
                actor: Actor::Foreground,
                call_id: "c1".to_owned(),
                name: "shell__exec".to_owned(),
                parts: vec![Part::text("SECRET")],
                is_error: false,
            }),
            HookOutput::AfterCapability(AfterCapabilityOutput::Replace {
                parts: vec![Part::text("[REDACTED]")],
                is_error: None,
            }),
        ),
    ];

    for (input, output) in pairs {
        assert_eq!(input.point(), output.point());
    }

    // Legacy v0.1.1 BeforeInferPayload JSON (without turn_id / trigger_sources) deserializes cleanly.
    let legacy: BeforeInferPayload = serde_json::from_value(json!({
        "actor": { "kind": "foreground" },
        "model_id": "smart",
        "trigger_parts": [{ "type": "text", "text": "hello" }],
        "now_ms": 1_700_000_000_000_i64,
        "remaining_bytes": 4096
    }))?;
    assert_eq!(legacy.turn_id, None);
    assert!(legacy.trigger_sources.is_empty());

    let modern = BeforeInferPayload {
        actor: Actor::Foreground,
        model_id: "smart".to_owned(),
        trigger_parts: vec![Part::text("hello")],
        turn_id: Some(99),
        trigger_sources: vec![Source::new(SourceId::new("desktop:homie")?, "desktop")],
        now_ms: 1_700_000_000_000,
        remaining_bytes: 4096,
    };
    let encoded = serde_json::to_value(&modern)?;
    let decoded: BeforeInferPayload = serde_json::from_value(encoded)?;
    assert_eq!(decoded, modern);
    Ok(())
}

#[test]
fn signal_filter_and_extension_permissions_enforce_boundaries() -> TestResult {
    let feishu_ev = Signal::EventAppended {
        event: Event {
            id: 1,
            stream: EventStream::Channel(SourceId::new("feishu:oc_123")?),
            source: None,
            kind: EventKind::User {
                parts: vec![Part::text("ping")],
            },
            created_at: 100,
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
        },
        standalone: false,
    };
    let cli_ev = Signal::EventAppended {
        event: Event {
            id: 2,
            stream: EventStream::Channel(SourceId::new("cli:mac")?),
            source: None,
            kind: EventKind::User {
                parts: vec![Part::text("ping")],
            },
            created_at: 101,
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
        },
        standalone: false,
    };
    let stream_ev = Signal::Stream {
        actor: Actor::Foreground,
        turn_id: 1,
        frame: StreamFrame::Text {
            text: "hi".to_owned(),
        },
    };
    let turn_ev = Signal::TurnFinished {
        actor: Actor::Foreground,
        turn_id: 1,
        aborted: false,
        final_event_id: Some(1),
    };

    let feishu_only = SignalFilter::topics([SignalTopic::Events]).with_channel_prefix("feishu:");
    assert!(feishu_only.matches(&feishu_ev));
    assert!(!feishu_only.matches(&cli_ev));
    assert!(!feishu_only.matches(&stream_ev));

    // channel_prefix excludes non-EventAppended signals even when `topics` is empty.
    let prefix_all_topics = SignalFilter::all().with_channel_prefix("feishu:");
    assert!(prefix_all_topics.matches(&feishu_ev));
    assert!(!prefix_all_topics.matches(&cli_ev));
    assert!(!prefix_all_topics.matches(&turn_ev));
    assert!(!prefix_all_topics.matches(&stream_ev));

    let ev_rt: Signal = serde_json::from_str(&serde_json::to_string(&feishu_ev)?)?;
    assert_eq!(ev_rt, feishu_ev);

    // ExtensionId enforces strict kebab-case [a-z0-9-] and rejects underscores & reserved names.
    assert!(is_valid_extension_id("mcp"));
    assert!(is_valid_extension_id("memory-v2-beta"));
    assert!(!is_valid_extension_id(""));
    assert!(!is_valid_extension_id("BadExt"));
    assert!(!is_valid_extension_id("memory_v2"));
    assert!(!is_valid_extension_id("9ext"));
    assert!(!is_valid_extension_id("bad--ext"));
    assert!(!is_valid_extension_id("bad-"));
    for reserved in [
        "chat", "events", "status", "ext", "kernel", "secret", "skill", "signal", "machine",
    ] {
        assert!(
            ExtensionId::new(reserved).is_err(),
            "reserved extension id '{reserved}' must be rejected"
        );
    }

    let mem_id = ExtensionId::new("memory")?;
    assert_eq!(mem_id.source_id().as_str(), "ext:memory");
    assert_eq!(mem_id.state_prefix(), "ext:memory:");
    assert_eq!(mem_id.slot_prefix(), "ext:memory:");
    assert_eq!(mem_id.secret_namespace(), "memory");

    let mut perms = ExtensionPermissions::minimal(mem_id);
    perms.upcalls = BTreeSet::from([UpcallKind::Hook, UpcallKind::Signal]);
    perms.syscalls = BTreeSet::from([SyscallScope::Storage, SyscallScope::Inference]);
    perms.hook_points = BTreeSet::from([HookPoint::BeforeInfer]);
    perms.control_provide = BTreeSet::from(["memory".to_owned()]);
    perms.control_call = BTreeSet::from(["scheduler.upsert".to_owned(), "workspace.*".to_owned()]);
    perms.signal_emit = BTreeSet::from(["memory".to_owned()]);

    assert_eq!(perms.key_prefix(), "ext:memory:");
    assert!(perms.allows_hook_point(HookPoint::BeforeInfer));
    assert!(!perms.allows_hook_point(HookPoint::BeforeCapability));
    assert!(!perms.allows_control_provide("memory"));
    assert!(perms.allows_control_call("scheduler.upsert"));
    assert!(!perms.allows_control_call("scheduler.delete"));
    assert!(perms.allows_control_call("workspace.status"));
    assert!(!perms.allows_control_call("bot.spawn"));
    assert!(!perms.allows_control_call("secret.get"));
    assert!(perms.allows_signal_emit("memory.entry.created"));
    assert!(!perms.allows_signal_emit("scheduler.job.fired"));
    assert!(!perms.allows_signal_emit("signal.emit"));

    let perms_rt: ExtensionPermissions = serde_json::from_str(&serde_json::to_string(&perms)?)?;
    assert_eq!(perms_rt, perms);
    Ok(())
}

#[test]
fn source_id_extension_id_and_control_namespace_resolution() -> TestResult {
    let mem_id = ExtensionId::new("memory")?;
    assert_eq!(mem_id.source_id().extension_id().as_ref(), Some(&mem_id));
    assert_eq!(SourceId::new("ext:memory:sub")?.extension_id(), None);
    assert_eq!(SourceId::new("cli:laptop")?.extension_id(), None);
    assert_eq!(SourceId::new("ext:kernel")?.extension_id(), None);

    let ws_mac = SourceId::new("ext:workspace-macbook")?;
    assert_eq!(
        resolve_extension_control_namespace(&ws_mac, None, "workspace"),
        Ok("workspace-macbook".to_owned())
    );
    assert_eq!(
        resolve_extension_control_namespace(&ws_mac, Some("workspace-macbook-gpu"), "workspace"),
        Ok("workspace-macbook-gpu".to_owned())
    );
    assert!(resolve_extension_control_namespace(&ws_mac, Some("workspace"), "workspace").is_err());
    assert!(resolve_extension_control_namespace(&ws_mac, Some("control"), "workspace").is_err());
    assert!(resolve_extension_control_namespace(&ws_mac, Some(""), "workspace").is_err());

    let peer_node = SourceId::new("node:macbook")?;
    assert_eq!(
        resolve_extension_control_namespace(&peer_node, None, "workspace"),
        Ok("workspace".to_owned())
    );
    assert_eq!(
        resolve_extension_control_namespace(&peer_node, Some("workspace-macbook"), "workspace"),
        Ok("workspace-macbook".to_owned())
    );
    assert!(resolve_extension_control_namespace(&peer_node, Some("status"), "workspace").is_err());
    Ok(())
}

#[test]
fn control_call_patterns_and_wildcard_enforce_single_track_isolation() -> TestResult {
    let mut wildcard_perms = ExtensionPermissions::minimal(ExtensionId::new("scheduler")?);
    wildcard_perms.control_call.insert("*".to_owned());
    assert!(wildcard_perms.allows_control_call("memory.consolidate"));
    assert!(wildcard_perms.allows_control_call("backup.run_now"));
    for reserved_op in [
        "bot.spawn",
        "secret.get",
        "config.patch",
        "ext.install",
        "token.create",
        "state.get",
        "slot.put",
        "status.get",
    ] {
        assert!(
            !wildcard_perms.allows_control_call(reserved_op),
            "wildcard control_call must never allow reserved kernel op '{reserved_op}'"
        );
    }

    let valid = sample_mcp_manifest();
    for ok_call in ["*", "scheduler.*", "scheduler.upsert", "foo-bar.run_v2.now"] {
        let mut ok = valid.clone();
        ok.permissions.control_call = BTreeSet::from([ok_call.to_owned()]);
        ok.validate().map_err(std::io::Error::other)?;
    }
    for bad_call in [
        "",
        "**",
        "bot.*",
        "bot.spawn",
        "secret.get",
        "config.patch",
        "ext.install",
        "token.create",
        "state.get",
        "slot.put",
        "scheduler",
        "scheduler.",
        "scheduler.a..b",
        "scheduler.bad space",
        "scheduler.BAD",
        "*.upsert",
    ] {
        let mut bad = valid.clone();
        bad.permissions.control_call = BTreeSet::from([bad_call.to_owned()]);
        assert!(
            bad.validate().is_err(),
            "expected invalid or reserved control_call '{bad_call}' rejected"
        );
    }
    Ok(())
}

#[test]
fn custom_signal_patterns_filter_and_manifest_emit_enforce_boundaries() -> TestResult {
    assert!(is_valid_signal_namespace("memory"));
    assert!(is_valid_signal_namespace("memory-v2"));
    for bad_ns in ["bot", "signal", "event", "kernel", "system", "secret"] {
        assert!(!is_valid_signal_namespace(bad_ns), "ns '{bad_ns}'");
    }
    assert!(is_valid_signal_name("memory.entry.created"));
    assert!(!is_valid_signal_name("memory"));
    assert!(!is_valid_signal_name("memory.*"));
    assert!(!is_valid_signal_name("signal.emit"));
    assert!(!is_valid_signal_name("kernel.turn.finished"));

    for ok_pat in ["*", "memory.*", "memory.entry.*", "memory.entry.created"] {
        assert!(is_valid_signal_pattern(ok_pat), "pat '{ok_pat}'");
    }
    for bad_pat in [
        "",
        "bot.*",
        "signal.*",
        "kernel.*",
        "memory.",
        "memory..a",
        "*.x",
    ] {
        assert!(!is_valid_signal_pattern(bad_pat), "bad pat '{bad_pat}'");
    }
    assert!(signal_pattern_matches("*", "memory.entry.created"));
    assert!(signal_pattern_matches("memory.*", "memory.entry.created"));
    assert!(!signal_pattern_matches("memory.*", "memory-v2.created"));
    assert!(signal_pattern_matches(
        "memory.entry.*",
        "memory.entry.created"
    ));
    assert!(!signal_pattern_matches(
        "memory.entry.*",
        "memory.entries.created"
    ));

    let ext_a = Actor::Extension {
        id: ExtensionId::new("memory")?,
    };
    let ext_b = Actor::Extension {
        id: ExtensionId::new("scheduler")?,
    };
    let custom_sig = Signal::Custom(Box::new(CustomSignal {
        id: "sig_1".to_owned(),
        name: "memory.entry.created".to_owned(),
        source: ext_a.clone(),
        ts_ms: 1_700_000_000_000,
        payload: json!({ "key": "city" }),
        hop: 0,
        parent_signal_id: None,
        correlation_id: Some("sig_1".to_owned()),
    }));
    let custom_json = serde_json::to_value(&custom_sig)?;
    assert_eq!(custom_json["type"], "custom");
    assert_eq!(custom_json["name"], "memory.entry.created");
    assert_eq!(serde_json::from_value::<Signal>(custom_json)?, custom_sig);
    let turn_sig = Signal::TurnFinished {
        actor: Actor::Foreground,
        turn_id: 1,
        aborted: false,
        final_event_id: None,
    };

    let custom_only = SignalFilter::custom(["memory.*"]).with_exclude_self(true);
    assert!(!custom_only.wants_facts());
    assert!(custom_only.wants_custom());
    assert!(!custom_only.wants_stream());
    assert!(custom_only.matches_for(&custom_sig, Some(&ext_b)));
    assert!(!custom_only.matches_for(&custom_sig, Some(&ext_a)));
    assert!(!custom_only.matches_for(&turn_sig, Some(&ext_b)));

    // Combined topics (`Turns` + `Custom`) apply `custom_patterns` only to `Custom` signals.
    let combined = SignalFilter::topics([SignalTopic::Turns, SignalTopic::Custom])
        .with_custom_patterns(["memory.*"]);
    assert!(combined.wants_facts());
    assert!(combined.wants_custom());
    assert!(!combined.wants_stream());
    assert!(combined.matches(&turn_sig));
    assert!(combined.matches(&custom_sig));

    // Manifest `signal_emit` works without requiring `UpcallKind::Signal` (emit-only extensions).
    let mut emit_only = sample_mcp_manifest();
    emit_only.permissions.signal_emit =
        BTreeSet::from(["$self".to_owned(), "$self-events".to_owned()]);
    emit_only.validate().map_err(std::io::Error::other)?;
    let mut bad_emit = sample_mcp_manifest();
    bad_emit.permissions.signal_emit = BTreeSet::from(["memory".to_owned()]);
    assert!(bad_emit.validate().is_err());
    Ok(())
}

#[test]
fn signal_filter_bot_ids_and_bot_control_scope_enforce_boundaries() -> TestResult {
    let fg_stream = Signal::Stream {
        actor: Actor::Foreground,
        turn_id: 1,
        frame: StreamFrame::Text {
            text: "hi".to_owned(),
        },
    };
    let bot_a = proto::BotId::new("bot_alpha")?;
    let bot_b = proto::BotId::new("bot_beta")?;
    let bot_a_stream = Signal::Stream {
        actor: Actor::Bot {
            id: bot_a.clone(),
            name: "alpha".to_owned(),
            role: Some("coder".to_owned()),
            hop: 0,
        },
        turn_id: 7,
        frame: StreamFrame::Text {
            text: "patch".to_owned(),
        },
    };
    let bot_b_status = Signal::BotStatusChanged {
        bot_id: bot_b.clone(),
        name: "beta".to_owned(),
        status: proto::store::BotStatus::Running,
        status_note: None,
    };
    let bot_a_usage = Signal::UsageRecorded {
        actor: format!("bot:{bot_a}"),
        model: "m".to_owned(),
        vendor: "v".to_owned(),
        input_tokens: 1,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 1,
        reasoning_tokens: 0,
        cost_usd: None,
        latency_ms: 1,
    };
    assert_eq!(fg_stream.bot_id(), None);
    assert_eq!(bot_a_stream.bot_id(), Some("bot_alpha"));
    assert_eq!(bot_b_status.bot_id(), Some("bot_beta"));
    assert_eq!(bot_a_usage.bot_id(), Some("bot_alpha"));

    let bot_a_filter = SignalFilter::all().with_bot_ids([bot_a]);
    assert!(bot_a_filter.wants_facts());
    assert!(!bot_a_filter.wants_custom());
    assert!(bot_a_filter.wants_stream());
    assert!(bot_a_filter.matches(&bot_a_stream));
    assert!(bot_a_filter.matches(&bot_a_usage));
    assert!(!bot_a_filter.matches(&bot_b_status));
    assert!(!bot_a_filter.matches(&fg_stream));

    let impossible = SignalFilter::all()
        .with_channel_prefix("feishu:")
        .with_bot_ids([bot_b]);
    assert!(!impossible.wants_facts());
    assert!(!impossible.wants_custom());
    assert!(!impossible.wants_stream());
    assert!(!impossible.matches(&bot_b_status));

    assert_eq!(SyscallScope::BotControl.as_str(), "bot_control");
    assert_eq!(SyscallScope::IdentitySign.as_str(), "identity_sign");
    assert_eq!(SyscallScope::Skills.as_str(), "skills");
    assert!(SyscallScope::ALL.contains(&SyscallScope::BotControl));
    assert!(SyscallScope::ALL.contains(&SyscallScope::IdentitySign));
    assert!(SyscallScope::ALL.contains(&SyscallScope::Skills));
    Ok(())
}

#[test]
fn namespace_remote_group_is_collision_free_across_canonical_and_ambiguous_sources() -> TestResult {
    // Canonical ExtensionId sources encode cleanly and injectively without underscores in id.
    let mcp = ExtensionId::new("mcp")?.source_id();
    assert_eq!(
        namespace_remote_group(&mcp, "demo_stdio"),
        "ext_mcp_demo_stdio"
    );

    let ext_ab = ExtensionId::new("a-b")?.source_id();
    let ext_a = ExtensionId::new("a")?.source_id();
    assert_ne!(
        namespace_remote_group(&ext_ab, "c"),
        namespace_remote_group(&ext_a, "b-c")
    );

    // Ambiguous non-canonical remote SourceIds containing `_` or lacking `:` receive FNV-1a tags.
    let node_ab = SourceId::new("node:a_b")?;
    let node_a = SourceId::new("node:a")?;
    assert_ne!(
        namespace_remote_group(&node_ab, "c"),
        namespace_remote_group(&node_a, "b_c")
    );

    let bare = SourceId::new("foo")?;
    let colon = SourceId::new("foo:a")?;
    assert_ne!(
        namespace_remote_group(&bare, "a_b"),
        namespace_remote_group(&colon, "b")
    );
    Ok(())
}

fn sample_mcp_manifest() -> ExtensionManifest {
    ExtensionManifest {
        schema_version: EXTENSION_MANIFEST_SCHEMA_VERSION,
        extension: ExtensionMetaSection {
            package: proto::PackageId::new("omachine/mcp")
                .unwrap_or_else(|e| panic!("valid pkg: {e}")),
            version: "0.1.0".to_owned(),
            name: Some("MCP Adapter".to_owned()),
            description: Some("Hot-pluggable MCP bridge".to_owned()),
            protocol: proto::wire::EXTENSION_PROTOCOL_VERSION.to_owned(),
            api_level: proto::wire::EXTENSION_API_LEVEL,
            required_features: BTreeSet::new(),
        },
        contracts: proto::ExtensionContractsSection::default(),
        runtime: ExtensionRuntimeSection {
            command: Some("bin/oms-ext-mcp".to_owned()),
            args: vec!["--stdio".to_owned()],
            cli_command: Some("bin/om-mcp".to_owned()),
            targets: std::collections::BTreeMap::new(),
            pass_env: vec!["CUSTOM_CA_BUNDLE".to_owned()],
        },
        permissions: ExtensionPermissionsSection {
            upcalls: BTreeSet::from([UpcallKind::Capability, UpcallKind::Control]),
            syscalls: BTreeSet::from([SyscallScope::Storage, SyscallScope::Secrets]),
            hook_points: BTreeSet::new(),
            control_provide: BTreeSet::from(["$self".to_owned()]),
            control_call: BTreeSet::new(),
            control_call_interfaces: BTreeSet::new(),
            signal_emit: BTreeSet::new(),
            inference_models: BTreeSet::new(),
        },
        config: proto::ExtensionConfigSchema::default(),
    }
}

#[test]
fn extension_manifest_validates_strict_boundaries_and_maps_permissions() -> TestResult {
    let valid = sample_mcp_manifest();
    valid.validate().map_err(std::io::Error::other)?;
    let mcp_id = valid
        .default_extension_id()
        .map_err(std::io::Error::other)?;
    let mapped = valid
        .bind_permissions(&mcp_id)
        .map_err(std::io::Error::other)?;
    assert_eq!(mapped.extension_id.as_str(), "mcp");
    assert!(mapped.allows_upcall(UpcallKind::Capability));
    assert!(mapped.allows_upcall(UpcallKind::Control));
    assert!(!mapped.allows_upcall(UpcallKind::Hook));
    assert!(mapped.allows_syscall(SyscallScope::Storage));
    assert!(mapped.allows_syscall(SyscallScope::Secrets));
    assert!(!mapped.allows_syscall(SyscallScope::Inference));
    assert_eq!(mapped.control_provide, BTreeSet::from(["mcp".to_owned()]));
    assert!(mapped.control_call.is_empty());

    // Binding the same manifest under `--as mcp-west` projects `$self` cleanly.
    let west_id = ExtensionId::new("mcp-west")?;
    let west_perms = valid
        .bind_permissions(&west_id)
        .map_err(std::io::Error::other)?;
    assert_eq!(
        west_perms.control_provide,
        BTreeSet::from(["mcp-west".to_owned()])
    );

    let mut bad = valid.clone();
    bad.schema_version = 99;
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.runtime.command = Some("../escape".to_owned());
    assert!(bad.validate().is_err());

    let mut bad_empty = valid.clone();
    bad_empty.runtime.command = None;
    assert!(bad_empty.validate().is_err());

    let mut bad = valid.clone();
    bad.runtime.cli_command = Some("/usr/bin/sh".to_owned());
    assert!(bad.validate().is_err());

    verify_manifest_pass_env_and_namespaces(&valid)
}

fn verify_manifest_pass_env_and_namespaces(valid: &ExtensionManifest) -> TestResult {
    for forbidden in [
        "OMACHINE_TOKEN",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AZURE_CLIENT_SECRET",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "GITHUB_TOKEN",
        "SSH_AUTH_SOCK",
    ] {
        assert!(is_forbidden_pass_env_key(forbidden));
        let mut bad = valid.clone();
        bad.runtime.pass_env = vec![forbidden.to_owned()];
        assert!(
            bad.validate().is_err(),
            "expected forbidden pass_env '{forbidden}' rejected"
        );
    }

    // Non-secret vendor/cloud config vars remain explicitly passable via `runtime.pass_env`.
    for allowed in [
        "AWS_REGION",
        "AWS_PROFILE",
        "GCP_PROJECT",
        "GOOGLE_CLOUD_PROJECT",
        "OPENAI_BASE_URL",
        "HTTPS_PROXY",
    ] {
        assert!(!is_forbidden_pass_env_key(allowed));
        let mut ok = valid.clone();
        ok.runtime.pass_env = vec![allowed.to_owned()];
        ok.validate().map_err(std::io::Error::other)?;
    }

    // `ExtensionId::owns_source_id` allows both exact `ext:<id>` and non-empty `ext:<id>:*` sub-channels.
    let mcp_id = ExtensionId::new("mcp")?;
    for ok_src in ["ext:mcp", "ext:mcp:chat_42", "ext:mcp:a:b"] {
        assert!(mcp_id.owns_source_id(&SourceId::new(ok_src)?));
    }
    for bad_src in ["ext:mcp:", "ext:mcp2", "ext:other:chat_42", "cli:human"] {
        assert!(!mcp_id.owns_source_id(&SourceId::new(bad_src)?));
    }

    let mut bad = valid.clone();
    bad.permissions.upcalls.insert(UpcallKind::Hook);
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.permissions.hook_points.insert(HookPoint::BeforeInfer);
    assert!(bad.validate().is_err());

    // Control provide namespaces in `extension.toml` must use `$self` or `$self-<suffix>` templates.
    for bad_ns in [
        "ext",
        "secret",
        "status",
        "capability",
        "memory",
        "mcp",
        "mcp2",
    ] {
        let mut bad = valid.clone();
        bad.permissions.control_provide = BTreeSet::from([bad_ns.to_owned()]);
        assert!(
            bad.validate().is_err(),
            "expected control_provide '{bad_ns}' rejected"
        );
    }
    let mut sub_ns = valid.clone();
    sub_ns.permissions.control_provide =
        BTreeSet::from(["$self".to_owned(), "$self-admin".to_owned()]);
    sub_ns.validate().map_err(std::io::Error::other)?;
    Ok(())
}

#[test]
fn signal_channel_routing_and_inference_policy_contracts() -> TestResult {
    assert_eq!(SignalTopic::Events.channel(), SignalChannel::Fact);
    assert_eq!(SignalTopic::Turns.channel(), SignalChannel::Fact);
    assert_eq!(SignalTopic::Bots.channel(), SignalChannel::Fact);
    assert_eq!(SignalTopic::Usage.channel(), SignalChannel::Fact);
    assert_eq!(SignalTopic::Skills.channel(), SignalChannel::Fact);
    assert_eq!(SignalTopic::Runtime.channel(), SignalChannel::Fact);
    assert_eq!(SignalTopic::Custom.channel(), SignalChannel::Custom);
    assert_eq!(SignalTopic::Stream.channel(), SignalChannel::Stream);

    let all = SignalFilter::all();
    assert!(all.wants_facts());
    assert!(all.wants_custom());
    assert!(all.wants_stream());

    let fact_only = SignalFilter::topics([SignalTopic::Turns, SignalTopic::Usage]);
    assert!(fact_only.wants_facts());
    assert!(!fact_only.wants_custom());
    assert!(!fact_only.wants_stream());

    let custom_only = SignalFilter::topics([SignalTopic::Custom]);
    assert!(!custom_only.wants_facts());
    assert!(custom_only.wants_custom());
    assert!(!custom_only.wants_stream());

    let stream_only = SignalFilter::topics([SignalTopic::Stream]);
    assert!(!stream_only.wants_facts());
    assert!(!stream_only.wants_custom());
    assert!(stream_only.wants_stream());

    let prefixed = SignalFilter::all().with_channel_prefix("feishu:");
    assert!(prefixed.wants_facts());
    assert!(!prefixed.wants_custom());
    assert!(!prefixed.wants_stream());

    let mut manifest = sample_mcp_manifest();
    manifest
        .permissions
        .inference_models
        .insert("default".to_owned());
    assert!(
        manifest.validate().is_err(),
        "inference_models requires 'inference' syscall"
    );

    manifest
        .permissions
        .syscalls
        .insert(SyscallScope::Inference);
    manifest.validate().map_err(std::io::Error::other)?;
    let mcp_id = manifest
        .default_extension_id()
        .map_err(std::io::Error::other)?;
    let perms = manifest
        .bind_permissions(&mcp_id)
        .map_err(std::io::Error::other)?;
    assert!(perms.allows_inference_model("default"));
    assert!(!perms.allows_inference_model("utility-fast"));
    assert!(!perms.allows_inference_model("opus-ultra"));

    // Empty `inference_models` with `inference` syscall allows any configured model.
    let mut open_manifest = sample_mcp_manifest();
    open_manifest
        .permissions
        .syscalls
        .insert(SyscallScope::Inference);
    open_manifest.validate().map_err(std::io::Error::other)?;
    let open_perms = open_manifest
        .bind_permissions(&mcp_id)
        .map_err(std::io::Error::other)?;
    assert!(open_perms.allows_inference_model("utility-fast"));
    assert!(open_perms.allows_inference_model("default"));
    assert!(open_perms.allows_inference_model("opus-ultra"));

    // Defaults impose no output/RPM/TPM cap while keeping a modest concurrency guard.
    let defaults = ExtensionInferenceGuardrails::default();
    assert_eq!(defaults.max_output_tokens, 0);
    assert_eq!(defaults.max_requests_per_minute, 0);
    assert_eq!(defaults.max_tokens_per_minute, 0);
    assert_eq!(defaults.max_concurrency, 4);
    assert_eq!(defaults.max_daily_tokens, None);
    assert_eq!(defaults.max_daily_cost_usd, None);

    manifest
        .permissions
        .inference_models
        .insert("bad model".to_owned());
    assert!(manifest.validate().is_err());

    let guardrails = ExtensionInferenceGuardrails {
        max_output_tokens: 1024,
        max_concurrency: 2,
        max_requests_per_minute: 10,
        max_tokens_per_minute: 20_000,
        max_daily_tokens: Some(500_000),
        max_daily_cost_usd: Some(2.5),
    };
    let mut patch = RuntimeConfigPatch::default();
    patch.merge_from(&RuntimeConfigPatch {
        extension_inference: Some(guardrails.clone()),
        ..RuntimeConfigPatch::default()
    });
    assert_eq!(patch.extension_inference, Some(guardrails));
    Ok(())
}

#[test]
fn foreground_concurrency_config_validates_bounds_and_rejects_unknown_fields() -> TestResult {
    use proto::runtime::{
        DEFAULT_FOREGROUND_ARRIVAL_CONFLICT_THRESHOLD,
        DEFAULT_FOREGROUND_MAX_CONCURRENT_TRAJECTORIES, DEFAULT_FOREGROUND_MAX_REBASE_RETRIES,
        ForegroundConcurrencyConfig, ForegroundConcurrencyPatch,
        MAX_FOREGROUND_CONCURRENT_TRAJECTORIES, MAX_FOREGROUND_REBASE_RETRIES,
    };

    let mut conc = ForegroundConcurrencyConfig::default();
    conc.validate().map_err(std::io::Error::other)?;
    assert_eq!(
        conc.max_concurrent_trajectories,
        DEFAULT_FOREGROUND_MAX_CONCURRENT_TRAJECTORIES
    );
    assert_eq!(
        conc.max_rebase_retries,
        DEFAULT_FOREGROUND_MAX_REBASE_RETRIES
    );
    assert!(
        (conc.arrival_conflict_threshold - DEFAULT_FOREGROUND_ARRIVAL_CONFLICT_THRESHOLD).abs()
            < f64::EPSILON
    );

    let snapshot = conc;
    let invalid_patches = [
        ForegroundConcurrencyPatch {
            max_concurrent_trajectories: Some(0),
            ..Default::default()
        },
        ForegroundConcurrencyPatch {
            max_concurrent_trajectories: Some(MAX_FOREGROUND_CONCURRENT_TRAJECTORIES + 1),
            ..Default::default()
        },
        ForegroundConcurrencyPatch {
            max_rebase_retries: Some(0),
            ..Default::default()
        },
        ForegroundConcurrencyPatch {
            max_rebase_retries: Some(MAX_FOREGROUND_REBASE_RETRIES + 1),
            ..Default::default()
        },
        ForegroundConcurrencyPatch {
            arrival_conflict_threshold: Some(0.0),
            ..Default::default()
        },
        ForegroundConcurrencyPatch {
            arrival_conflict_threshold: Some(1.01),
            ..Default::default()
        },
        ForegroundConcurrencyPatch {
            validation_conflict_threshold: Some(f64::NAN),
            ..Default::default()
        },
    ];
    for bad in invalid_patches {
        assert!(bad.apply_to(&mut conc).is_err());
        assert_eq!(conc, snapshot);
    }
    assert!(
        serde_json::from_value::<ForegroundConcurrencyConfig>(json!({ "unknown_field": 1 }))
            .is_err()
    );
    Ok(())
}

#[test]
fn runtime_config_patch_merges_arbiter_and_foreground_concurrency() -> TestResult {
    use proto::identity::FieldPatch;
    use proto::runtime::{
        DEFAULT_FOREGROUND_MAX_REBASE_RETRIES, ForegroundConcurrencyConfig,
        ForegroundConcurrencyPatch,
    };

    let mut conc = ForegroundConcurrencyConfig::default();
    let mut conc_patch = ForegroundConcurrencyPatch::default();
    assert!(conc_patch.is_empty());
    conc_patch.merge_from(&ForegroundConcurrencyPatch {
        max_concurrent_trajectories: Some(8),
        ..Default::default()
    });
    conc_patch.merge_from(&ForegroundConcurrencyPatch {
        validation_conflict_threshold: Some(0.10),
        ..Default::default()
    });
    assert!(!conc_patch.is_empty());
    conc_patch
        .apply_to(&mut conc)
        .map_err(std::io::Error::other)?;
    assert_eq!(conc.max_concurrent_trajectories, 8);
    assert_eq!(
        conc.max_rebase_retries,
        DEFAULT_FOREGROUND_MAX_REBASE_RETRIES
    );
    assert!((conc.validation_conflict_threshold - 0.10).abs() < f64::EPSILON);

    let mut rt_patch = RuntimeConfigPatch::default();
    rt_patch.merge_from(&RuntimeConfigPatch {
        arbiter_model: FieldPatch::Set("  fast-mini  ".to_owned()),
        utility_reasoning_effort: FieldPatch::Set(proto::ReasoningEffort::Low),
        arbiter_reasoning_effort: FieldPatch::Set(proto::ReasoningEffort::Off),
        foreground_concurrency: Some(ForegroundConcurrencyPatch {
            max_concurrent_trajectories: Some(2),
            ..Default::default()
        }),
        ..RuntimeConfigPatch::default()
    });
    rt_patch.merge_from(&RuntimeConfigPatch {
        arbiter_reasoning_effort: FieldPatch::Clear,
        foreground_concurrency: Some(ForegroundConcurrencyPatch {
            max_rebase_retries: Some(5),
            ..Default::default()
        }),
        ..RuntimeConfigPatch::default()
    });
    assert_eq!(
        rt_patch.arbiter_model,
        FieldPatch::Set("fast-mini".to_owned())
    );
    assert_eq!(
        rt_patch.utility_reasoning_effort,
        FieldPatch::Set(proto::ReasoningEffort::Low)
    );
    assert_eq!(rt_patch.arbiter_reasoning_effort, FieldPatch::Clear);
    assert_eq!(
        rt_patch.foreground_concurrency,
        Some(ForegroundConcurrencyPatch {
            max_concurrent_trajectories: Some(2),
            max_rebase_retries: Some(5),
            arrival_conflict_threshold: None,
            validation_conflict_threshold: None,
        })
    );
    Ok(())
}

#[test]
fn model_slot_fallback_dag_and_inference_target_fail_closed() -> TestResult {
    use proto::event::Part;
    use proto::oracle::{InferenceGenerateRequest, InferenceTarget, ModelSlot, ReasoningEffort};

    fn resolved<'a>(
        slot: ModelSlot,
        bot: Option<&'a str>,
        util: Option<&'a str>,
        arb: Option<&'a str>,
    ) -> &'a str {
        slot.resolve_model("fg", |s| match s {
            ModelSlot::Default => None,
            ModelSlot::Bot => bot,
            ModelSlot::Utility => util,
            ModelSlot::Arbiter => arb,
        })
    }

    assert_eq!(ModelSlot::Default.fallback_slot(), None);
    assert_eq!(ModelSlot::Bot.fallback_slot(), Some(ModelSlot::Default));
    assert_eq!(ModelSlot::Utility.fallback_slot(), Some(ModelSlot::Default));
    assert_eq!(ModelSlot::Arbiter.fallback_slot(), Some(ModelSlot::Utility));
    assert_eq!(
        "arbiter".parse::<ModelSlot>().ok(),
        Some(ModelSlot::Arbiter)
    );
    assert!("unknown".parse::<ModelSlot>().is_err());

    assert_eq!(resolved(ModelSlot::Arbiter, None, None, None), "fg");
    assert_eq!(
        resolved(ModelSlot::Arbiter, None, Some("util"), None),
        "util"
    );
    assert_eq!(
        resolved(ModelSlot::Arbiter, None, Some("util"), Some("arb")),
        "arb"
    );
    assert_eq!(resolved(ModelSlot::Bot, None, Some("util"), None), "fg");

    // Flat JSON serialization for Slot target omits model & reasoning_effort.
    let slot_req = InferenceGenerateRequest::for_slot(ModelSlot::Utility, vec![Part::text("hi")]);
    let slot_json = serde_json::to_value(&slot_req)?;
    assert_eq!(slot_json["slot"], "utility");
    assert!(slot_json.get("model").is_none());
    assert!(slot_json.get("reasoning_effort").is_none());
    let slot_decoded: InferenceGenerateRequest = serde_json::from_value(slot_json)?;
    assert_eq!(slot_decoded, slot_req);

    // Flat JSON serialization for explicit Model target preserves optional reasoning_effort.
    let model_req = InferenceGenerateRequest::new(
        InferenceTarget::model("deepseek/deepseek-flash", Some(ReasoningEffort::Low)),
        vec![Part::text("hi")],
    );
    let model_json = serde_json::to_value(&model_req)?;
    assert!(model_json.get("slot").is_none());
    assert_eq!(model_json["model"], "deepseek/deepseek-flash");
    assert_eq!(model_json["reasoning_effort"], "low");
    let model_decoded: InferenceGenerateRequest = serde_json::from_value(model_json)?;
    assert_eq!(model_decoded, model_req);

    // Fail-closed rejections: neither, empty model, both, and slot + reasoning_effort.
    for invalid in [
        json!({ "parts": [{ "type": "text", "text": "x" }] }),
        json!({ "model": "   ", "parts": [{ "type": "text", "text": "x" }] }),
        json!({ "slot": "utility", "model": "m", "parts": [{ "type": "text", "text": "x" }] }),
        json!({ "slot": "utility", "reasoning_effort": "low", "parts": [{ "type": "text", "text": "x" }] }),
    ] {
        assert!(
            serde_json::from_value::<InferenceGenerateRequest>(invalid.clone()).is_err(),
            "expected invalid payload to fail closed: {invalid}"
        );
    }

    Ok(())
}

#[test]
fn multi_arch_runtime_targets_resolve_and_validate() -> TestResult {
    use std::collections::BTreeMap;

    assert!(is_valid_platform_target(&current_platform_target()));
    assert!(is_valid_platform_target("linux-x86_64"));
    assert!(is_valid_platform_target("macos-aarch64"));
    assert!(is_valid_platform_target("windows-x86_64"));
    assert!(!is_valid_platform_target("Linux-x86_64"));
    assert!(!is_valid_platform_target("linux"));
    assert!(!is_valid_platform_target("linux-x86_64-gnu"));
    assert!(!is_valid_platform_target("../linux-x86_64"));

    let mut manifest = sample_mcp_manifest();
    manifest.runtime.command = None;
    manifest.runtime.cli_command = None;
    manifest.runtime.targets = BTreeMap::from([
        (
            "linux-x86_64".to_owned(),
            ExtensionRuntimeTarget {
                command: Some("bin/linux-x86_64/oms-ext-mcp".to_owned()),
                args: Some(vec!["--linux".to_owned()]),
                cli_command: Some("bin/linux-x86_64/om-mcp".to_owned()),
            },
        ),
        (
            "macos-aarch64".to_owned(),
            ExtensionRuntimeTarget {
                command: None,
                args: None,
                cli_command: Some("bin/macos-aarch64/om-mcp".to_owned()),
            },
        ),
    ]);
    manifest.validate().map_err(std::io::Error::other)?;

    assert_eq!(
        manifest.runtime.resolve_server_command("linux-x86_64"),
        Ok(("bin/linux-x86_64/oms-ext-mcp", &["--linux".to_owned()][..]))
    );
    assert!(
        manifest
            .runtime
            .resolve_server_command("macos-aarch64")
            .is_err()
    );
    assert_eq!(
        manifest.runtime.resolve_cli_command("macos-aarch64"),
        Some("bin/macos-aarch64/om-mcp")
    );
    assert_eq!(manifest.runtime.resolve_cli_command("windows-x86_64"), None);
    assert_eq!(manifest.runtime.declared_bundle_paths().len(), 3);

    // Reject target entry with neither command nor cli_command.
    let mut bad = manifest.clone();
    bad.runtime.targets.insert(
        "windows-x86_64".to_owned(),
        ExtensionRuntimeTarget::default(),
    );
    assert!(bad.validate().is_err());

    // Reject invalid target key.
    let mut bad_key = manifest;
    bad_key.runtime.targets.insert(
        "BAD_KEY".to_owned(),
        ExtensionRuntimeTarget {
            command: Some("bin/x".to_owned()),
            args: None,
            cli_command: None,
        },
    );
    assert!(bad_key.validate().is_err());
    Ok(())
}

#[test]
fn oracle_control_contracts_redact_secrets_and_route_runtime_signals() -> TestResult {
    use std::collections::BTreeMap;

    use proto::identity::FieldPatch;
    use proto::oracle::{
        DraftProviderProbe, ProviderPutRequest, WireProtocol, is_valid_oracle_identifier,
    };
    use proto::permissions::{is_valid_extension_id, is_valid_secret_namespace};
    use proto::signal::{RuntimeChangeKind, Signal};

    // Host secret namespace `"oracle"` is allowed in FsSecretStore but reserved against extension IDs.
    assert!(is_valid_secret_namespace("oracle"));
    assert!(!is_valid_extension_id("oracle"));
    assert!(!is_valid_secret_namespace("../escape"));
    assert!(is_valid_oracle_identifier("openai"));
    assert!(is_valid_oracle_identifier("local.ollama-v2"));
    assert!(!is_valid_oracle_identifier("bad/name"));
    assert!(!is_valid_oracle_identifier("bad__name"));

    let put = ProviderPutRequest {
        id: "custom".to_owned(),
        protocol: WireProtocol::OpenAiChat,
        base_url: "https://api.example.com/v1".to_owned(),
        api_key: FieldPatch::Set("sk_live_top_secret".to_owned()),
        headers: None,
        secret_headers: Some(BTreeMap::from([(
            "X-Secret".to_owned(),
            FieldPatch::Set("hdr_top_secret".to_owned()),
        )])),
        models: None,
        enabled: Some(true),
    };
    let dbg_put = format!("{put:?}");
    assert!(!dbg_put.contains("sk_live_top_secret"));
    assert!(!dbg_put.contains("hdr_top_secret"));

    let draft = DraftProviderProbe {
        protocol: WireProtocol::Anthropic,
        base_url: "https://api.anthropic.com".to_owned(),
        api_key: FieldPatch::Set("sk_ant_secret".to_owned()),
        reuse_secrets_from_provider: None,
        headers: BTreeMap::new(),
        secret_headers: BTreeMap::from([("X-Auth".to_owned(), "tok_secret".to_owned())]),
    };
    let dbg_draft = format!("{draft:?}");
    assert!(!dbg_draft.contains("sk_ant_secret"));
    assert!(!dbg_draft.contains("tok_secret"));

    // RuntimeChanged matches Runtime topic / wildcard, but not bot-scoped or channel-scoped filters.
    let ev = Signal::RuntimeChanged {
        kind: RuntimeChangeKind::Oracle,
    };
    assert!(SignalFilter::all().matches(&ev));
    assert!(SignalFilter::topics([SignalTopic::Runtime]).matches(&ev));
    assert!(!SignalFilter::topics([SignalTopic::Bots]).matches(&ev));
    assert!(
        !SignalFilter::all()
            .with_bot_ids([proto::BotId::new("bot_1")?])
            .matches(&ev)
    );
    assert!(!SignalFilter::all().with_channel_prefix("cli:").matches(&ev));
    Ok(())
}

#[test]
fn hardening_reserved_control_namespace_filter_satisfiability_and_strict_serde() -> TestResult {
    // P0-1: "control" must be reserved across Control RPCs and Custom Signals.
    assert!(!is_valid_control_namespace("control"));
    assert!(!is_valid_control_call_pattern("control.list"));
    assert!(!is_valid_control_call_pattern("control.*"));
    assert!(!is_valid_signal_namespace("control"));
    assert!(!is_valid_signal_name("control.changed"));

    // P0-4 & P1-5: Contradictory / unsatisfiable / oversized SignalFilters are rejected.
    let bot_1 = proto::BotId::new("bot_1")?;
    let invalid_filters = [
        SignalFilter::custom(["demo.*"]).with_bot_ids([bot_1.clone()]),
        SignalFilter::custom(["demo.*"]).with_channel_prefix("feishu:"),
        SignalFilter::topics([SignalTopic::Custom]).with_channel_prefix("feishu:"),
        SignalFilter::topics([SignalTopic::Turns]).with_custom_patterns(["demo.*"]),
        SignalFilter::topics([SignalTopic::Skills]).with_bot_ids([bot_1.clone()]),
        SignalFilter::all()
            .with_channel_prefix("feishu:")
            .with_bot_ids([bot_1]),
        SignalFilter::all().with_channel_prefix("   "),
        SignalFilter::custom((0..=MAX_SIGNAL_FILTER_PATTERNS).map(|i| format!("demo.sig_{i}"))),
        SignalFilter::all().with_bot_ids(
            (0..=MAX_SIGNAL_FILTER_BOT_IDS)
                .map(|i| proto::BotId::new(format!("bot_{i}")))
                .collect::<Result<Vec<_>, _>>()?,
        ),
    ];
    for f in invalid_filters {
        assert!(
            f.validate().is_err(),
            "expected invalid filter rejected: {f:?}"
        );
    }
    assert!(SignalFilter::custom_all().validate().is_ok());

    // P1-9: Transcript-carrying topics (Events/Stream/all) require SyscallScope::TimelineRead.
    let mut sig_only = ExtensionPermissions::minimal(ExtensionId::new("watcher")?);
    sig_only.upcalls.insert(UpcallKind::Signal);
    assert!(
        SignalFilter::topics([SignalTopic::Bots, SignalTopic::Turns, SignalTopic::Custom])
            .authorize_for_extension(&sig_only)
            .is_ok()
    );
    assert!(
        SignalFilter::custom(["demo.*"])
            .authorize_for_extension(&sig_only)
            .is_ok()
    );
    for transcript_filter in [
        SignalFilter::all(),
        SignalFilter::topics([SignalTopic::Events]),
        SignalFilter::topics([SignalTopic::Stream]),
        SignalFilter::all().with_channel_prefix("feishu:"),
    ] {
        assert!(
            transcript_filter
                .authorize_for_extension(&sig_only)
                .is_err(),
            "transcript filter must require TimelineRead: {transcript_filter:?}"
        );
    }
    sig_only.syscalls.insert(SyscallScope::TimelineRead);
    assert!(
        SignalFilter::all()
            .authorize_for_extension(&sig_only)
            .is_ok()
    );

    // P1-8: control_provide does NOT implicitly grant self-call via allows_control_call.
    let mut self_ext = ExtensionPermissions::minimal(ExtensionId::new("worker")?);
    self_ext.upcalls.insert(UpcallKind::Control);
    self_ext.control_provide.insert("worker".to_owned());
    assert!(self_ext.allows_control_provide("worker"));
    assert!(!self_ext.allows_control_call("worker.ping"));

    // P2-5: ExtensionPermissions::validate enforces single-source ownership & consistency.
    assert!(self_ext.validate().is_ok());
    let mut foreign = ExtensionPermissions::minimal(ExtensionId::new("worker")?);
    foreign.upcalls.insert(UpcallKind::Control);
    foreign.control_provide.insert("other".to_owned());
    assert!(foreign.validate().is_err());

    // P2-3: Strict deny_unknown_fields catches typos on SignalFilter & SignalEmitRequest.
    assert!(serde_json::from_value::<SignalFilter>(json!({ "patterns": ["demo.*"] })).is_err());
    assert!(
        serde_json::from_value::<SignalEmitRequest>(json!({
            "name": "demo.ping",
            "payload": {},
            "parent_id": "sig_1"
        }))
        .is_err()
    );
    Ok(())
}

fn sample_image_config_schema() -> Result<proto::ExtensionConfigSchema, Box<dyn std::error::Error>>
{
    Ok(serde_json::from_value(json!({
        "schema_version": 1,
        "reload": "hot",
        "test_action": "$self.test_config",
        "fields": [
            {
                "key": "provider",
                "type": "enum",
                "title": "Provider",
                "options": ["openai", "fal", "comfyui"],
                "default": "fal",
                "required": true
            },
            {
                "key": "model",
                "type": "string",
                "suggestions": ["flux-2-pro", "gpt-image-1"],
                "suggestion_source": "oracle_models",
                "default": "flux-2-pro",
                "required": true
            },
            {
                "key": "api_key",
                "type": "string",
                "secret": true,
                "required": true,
                "visible_when": { "field": "provider", "in": ["openai", "fal"] }
            },
            {
                "key": "base_url",
                "type": "string",
                "required": true,
                "visible_when": { "field": "provider", "equals": "comfyui" }
            },
            {
                "key": "timeout_secs",
                "type": "integer",
                "min": 5,
                "max": 300,
                "default": 60
            },
            {
                "key": "guidance_scale",
                "type": "number",
                "min": 0.5,
                "max": 20.0,
                "default": 7.5
            },
            {
                "key": "watermark",
                "type": "boolean",
                "default": false
            },
            {
                "key": "tags",
                "type": "string_list",
                "max_items": 4,
                "default": ["draft"]
            }
        ]
    }))?)
}

#[test]
fn extension_config_schema_validates_and_evaluates_conditions() -> TestResult {
    use std::collections::BTreeMap;

    use proto::{
        ConfigCondition, ConfigFieldSpec, ConfigFieldType, ConfigReloadMode,
        ConfigSuggestionSource, is_valid_config_field_key,
    };

    assert!(is_valid_config_field_key("api_key"));
    assert!(is_valid_config_field_key("model2"));
    for bad in [
        "",
        "Api_Key",
        "bad__key",
        "_leading",
        "trailing_",
        "kebab-key",
    ] {
        assert!(!is_valid_config_field_key(bad), "key '{bad}'");
    }

    let schema = sample_image_config_schema()?;
    let ctrl_provide = BTreeSet::from(["$self".to_owned()]);
    let upcalls = BTreeSet::from([UpcallKind::Capability, UpcallKind::Control]);
    schema
        .validate(&ctrl_provide, &upcalls)
        .map_err(std::io::Error::other)?;
    assert_eq!(schema.reload, ConfigReloadMode::Hot);
    assert_eq!(
        schema.field("model").and_then(|f| f.suggestion_source),
        Some(ConfigSuggestionSource::OracleModels)
    );

    // Default provider = "fal" -> api_key visible & missing; base_url hidden & NOT missing.
    let eval_initial = schema.evaluate(&BTreeMap::new(), &BTreeSet::new());
    assert_eq!(eval_initial.missing_required, vec!["api_key"]);
    assert!(eval_initial.visible_fields.contains("api_key"));
    assert!(!eval_initial.visible_fields.contains("base_url"));
    assert_eq!(
        eval_initial.effective_values.get("model"),
        Some(&json!("flux-2-pro"))
    );

    // Switch to comfyui + set base_url + preserve hidden api_key & unknown legacy key.
    let stored = BTreeMap::from([
        ("provider".to_owned(), json!("comfyui")),
        ("base_url".to_owned(), json!("http://127.0.0.1:8188")),
        ("legacy_opt".to_owned(), json!("old")),
    ]);
    let set_secrets = BTreeSet::from(["api_key".to_owned()]);
    let eval_comfy = schema.evaluate(&stored, &set_secrets);
    assert_eq!(eval_comfy.missing_required, [] as [String; 0]);
    assert!(eval_comfy.visible_fields.contains("base_url"));
    assert!(!eval_comfy.visible_fields.contains("api_key"));
    assert_eq!(eval_comfy.unknown_stored_keys, vec!["legacy_opt"]);

    // Invalid schema invariants: secret default, chained 2-level condition, foreign test_action.
    let mut bad_secret_default = schema.clone();
    bad_secret_default.fields[2].default = Some(json!("hardcoded"));
    assert!(
        bad_secret_default
            .validate(&ctrl_provide, &upcalls)
            .is_err()
    );

    let mut bad_chain = schema.clone();
    bad_chain.fields.push(ConfigFieldSpec {
        key: "chained".to_owned(),
        field_type: ConfigFieldType::String,
        title: None,
        description: None,
        default: None,
        required: false,
        secret: false,
        deprecated: false,
        options: Vec::new(),
        suggestions: Vec::new(),
        suggestion_source: None,
        min: None,
        max: None,
        min_len: None,
        max_len: None,
        max_items: None,
        visible_when: Some(ConfigCondition {
            field: "base_url".to_owned(),
            equals: Some(json!("http://127.0.0.1:8188")),
            in_values: None,
        }),
    });
    assert!(bad_chain.validate(&ctrl_provide, &upcalls).is_err());
    assert!(
        schema
            .validate(&BTreeSet::from(["other".to_owned()]), &upcalls)
            .is_err()
    );
    assert!(
        schema
            .validate(&ctrl_provide, &BTreeSet::from([UpcallKind::Capability]))
            .is_err()
    );
    Ok(())
}

#[test]
fn extension_config_patch_and_cli_parse() -> TestResult {
    use std::collections::BTreeMap;

    use proto::ExtensionConfigPatchRequest;

    let schema = sample_image_config_schema()?;
    let ext_id = ExtensionId::new("image")?;
    let valid_patch_req = ExtensionConfigPatchRequest {
        id: ext_id.clone(),
        set: BTreeMap::from([
            ("model".to_owned(), json!("gpt-image-2")),
            ("api_key".to_owned(), json!("sk-top-secret-value")),
        ]),
        unset: BTreeSet::from(["legacy_opt".to_owned()]),
    };
    let debug_req = format!("{valid_patch_req:?}");
    assert!(!debug_req.contains("sk-top-secret-value"));
    assert!(debug_req.contains("api_key"));

    let existing_non_secret = BTreeSet::from(["legacy_opt".to_owned()]);
    let validated = schema
        .validate_patch(&valid_patch_req, &existing_non_secret, &BTreeSet::new())
        .map_err(std::io::Error::other)?;
    assert_eq!(
        validated.non_secret_set.get("model"),
        Some(&json!("gpt-image-2"))
    );
    assert_eq!(
        validated.secret_set.get("api_key").map(String::as_str),
        Some("sk-top-secret-value")
    );
    assert!(validated.non_secret_unset.contains("legacy_opt"));

    for bad_req in [
        ExtensionConfigPatchRequest {
            id: ext_id.clone(),
            set: BTreeMap::from([("api_key".to_owned(), json!(""))]),
            unset: BTreeSet::new(),
        },
        ExtensionConfigPatchRequest {
            id: ext_id.clone(),
            set: BTreeMap::from([("unknown_key".to_owned(), json!("x"))]),
            unset: BTreeSet::new(),
        },
        ExtensionConfigPatchRequest {
            id: ext_id.clone(),
            set: BTreeMap::from([("model".to_owned(), json!("x"))]),
            unset: BTreeSet::from(["model".to_owned()]),
        },
        ExtensionConfigPatchRequest {
            id: ext_id,
            set: BTreeMap::from([("timeout_secs".to_owned(), json!(999))]),
            unset: BTreeSet::new(),
        },
    ] {
        assert!(
            schema
                .validate_patch(&bad_req, &BTreeSet::new(), &BTreeSet::new())
                .is_err()
        );
    }

    assert_eq!(
        schema
            .field("timeout_secs")
            .ok_or("missing timeout_secs")?
            .parse_cli_value("120")
            .map_err(std::io::Error::other)?,
        json!(120)
    );
    assert_eq!(
        schema
            .field("watermark")
            .ok_or("missing watermark")?
            .parse_cli_value("yes")
            .map_err(std::io::Error::other)?,
        json!(true)
    );
    assert_eq!(
        schema
            .field("tags")
            .ok_or("missing tags")?
            .parse_cli_value("a, b, c")
            .map_err(std::io::Error::other)?,
        json!(["a", "b", "c"])
    );
    Ok(())
}

#[test]
fn extension_config_snapshot_typed_getters_and_redaction() {
    use std::collections::BTreeMap;

    use proto::ExtensionConfigSnapshot;

    let snap = ExtensionConfigSnapshot {
        extension_id: "image".to_owned(),
        schema_version: 1,
        revision: 3,
        values: BTreeMap::from([
            ("model".to_owned(), json!("flux-2-pro")),
            ("timeout_secs".to_owned(), json!(45)),
            ("watermark".to_owned(), json!(true)),
            ("tags".to_owned(), json!(["hd", "fast"])),
        ]),
        secrets: BTreeMap::from([("api_key".to_owned(), "sk-never-logged".to_owned())]),
    };
    let snap_dbg = format!("{snap:?}");
    assert!(!snap_dbg.contains("sk-never-logged"));
    assert!(snap_dbg.contains("api_key"));
    assert_eq!(snap.str("model"), Some("flux-2-pro"));
    assert_eq!(snap.i64("timeout_secs"), Some(45));
    assert_eq!(snap.bool("watermark"), Some(true));
    assert_eq!(snap.string_list("tags"), Some(vec!["hd", "fast"]));
    assert_eq!(snap.secret("api_key"), Some("sk-never-logged"));
}

#[test]
fn timeline_append_contracts_validate_tags_and_skip_default_standalone() -> TestResult {
    use proto::{EventAppendRequest, EventAppendRole};

    assert_eq!(SyscallScope::TimelineAppend.as_str(), "timeline_append");
    assert!(SyscallScope::ALL.contains(&SyscallScope::TimelineAppend));

    let append_req = EventAppendRequest {
        timeline: "channel:ext:voice".to_owned(),
        role: EventAppendRole::Assistant,
        parts: vec![Part::text("hello")],
        source_kind: Some("voice".to_owned()),
        source_id: None,
        interrupted: true,
        idempotency_key: Some("turn-1".to_owned()),
        reply_to: Some(12),
        meta: proto::Map::new(),
    };
    let append_json = serde_json::to_value(&append_req)?;
    assert_eq!(append_json["role"], "assistant");
    assert_eq!(append_json["interrupted"], true);
    assert_eq!(append_json["reply_to"], 12);
    assert!(
        serde_json::from_value::<EventAppendRequest>(json!({
            "timeline": "foreground",
            "role": "user",
            "parts": [{ "type": "text", "text": "hi" }],
            "unknown_field": true
        }))
        .is_err(),
        "deny_unknown_fields must reject unknown keys"
    );

    // Signal::EventAppended omits `standalone` when false and preserves it when true.
    let normal_ev = Signal::EventAppended {
        event: Event {
            id: 7,
            stream: EventStream::Foreground,
            source: None,
            kind: EventKind::User {
                parts: vec![Part::text("hi")],
            },
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
            created_at: 100,
        },
        standalone: false,
    };
    let normal_json = serde_json::to_value(&normal_ev)?;
    assert!(normal_json.get("standalone").is_none());
    assert_eq!(serde_json::from_value::<Signal>(normal_json)?, normal_ev);

    let standalone_ev = Signal::EventAppended {
        event: Event {
            id: 8,
            stream: EventStream::Foreground,
            source: None,
            kind: EventKind::User {
                parts: vec![Part::text("recorded")],
            },
            interrupted: false,
            idempotency_key: None,
            reply_to: None,
            created_at: 101,
        },
        standalone: true,
    };
    let standalone_json = serde_json::to_value(&standalone_ev)?;
    assert_eq!(standalone_json["standalone"], true);
    assert_eq!(
        serde_json::from_value::<Signal>(standalone_json)?,
        standalone_ev
    );
    Ok(())
}

#[test]
fn auth_revocation_signal_routes_on_fact_channel_and_authorizes_signal_only_extensions()
-> TestResult {
    use proto::{SignalChannel, TokenRevocationReason};

    // SignalTopic::Auth lives on Fact channel, carries no transcript, and needs only UpcallKind::Signal.
    assert_eq!(SignalTopic::Auth.channel(), SignalChannel::Fact);
    assert!(!SignalTopic::Auth.supports_bot_filter());
    let auth_filter = SignalFilter::topics([SignalTopic::Auth]);
    assert!(auth_filter.validate().is_ok());
    assert!(auth_filter.wants_facts());
    assert!(!auth_filter.wants_transcript_content());
    assert!(
        SignalFilter::topics([SignalTopic::Auth])
            .with_bot_ids([proto::BotId::new("bot_1")?])
            .validate()
            .is_err()
    );

    let mut realtime_perms = ExtensionPermissions::minimal(ExtensionId::new("realtime")?);
    realtime_perms.upcalls.insert(UpcallKind::Signal);
    assert!(auth_filter.authorize_for_extension(&realtime_perms).is_ok());

    let sig = Signal::TokenRevoked {
        token_id: "tok_abc".to_owned(),
        source_id: SourceId::new("dev:iphone")?,
        reason: TokenRevocationReason::Revoked,
        has_other_active_tokens: false,
    };
    assert_eq!(sig.topic(), SignalTopic::Auth);
    assert_eq!(sig.channel(), SignalChannel::Fact);
    assert_eq!(sig.bot_id(), None);
    assert!(auth_filter.matches(&sig));
    assert!(!SignalFilter::topics([SignalTopic::Runtime]).matches(&sig));
    let wire = serde_json::to_value(&sig)?;
    assert_eq!(wire["type"], "token_revoked");
    assert_eq!(wire["reason"], "revoked");

    Ok(())
}
