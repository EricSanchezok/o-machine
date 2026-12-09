// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `extension.toml` manifest validation, `RealtimeRuntimeConfig` resolution &
//! redaction, `env::load_fallback_config_from`, and `realtime.test_config` clock-skew warnings.

use std::collections::BTreeMap;

use om_ext_realtime::env::{
    OMACHINE_REALTIME_API_KEY, OMACHINE_REALTIME_API_SECRET, OMACHINE_REALTIME_API_URL,
    OMACHINE_REALTIME_FLOOR_LEASE_SECS, OMACHINE_REALTIME_SERVER_URL,
    OMACHINE_REALTIME_TOKEN_TTL_SECS, load_fallback_config_from,
};
use om_ext_realtime::{
    CONFIG_KEY_API_KEY, CONFIG_KEY_API_SECRET, CONFIG_KEY_SERVER_URL, CONFIG_KEY_TOKEN_TTL_SECS,
    CONTROL_TEST_CONFIG, RealtimeConfigTestReport, RealtimeDataChannelHints, RealtimeFloorLease,
    RealtimeFloorState, RealtimeJoinOffer, RealtimeJoinRole, RealtimeProviderKind,
    RealtimeRuntimeConfig, RealtimeSessionKind, control_service_spec, default_permissions_for_role,
    signal_specs,
};
use proto::{
    Actor, ExtensionConfigSnapshot, ExtensionManifest, SourceId, SyscallScope, UpcallKind,
};
use sdk::CancelToken;
use serde_json::json;

use crate::{TestResult, UnitHarness};

#[test]
fn extension_manifest_declares_least_privilege_realtime_contract() -> TestResult {
    let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
    manifest.validate()?;

    let ext_id = manifest.default_extension_id()?;
    assert_eq!(manifest.extension.package.as_str(), "omachine/realtime");
    assert_eq!(ext_id.as_str(), "realtime");
    let perms = manifest.bind_permissions(&ext_id)?;
    assert!(perms.allows_upcall(UpcallKind::Control));
    assert!(perms.allows_upcall(UpcallKind::Signal));
    assert!(!perms.allows_upcall(UpcallKind::Capability));
    assert!(!perms.allows_upcall(UpcallKind::Hook));
    assert!(!perms.allows_upcall(UpcallKind::Skill));
    assert!(!perms.allows_signal_transcript());
    assert!(perms.allows_syscall(SyscallScope::Storage));
    assert!(!perms.allows_syscall(SyscallScope::TimelineRead));
    assert!(!perms.allows_syscall(SyscallScope::Inference));

    let secret_field = manifest
        .config
        .fields
        .iter()
        .find(|f| f.key == CONFIG_KEY_API_SECRET)
        .ok_or("api_secret field missing")?;
    assert!(secret_field.secret);
    assert!(secret_field.required);
    Ok(())
}

#[test]
fn runtime_config_debug_and_join_offer_debug_redact_secrets() {
    let cfg = crate::configured_runtime_config("wss://rtc.example.com", "API_LIVE_KEY");
    let dbg_cfg = format!("{cfg:?}");
    assert!(!dbg_cfg.contains("API_LIVE_KEY"));
    assert!(!dbg_cfg.contains("super_secret_test_key"));
    assert!(dbg_cfg.contains("[REDACTED]"));
    assert_eq!(
        cfg.effective_api_url().as_deref(),
        Some("https://rtc.example.com")
    );

    let offer = RealtimeJoinOffer {
        transport: RealtimeProviderKind::Livekit,
        url: "wss://rtc.example.com".to_owned(),
        room: "om-rt_123".to_owned(),
        session_id: "rt_123".to_owned(),
        kind: RealtimeSessionKind::Custom,
        title: Some("Demo".to_owned()),
        resource_key: None,
        participant_identity: "cli:op#abcd1234".to_owned(),
        token: "eyJhbGciOiJIUzI1NiJ9.TOP_SECRET_PAYLOAD.SIGNATURE".to_owned(),
        expires_at_ms: 1_760_000_120_000,
        role: RealtimeJoinRole::Participant,
        permissions: default_permissions_for_role(RealtimeJoinRole::Participant, Vec::new(), false),
        attributes: BTreeMap::new(),
        floor: RealtimeFloorLease {
            state: RealtimeFloorState::Released,
            lease_epoch: 1,
            default_state: RealtimeFloorState::Released,
            holder_source_id: None,
            holder_participant_identity: None,
            expires_at_ms: None,
            updated_at_ms: 1_760_000_000_000,
        },
        data_channels: RealtimeDataChannelHints::default(),
    };
    let dbg_offer = format!("{offer:?}");
    assert!(!dbg_offer.contains("TOP_SECRET_PAYLOAD"));
    assert!(dbg_offer.contains("[REDACTED]"));
}

#[test]
fn runtime_config_resolve_prefers_host_snapshot_and_clamps_bounds() {
    let fallback = crate::configured_runtime_config("wss://fallback.example.com", "FALLBACK_KEY");
    let mut values = BTreeMap::new();
    values.insert(
        CONFIG_KEY_SERVER_URL.to_owned(),
        json!("wss://managed.example.com/"),
    );
    values.insert(CONFIG_KEY_API_KEY.to_owned(), json!("MANAGED_KEY"));
    values.insert(CONFIG_KEY_TOKEN_TTL_SECS.to_owned(), json!(9_999));

    let mut secrets = BTreeMap::new();
    secrets.insert(
        CONFIG_KEY_API_SECRET.to_owned(),
        "managed_vault_secret_1234567890".to_owned(),
    );

    let snap = ExtensionConfigSnapshot {
        extension_id: "realtime".to_owned(),
        schema_version: 1,
        revision: 7,
        values,
        secrets,
    };

    let resolved = RealtimeRuntimeConfig::resolve(&snap, &fallback);
    assert_eq!(
        resolved.server_url.as_deref(),
        Some("wss://managed.example.com")
    );
    assert_eq!(resolved.api_key.as_deref(), Some("MANAGED_KEY"));
    assert_eq!(resolved.token_ttl_secs, 600);
    assert_ne!(
        resolved.cluster_fingerprint(),
        fallback.cluster_fingerprint()
    );
}

#[test]
fn env_fallback_parser_validates_urls_and_bounds() -> TestResult {
    let mut env = BTreeMap::new();
    env.insert(
        OMACHINE_REALTIME_SERVER_URL,
        "ws://127.0.0.1:7880/".to_owned(),
    );
    env.insert(
        OMACHINE_REALTIME_API_URL,
        "http://127.0.0.1:7880/".to_owned(),
    );
    env.insert(OMACHINE_REALTIME_API_KEY, "devkey".to_owned());
    env.insert(OMACHINE_REALTIME_API_SECRET, "secret".to_owned());
    env.insert(OMACHINE_REALTIME_TOKEN_TTL_SECS, "180".to_owned());
    env.insert(OMACHINE_REALTIME_FLOOR_LEASE_SECS, "90".to_owned());

    let parsed = load_fallback_config_from(|k| env.get(k).cloned())?;
    assert_eq!(parsed.server_url.as_deref(), Some("ws://127.0.0.1:7880"));
    assert_eq!(
        parsed.effective_api_url().as_deref(),
        Some("http://127.0.0.1:7880")
    );
    assert_eq!(parsed.token_ttl_secs, 180);
    assert_eq!(parsed.default_floor_lease_secs, 90);

    env.insert(
        OMACHINE_REALTIME_SERVER_URL,
        "https://wrong.scheme".to_owned(),
    );
    let Err(err) = load_fallback_config_from(|k| env.get(k).cloned()) else {
        return Err("https scheme for server_url must fail".into());
    };
    assert_eq!(err.code(), "invalid_argument");
    Ok(())
}

#[tokio::test]
async fn test_config_flags_clock_skew_above_5000ms() -> TestResult {
    let h = UnitHarness::new();
    *h.provider
        .clock_skew_ms
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(8_500);

    let actor = Actor::Control {
        source_id: SourceId::new("cli:op")?,
    };
    let raw = h
        .manager
        .handle_control(CONTROL_TEST_CONFIG, json!({}), &actor, &CancelToken::new())
        .await?;
    let report: RealtimeConfigTestReport = serde_json::from_value(raw)?;
    assert!(report.ok);
    assert_eq!(report.clock_skew_ms, Some(8_500));
    assert!(report.clock_skew_warning);
    assert!(report.message.contains("WARNING"));
    Ok(())
}

#[test]
fn reflection_schemas_for_all_19_actions_and_5_signals_are_complete() -> TestResult {
    let svc = control_service_spec();
    assert_eq!(svc.namespace, "realtime");
    assert_eq!(
        svc.interface,
        Some(proto::InterfaceContract::parse("realtime@1.0")?)
    );
    assert_eq!(svc.actions.len(), 19);

    for action in &svc.actions {
        assert!(
            !action.description.trim().is_empty(),
            "action '{}' missing description",
            action.name
        );
        let schema = action
            .input_schema
            .as_ref()
            .ok_or_else(|| format!("action '{}' missing input_schema", action.name))?;
        assert_eq!(schema["type"], "object");
        assert_eq!(
            schema["additionalProperties"], false,
            "action '{}' root schema must set additionalProperties=false",
            action.name
        );
        let props = schema["properties"]
            .as_object()
            .ok_or_else(|| format!("action '{}' missing properties object", action.name))?;
        for (prop_name, prop_schema) in props {
            assert!(
                prop_schema
                    .get("description")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty()),
                "action '{}' property '{prop_name}' missing description",
                action.name
            );
        }
    }

    let signals = signal_specs();
    assert_eq!(signals.len(), 5);
    for sig in &signals {
        let schema = sig
            .payload_schema
            .as_ref()
            .ok_or_else(|| format!("signal '{}' missing payload_schema", sig.name))?;
        assert_eq!(schema["type"], "object");
        let props = schema["properties"]
            .as_object()
            .ok_or_else(|| format!("signal '{}' missing properties object", sig.name))?;
        assert!(
            !props.is_empty(),
            "signal '{}' has empty properties",
            sig.name
        );
        for (prop_name, prop_schema) in props {
            assert!(
                prop_schema
                    .get("description")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty()),
                "signal '{}' property '{prop_name}' missing description",
                sig.name
            );
        }
    }
    Ok(())
}
