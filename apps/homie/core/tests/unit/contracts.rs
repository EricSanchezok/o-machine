// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;

use o_machine_homie_core::contract::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, AvatarInteraction, BlobPresignOutput, BlobUploadItem,
    BlobUploadStage, BotMountedScope, BotProcessItem, ChatDeliveryState, DirectConnectInput,
    ExtensionConfigPatchInput, OAuthLoopbackCallback, OracleEffortOverridePatch,
    OracleModelOverridePatch, OracleProbeInput, OracleProviderPutInput, OracleReasoningEffort,
    OracleWireProtocol, PairMachineInput,
};
use serde_json::json;

use crate::TestResult;

#[test]
fn ipc_command_and_event_names_are_unique_and_prefixed() {
    assert!(!ALL_IPC_COMMANDS.is_empty());
    assert!(!ALL_IPC_EVENTS.is_empty());

    let mut cmd_names = BTreeSet::new();
    for (key, name) in ALL_IPC_COMMANDS {
        assert!(
            name.starts_with("homie_"),
            "command {key} ({name}) must start with 'homie_'"
        );
        assert!(
            cmd_names.insert(*name),
            "duplicate IPC command name '{name}'"
        );
    }

    let mut event_names = BTreeSet::new();
    for (key, name) in ALL_IPC_EVENTS {
        assert!(
            name.starts_with("homie://"),
            "event {key} ({name}) must start with 'homie://'"
        );
        // Tauri v2 `EventName` strictly rejects any character outside `[A-Za-z0-9:/_-]` (notably `.`).
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/' | ':' | '_')),
            "event {key} ({name}) contains a character rejected by Tauri v2 EventName"
        );
        assert!(
            event_names.insert(*name),
            "duplicate IPC event name '{name}'"
        );
    }
}

#[test]
fn secret_bearing_inputs_redact_credentials_in_debug() {
    let pair = PairMachineInput {
        pairing_uri: "om://p/top-secret-ticket-123".to_owned(),
        machine_name: Some("home-mac".to_owned()),
        label: Some("云端主脑".to_owned()),
        device_label: Some("Homie Mac".to_owned()),
        allow_insecure_http: false,
    };
    let pair_dbg = format!("{pair:?}");
    assert!(!pair_dbg.contains("top-secret-ticket-123"));
    assert!(pair_dbg.contains("[REDACTED]"));

    let direct = DirectConnectInput {
        endpoint: "https://machine.example.com".to_owned(),
        token: "om1_super_secret_bearer_token".to_owned(),
        machine_name: Some("prod".to_owned()),
        label: None,
        allow_insecure_http: false,
    };
    let direct_dbg = format!("{direct:?}");
    assert!(!direct_dbg.contains("om1_super_secret_bearer_token"));
    assert!(direct_dbg.contains("[REDACTED]"));

    let provider_put = OracleProviderPutInput {
        id: "openai".to_owned(),
        protocol: OracleWireProtocol::OpenAiResponses,
        base_url: "https://api.openai.com/v1".to_owned(),
        api_key: Some("sk-proj-super-secret-999".to_owned()),
        clear_api_key: false,
        enabled: Some(true),
    };
    let provider_dbg = format!("{provider_put:?}");
    assert!(!provider_dbg.contains("sk-proj-super-secret-999"));
    assert!(provider_dbg.contains("[REDACTED]"));

    let probe = OracleProbeInput {
        model: "gpt-5".to_owned(),
        draft_protocol: Some(OracleWireProtocol::OpenAiResponses),
        draft_base_url: Some("https://api.openai.com/v1".to_owned()),
        draft_api_key: Some("sk-draft-secret-777".to_owned()),
        reuse_secrets_from_provider: None,
    };
    let probe_dbg = format!("{probe:?}");
    assert!(!probe_dbg.contains("sk-draft-secret-777"));
    assert!(probe_dbg.contains("[REDACTED]"));

    let ext_cfg_patch = ExtensionConfigPatchInput {
        id: "mcp".to_owned(),
        set_json: r#"{"api_key":"sk-ext-secret-456"}"#.to_owned(),
        unset: vec!["old_secret".to_owned()],
    };
    let ext_cfg_dbg = format!("{ext_cfg_patch:?}");
    assert!(!ext_cfg_dbg.contains("sk-ext-secret-456"));
    assert!(ext_cfg_dbg.contains("[REDACTED]"));
    assert!(ext_cfg_dbg.contains("mcp"));

    let oauth_cb = OAuthLoopbackCallback {
        callback_url: "http://127.0.0.1:43123/callback?code=pkce_secret_code&state=st_1".to_owned(),
    };
    let oauth_cb_dbg = format!("{oauth_cb:?}");
    assert!(!oauth_cb_dbg.contains("pkce_secret_code"));
    assert!(oauth_cb_dbg.contains("[REDACTED]"));

    let blob_presign = BlobPresignOutput {
        blob_id: "b_1".to_owned(),
        presigned_url: "https://host/v1/blobs/b_1?ticket=secret_ticket_xyz".to_owned(),
        expires_at_ms: 1_700_000_000_000,
    };
    let blob_presign_dbg = format!("{blob_presign:?}");
    assert!(!blob_presign_dbg.contains("secret_ticket_xyz"));
    assert!(blob_presign_dbg.contains("[REDACTED]"));

    let blob_upload = BlobUploadItem {
        upload_id: "u_1".to_owned(),
        local_path: "/tmp/file.png".to_owned(),
        name: "file.png".to_owned(),
        mime: "image/png".to_owned(),
        is_image: true,
        original_bytes: 1024,
        uploaded_bytes: Some(512),
        stage: BlobUploadStage::Ready,
        progress: 1.0,
        blob_id: Some("b_1".to_owned()),
        presigned_url: Some("https://host/v1/blobs/b_1?ticket=upload_ticket_secret".to_owned()),
        error: None,
    };
    let blob_upload_dbg = format!("{blob_upload:?}");
    assert!(!blob_upload_dbg.contains("upload_ticket_secret"));
    assert!(blob_upload_dbg.contains("[REDACTED]"));
}

#[test]
fn tagged_enum_contracts_preserve_wire_tags() -> TestResult {
    assert_eq!(
        serde_json::to_value(AvatarInteraction::Typing { active: true })?,
        json!({ "kind": "typing", "active": true })
    );
    assert_eq!(
        serde_json::to_value(ChatDeliveryState::Processing { turn_id: 14 })?,
        json!({ "state": "processing", "turnId": 14 })
    );
    assert_eq!(
        serde_json::to_value(BotProcessItem::Reasoning {
            id: "r-1".to_owned(),
            text: "checking".to_owned(),
            duration_ms: Some(12),
        })?,
        json!({ "type": "reasoning", "id": "r-1", "text": "checking", "durationMs": 12 })
    );
    assert_eq!(
        serde_json::to_value(BotMountedScope::AllExcept {
            denied_groups: vec!["ext_ws".to_owned()],
        })?,
        json!({ "kind": "all_except", "deniedGroups": ["ext_ws"] })
    );
    assert_eq!(
        serde_json::to_value(OracleModelOverridePatch::Set("openai/gpt-5".to_owned()))?,
        json!({ "action": "set", "value": "openai/gpt-5" })
    );
    assert_eq!(
        serde_json::to_value(OracleEffortOverridePatch::Set(
            OracleReasoningEffort::Medium
        ))?,
        json!({ "action": "set", "value": "medium" })
    );
    Ok(())
}
