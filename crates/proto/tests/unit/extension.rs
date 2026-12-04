// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure contract round-trip tests for `proto::hook`, `proto::observe`, and `ExtensionPermissions`.

use proto::event::{Event, EventKind, EventStream, Part, Priority, Source};
use proto::hook::{
    AfterCapabilityOutput, AfterCapabilityPayload, BeforeCapabilityPayload,
    BeforeCapabilityVerdict, BeforeInferOutput, BeforeInferPayload, BeforeInputPayload,
    BeforeInputVerdict, HookActor, HookFailurePolicy, HookInput, HookMeta, HookOutput, HookPoint,
    is_valid_hook_id,
};
use proto::identity::is_valid_extension_id;
use proto::observe::{ObserveEvent, ObserveFilter, ObserveTopic};
use proto::wire::StreamFrame;
use proto::{ExtensionPermissions, Map, SourceId, SyscallAccess, UpcallAccess};
use serde_json::json;

use crate::TestResult;

#[test]
fn hook_contracts_round_trip_and_validate_identifiers() -> TestResult {
    assert!(is_valid_hook_id("memory.recall_v1"));
    assert!(!is_valid_hook_id(""));
    assert!(!is_valid_hook_id("BadHook"));
    assert!(!is_valid_hook_id(&"a".repeat(65)));

    let meta = HookMeta::new("hitl_gate", HookPoint::BeforeCapability)
        .with_priority(-10)
        .with_timeout_ms(30_000)
        .with_on_error(HookFailurePolicy::FailClosed)
        .with_heartbeat(true);
    let rt: HookMeta = serde_json::from_str(&serde_json::to_string(&meta)?)?;
    assert_eq!(rt, meta);

    let pairs = vec![
        (
            HookInput::BeforeInput(BeforeInputPayload {
                source: Source::new(SourceId::new("cli:dev")?, "cli"),
                parts: vec![Part::text("hi")],
                priority: Priority::High,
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
                actor: HookActor::Foreground,
                model_id: "smart".to_owned(),
                trigger_parts: vec![Part::text("hi")],
                now_ms: 1_700_000_000_000,
                remaining_bytes: 16_384,
            }),
            HookOutput::BeforeInfer(BeforeInferOutput {
                inject_texts: vec!["remembered fact".to_owned()],
            }),
        ),
        (
            HookInput::BeforeCapability(BeforeCapabilityPayload {
                actor: HookActor::Foreground,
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
                actor: HookActor::Foreground,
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
        let in_rt: HookInput = serde_json::from_str(&serde_json::to_string(&input)?)?;
        let out_rt: HookOutput = serde_json::from_str(&serde_json::to_string(&output)?)?;
        assert_eq!(in_rt, input);
        assert_eq!(out_rt, output);
    }
    Ok(())
}

#[test]
fn observe_filter_and_extension_permissions_enforce_boundaries() -> TestResult {
    let feishu_ev = ObserveEvent::EventAppended {
        event: Event {
            id: 1,
            stream: EventStream::Channel(SourceId::new("feishu:oc_123")?),
            source: None,
            kind: EventKind::User {
                parts: vec![Part::text("ping")],
            },
            created_at: 100,
            interrupted: false,
        },
    };
    let cli_ev = ObserveEvent::EventAppended {
        event: Event {
            id: 2,
            stream: EventStream::Channel(SourceId::new("cli:mac")?),
            source: None,
            kind: EventKind::User {
                parts: vec![Part::text("ping")],
            },
            created_at: 101,
            interrupted: false,
        },
    };
    let stream_ev = ObserveEvent::Stream {
        turn_id: 1,
        frame: StreamFrame::Text {
            text: "hi".to_owned(),
        },
    };

    let feishu_only = ObserveFilter::topics([ObserveTopic::Events]).with_channel_prefix("feishu:");
    assert!(feishu_only.matches(&feishu_ev));
    assert!(!feishu_only.matches(&cli_ev));
    assert!(!feishu_only.matches(&stream_ev));

    let ev_rt: ObserveEvent = serde_json::from_str(&serde_json::to_string(&feishu_ev)?)?;
    assert_eq!(ev_rt, feishu_ev);

    assert!(is_valid_extension_id("mcp"));
    assert!(is_valid_extension_id("memory_v2-beta"));
    assert!(!is_valid_extension_id(""));
    assert!(!is_valid_extension_id("BadExt"));

    let mut perms = ExtensionPermissions::minimal("memory");
    perms.upcalls = UpcallAccess {
        hook: true,
        observe: true,
        ..UpcallAccess::NONE
    };
    perms.syscalls = SyscallAccess {
        storage: true,
        inference: true,
        ..SyscallAccess::NONE
    };
    perms.hook_points = vec![HookPoint::BeforeInfer];
    perms.control_namespaces = vec!["memory".to_owned()];

    assert_eq!(perms.key_prefix(), "ext:memory:");
    assert!(perms.allows_hook_point(HookPoint::BeforeInfer));
    assert!(!perms.allows_hook_point(HookPoint::BeforeCapability));
    assert!(!perms.allows_control_namespace("memory"));

    let perms_rt: ExtensionPermissions = serde_json::from_str(&serde_json::to_string(&perms)?)?;
    assert_eq!(perms_rt, perms);
    Ok(())
}

fn sample_mcp_manifest() -> proto::extension::ExtensionManifest {
    use proto::extension::{
        EXTENSION_MANIFEST_SCHEMA_VERSION, ExtensionManifest, ExtensionMetaSection,
        ExtensionPermissionsSection, ExtensionRuntimeSection, ExtensionUpcallsSection,
    };

    ExtensionManifest {
        schema_version: EXTENSION_MANIFEST_SCHEMA_VERSION,
        extension: ExtensionMetaSection {
            id: "mcp".to_owned(),
            version: "0.1.0".to_owned(),
            name: Some("MCP Adapter".to_owned()),
            description: Some("Hot-pluggable MCP bridge".to_owned()),
            protocol: proto::wire::EXTENSION_PROTOCOL_VERSION.to_owned(),
        },
        runtime: ExtensionRuntimeSection {
            command: "bin/oms-ext-mcp".to_owned(),
            args: vec!["--stdio".to_owned()],
            cli_command: Some("bin/om-mcp".to_owned()),
            pass_env: vec!["CUSTOM_CA_BUNDLE".to_owned()],
        },
        permissions: ExtensionPermissionsSection {
            upcalls: ExtensionUpcallsSection {
                capability: true,
                hook: false,
                observe: false,
                control: true,
                hook_points: Vec::new(),
                control_namespaces: vec!["mcp".to_owned()],
            },
            syscalls: SyscallAccess {
                storage: true,
                secrets: true,
                ..SyscallAccess::NONE
            },
        },
    }
}

#[test]
fn extension_manifest_validates_strict_boundaries_and_maps_permissions() -> TestResult {
    let valid = sample_mcp_manifest();
    valid.validate().map_err(std::io::Error::other)?;
    let mapped = valid.to_permissions();
    assert_eq!(mapped.extension_id, "mcp");
    assert!(mapped.upcalls.capability);
    assert!(mapped.upcalls.control);
    assert!(!mapped.upcalls.hook);
    assert!(mapped.syscalls.storage);
    assert!(mapped.syscalls.secrets);
    assert!(!mapped.syscalls.inference);
    assert_eq!(mapped.control_namespaces, vec!["mcp".to_owned()]);

    let mut bad = valid.clone();
    bad.schema_version = 99;
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.extension.id = "Bad_ID".to_owned();
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.runtime.command = "../escape".to_owned();
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.runtime.cli_command = Some("/usr/bin/sh".to_owned());
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.runtime.pass_env = vec!["OMACHINE_TOKEN".to_owned()];
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.permissions.upcalls.hook = true;
    assert!(bad.validate().is_err());

    let mut bad = valid.clone();
    bad.permissions.upcalls.hook = false;
    bad.permissions.upcalls.hook_points = vec![HookPoint::BeforeInfer];
    assert!(bad.validate().is_err());

    for reserved in ["ext", "secret", "status", "capability"] {
        let mut bad = valid.clone();
        bad.permissions.upcalls.control_namespaces = vec![reserved.to_owned()];
        assert!(bad.validate().is_err(), "expected '{reserved}' rejected");
    }
    Ok(())
}

#[test]
fn extension_runtime_dtos_round_trip() -> TestResult {
    use proto::extension::{
        ExtensionDetail, ExtensionInstallResult, ExtensionRemoveResult, ExtensionRuntimeState,
        ExtensionSummary,
    };

    let valid = sample_mcp_manifest();
    let summary = ExtensionSummary {
        id: "mcp".to_owned(),
        version: "0.1.0".to_owned(),
        name: Some("MCP Adapter".to_owned()),
        enabled: true,
        state: ExtensionRuntimeState::Running,
        connected: true,
        pid: Some(4242),
        epoch: Some(1),
        restarts: 0,
        permissions: valid.to_permissions(),
        last_error: None,
    };
    let detail = ExtensionDetail {
        summary: summary.clone(),
        manifest: valid,
        installed_at_ms: 1_700_000_000_000,
        stderr_tail: vec!["ready".to_owned()],
    };
    let install_res = ExtensionInstallResult {
        extension: summary,
        replaced: false,
    };
    let remove_res = ExtensionRemoveResult {
        id: "mcp".to_owned(),
        removed: true,
        wiped_state_keys: 2,
        wiped_slots: 1,
        wiped_secrets: 3,
    };

    let detail_rt: ExtensionDetail = serde_json::from_str(&serde_json::to_string(&detail)?)?;
    assert_eq!(detail_rt, detail);
    let inst_rt: ExtensionInstallResult =
        serde_json::from_str(&serde_json::to_string(&install_res)?)?;
    assert_eq!(inst_rt, install_res);
    let rem_rt: ExtensionRemoveResult = serde_json::from_str(&serde_json::to_string(&remove_res)?)?;
    assert_eq!(rem_rt, remove_res);
    Ok(())
}
