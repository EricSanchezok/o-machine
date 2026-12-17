// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;

use o_machine_homie_core::contract::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, AvatarIntent, AvatarInteraction, BlobDownloadInput,
    BlobDownloadOutput, BlobOpenNativeInput, BlobOpenNativeOutput, BlobPresignInput,
    BlobPresignOutput, BlobReadTextInput, BlobReadTextOutput, BlobStageUploadsInput,
    BlobUploadItem, BlobUploadStage, BotCapabilityGroupItem, BotDetail, BotMountedScope,
    BotPatchInput, BotProcessBlock, BotProcessItem, BotProjectRef, BotQueryInput, BotQueryPage,
    BotRunState, BotSpawnInput, BotTalkInput, BotThreadMessage, BotThreadSnapshot, BotToolCall,
    BotToolStatus, BotUsageSummary, BotsSnapshot, ChatActivity, ChatDeliveryState, ChatMessageRole,
    ChatPart, ChatPresenceKind, ChatSnapshot, ClientErrorReportInput, DirectConnectInput,
    ExtensionConfigPatchInput, ExtensionsSnapshot, LocalWorkspaceState, MachineSnapshot,
    MessageOrigin, MessageOriginKind, OAuthLoopbackCallback, OAuthLoopbackStart,
    OracleAvailableModel, OracleDefaultsPatchInput, OracleEffortOverridePatch, OracleModelDefaults,
    OracleModelOverridePatch, OracleProbeInput, OracleProviderPutInput, OracleReasoningEffort,
    OracleSnapshot, OracleWireProtocol, PairMachineInput, PanelWindowState, PetBubblePlacement,
    PetDockSide, PetDragFeedback, PetOverlayAlign, PetOverlayState, PetSatelliteKind, PetTrayMode,
    PetTrayPlacement, RenameMachineInput, SettingsSnapshot, TelemetryOverview,
};

use crate::TestResult;

#[test]
fn ipc_command_and_event_names_are_unique_and_prefixed() {
    assert_eq!(ALL_IPC_COMMANDS.len(), 83);
    assert_eq!(ALL_IPC_EVENTS.len(), 15);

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
fn default_snapshots_round_trip_json() -> TestResult {
    let machine: MachineSnapshot =
        serde_json::from_str(&serde_json::to_string(&MachineSnapshot::default())?)?;
    assert_eq!(machine, MachineSnapshot::default());

    let rename = RenameMachineInput {
        name: "prod".to_owned(),
        label: Some("工作室主机".to_owned()),
    };
    let rename_rt: RenameMachineInput = serde_json::from_str(&serde_json::to_string(&rename)?)?;
    assert_eq!(rename_rt, rename);

    let avatar: AvatarIntent =
        serde_json::from_str(&serde_json::to_string(&AvatarIntent::default())?)?;
    assert_eq!(avatar, AvatarIntent::default());

    let chat: ChatSnapshot =
        serde_json::from_str(&serde_json::to_string(&ChatSnapshot::default())?)?;
    assert_eq!(chat, ChatSnapshot::default());

    let activity = ChatActivity {
        active_count: 2,
        kind: ChatPresenceKind::Working,
        last_error: None,
    };
    let decoded_activity: ChatActivity = serde_json::from_str(&serde_json::to_string(&activity)?)?;
    assert_eq!(decoded_activity, activity);

    let delivery = ChatDeliveryState::Processing { turn_id: 14 };
    let decoded_delivery: ChatDeliveryState =
        serde_json::from_str(&serde_json::to_string(&delivery)?)?;
    assert_eq!(decoded_delivery, delivery);

    let bots: BotsSnapshot =
        serde_json::from_str(&serde_json::to_string(&BotsSnapshot::default())?)?;
    assert_eq!(bots, BotsSnapshot::default());

    let exts: ExtensionsSnapshot =
        serde_json::from_str(&serde_json::to_string(&ExtensionsSnapshot::default())?)?;
    assert_eq!(exts, ExtensionsSnapshot::default());

    let workspace: LocalWorkspaceState =
        serde_json::from_str(&serde_json::to_string(&LocalWorkspaceState::default())?)?;
    assert_eq!(workspace, LocalWorkspaceState::default());

    let settings: SettingsSnapshot =
        serde_json::from_str(&serde_json::to_string(&SettingsSnapshot::default())?)?;
    assert_eq!(settings, SettingsSnapshot::default());

    let interaction = AvatarInteraction::Typing { active: true };
    let decoded: AvatarInteraction = serde_json::from_str(&serde_json::to_string(&interaction)?)?;
    assert_eq!(decoded, interaction);

    let drag_feedback = PetDragFeedback {
        lifting: true,
        tilt_deg: -6.5,
        near_edge: PetDockSide::Right,
    };
    let decoded_drag: PetDragFeedback =
        serde_json::from_str(&serde_json::to_string(&drag_feedback)?)?;
    assert_eq!(decoded_drag, drag_feedback);

    let panel_state = PanelWindowState { open: true };
    let decoded_panel: PanelWindowState =
        serde_json::from_str(&serde_json::to_string(&panel_state)?)?;
    assert_eq!(decoded_panel, panel_state);

    let overlay = PetOverlayState {
        tray: PetTrayMode::Actions,
        tray_placement: PetTrayPlacement::Above,
        bubble_placement: PetBubblePlacement::Left,
        bubble_folded: true,
        bubble_visible: true,
        staged_upload_ids: vec!["upl_1".to_owned()],
        tray_anchor_x_pt: 242,
        bubble_anchor_x_pt: 278,
        bubble_anchor_y_pt: 76,
        tray_align: PetOverlayAlign::Right,
        bubble_align: PetOverlayAlign::Right,
    };
    let decoded_overlay: PetOverlayState = serde_json::from_str(&serde_json::to_string(&overlay)?)?;
    assert_eq!(decoded_overlay, overlay);

    let sat_kind: PetSatelliteKind =
        serde_json::from_str(&serde_json::to_string(&PetSatelliteKind::Bubble)?)?;
    assert_eq!(sat_kind, PetSatelliteKind::Bubble);

    let telemetry: TelemetryOverview =
        serde_json::from_str(&serde_json::to_string(&TelemetryOverview::default())?)?;
    assert_eq!(telemetry, TelemetryOverview::default());

    let oracle: OracleSnapshot =
        serde_json::from_str(&serde_json::to_string(&OracleSnapshot::default())?)?;
    assert_eq!(oracle, OracleSnapshot::default());
    Ok(())
}

#[test]
fn bot_process_and_thread_contracts_round_trip_json() -> TestResult {
    let process_block = BotProcessBlock {
        turn_id: Some(7),
        items: vec![
            BotProcessItem::Reasoning {
                id: "r-1-0".to_owned(),
                text: "checking repo".to_owned(),
                duration_ms: Some(420),
            },
            BotProcessItem::ToolCall {
                call: BotToolCall {
                    call_id: "c1".to_owned(),
                    name: "workspace_exec".to_owned(),
                    args_summary: "git status".to_owned(),
                    args_json: r#"{"command":"git status"}"#.to_owned(),
                    status: BotToolStatus::Staged,
                    output_summary: Some("clean".to_owned()),
                    output_text: Some("clean".to_owned()),
                    duration_ms: Some(12),
                },
            },
        ],
        started_at_ms: Some(1_000),
        duration_ms: Some(450),
        active_capability: None,
        last_error: None,
    };
    let decoded_block: BotProcessBlock =
        serde_json::from_str(&serde_json::to_string(&process_block)?)?;
    assert_eq!(decoded_block, process_block);

    let project = BotProjectRef {
        node: "ws-homie-mac".to_owned(),
        workspace_id: "o-machine".to_owned(),
    };
    let decoded_project: BotProjectRef = serde_json::from_str(&serde_json::to_string(&project)?)?;
    assert_eq!(decoded_project, project);

    let thread = BotThreadSnapshot {
        detail: BotDetail {
            id: "bot_1".to_owned(),
            owner: None,
            name: "排查上传问题".to_owned(),
            role: "检查中文文件名编码".to_owned(),
            instructions: None,
            model: Some("deepseek/deepseek-v4-pro".to_owned()),
            reasoning_effort: Some(OracleReasoningEffort::Medium),
            project: Some(project.clone()),
            mounted_scope: BotMountedScope::AllowList {
                groups: vec!["ext_ws-homie-mac_ws".to_owned()],
            },
            status: BotRunState::Idle,
            status_note: Some("已修复".to_owned()),
            total_usage: BotUsageSummary {
                calls: 2,
                input_tokens: 1_200,
                cached_read_tokens: 400,
                output_tokens: 320,
                reasoning_tokens: 150,
                cost_usd: 0.01,
            },
            created_at_ms: 100,
            updated_at_ms: 200,
        },
        messages: vec![BotThreadMessage {
            id: "ev-1".to_owned(),
            event_id: Some(1),
            role: ChatMessageRole::User,
            origin: Some(MessageOrigin {
                kind: MessageOriginKind::Foreground,
                label: None,
            }),
            parts: vec![ChatPart::Text {
                text: "检查上传".to_owned(),
            }],
            process: None,
            timestamp_ms: 100,
        }],
        live_process: None,
        live_text: String::new(),
        has_more_history: false,
        oldest_event_id: Some(1),
    };
    let decoded_thread: BotThreadSnapshot = serde_json::from_str(&serde_json::to_string(&thread)?)?;
    assert_eq!(decoded_thread, thread);
    Ok(())
}

#[test]
fn bot_mutation_and_query_contracts_round_trip_json() -> TestResult {
    let project = BotProjectRef {
        node: "ws-homie-mac".to_owned(),
        workspace_id: "o-machine".to_owned(),
    };
    let spawn = BotSpawnInput {
        name: None,
        role: None,
        instructions: None,
        project: Some(project.clone()),
        capability_groups: None,
        model: None,
        reasoning_effort: None,
        text: "看一下测试失败原因".to_owned(),
        upload_ids: vec![],
        auto_title: true,
    };
    let decoded_spawn: BotSpawnInput = serde_json::from_str(&serde_json::to_string(&spawn)?)?;
    assert_eq!(decoded_spawn, spawn);

    let talk = BotTalkInput {
        bot_id: "bot_1".to_owned(),
        text: "继续".to_owned(),
        upload_ids: vec!["upl_1".to_owned()],
        urgent: true,
    };
    let decoded_talk: BotTalkInput = serde_json::from_str(&serde_json::to_string(&talk)?)?;
    assert_eq!(decoded_talk, talk);

    let patch = BotPatchInput {
        bot_id: "bot_1".to_owned(),
        project: Some(project),
        model: OracleModelOverridePatch::Clear,
        reasoning_effort: OracleEffortOverridePatch::Clear,
        ..BotPatchInput::default()
    };
    let decoded_bot_patch: BotPatchInput = serde_json::from_str(&serde_json::to_string(&patch)?)?;
    assert_eq!(decoded_bot_patch, patch);

    let query_page = BotQueryPage {
        items: vec![],
        has_more: false,
    };
    let decoded_query_page: BotQueryPage =
        serde_json::from_str(&serde_json::to_string(&query_page)?)?;
    assert_eq!(decoded_query_page, query_page);
    let _ = BotQueryInput::default();
    let cap_item = BotCapabilityGroupItem {
        name: "ext_ws-homie-mac_ws".to_owned(),
        owner: Some("ext:ws-homie-mac".to_owned()),
        interface: Some("workspace@1.0".to_owned()),
        claim: Some("Local Mac workspace".to_owned()),
        tool_count: 6,
        is_workspace: true,
    };
    let decoded_cap: BotCapabilityGroupItem =
        serde_json::from_str(&serde_json::to_string(&cap_item)?)?;
    assert_eq!(decoded_cap, cap_item);
    Ok(())
}

#[test]
fn oracle_routing_contracts_round_trip_json() -> TestResult {
    let defaults_patch = OracleDefaultsPatchInput {
        default_model: Some("deepseek/deepseek-chat".to_owned()),
        default_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Medium),
        bot_model: OracleModelOverridePatch::Clear,
        bot_reasoning_effort: OracleEffortOverridePatch::Clear,
        utility_model: OracleModelOverridePatch::Set("deepseek/deepseek-flash".to_owned()),
        utility_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Off),
        arbiter_model: OracleModelOverridePatch::Set("deepseek/deepseek-lite".to_owned()),
        arbiter_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Low),
    };
    let decoded_patch: OracleDefaultsPatchInput =
        serde_json::from_str(&serde_json::to_string(&defaults_patch)?)?;
    assert_eq!(decoded_patch, defaults_patch);

    let full_oracle = OracleSnapshot {
        defaults: OracleModelDefaults {
            default_model: "default".to_owned(),
            default_reasoning_effort: Some(OracleReasoningEffort::High),
            bot_model: Some("openai/gpt-5".to_owned()),
            bot_reasoning_effort: Some(OracleReasoningEffort::Low),
            utility_model: None,
            utility_reasoning_effort: Some(OracleReasoningEffort::Off),
            arbiter_model: Some("openai/gpt-5-mini".to_owned()),
            arbiter_reasoning_effort: Some(OracleReasoningEffort::Low),
        },
        providers: Vec::new(),
        routes: Vec::new(),
        models: vec![OracleAvailableModel {
            provider: "deepseek".to_owned(),
            model: "deepseek-chat".to_owned(),
            max_context_tokens: 128_000,
            max_output_tokens: 8_192,
            supports_reasoning: Some(true),
        }],
    };
    let decoded_full: OracleSnapshot = serde_json::from_str(&serde_json::to_string(&full_oracle)?)?;
    assert_eq!(decoded_full, full_oracle);
    Ok(())
}

#[test]
fn oauth_loopback_contracts_round_trip_json() -> TestResult {
    let oauth_start = OAuthLoopbackStart {
        flow_id: "oauth_1".to_owned(),
        redirect_uri: "http://127.0.0.1:43123/callback".to_owned(),
    };
    let decoded_start: OAuthLoopbackStart =
        serde_json::from_str(&serde_json::to_string(&oauth_start)?)?;
    assert_eq!(decoded_start, oauth_start);

    let oauth_cb = OAuthLoopbackCallback {
        callback_url: "http://127.0.0.1:43123/callback?code=abc&state=xyz".to_owned(),
    };
    let decoded_cb: OAuthLoopbackCallback =
        serde_json::from_str(&serde_json::to_string(&oauth_cb)?)?;
    assert_eq!(decoded_cb, oauth_cb);
    Ok(())
}

#[test]
fn blob_domain_contracts_round_trip_json() -> TestResult {
    let read_in = BlobReadTextInput {
        blob_id: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            .to_owned(),
        max_bytes: Some(1_048_576),
    };
    let decoded_read_in: BlobReadTextInput =
        serde_json::from_str(&serde_json::to_string(&read_in)?)?;
    assert_eq!(decoded_read_in, read_in);

    let read_out = BlobReadTextOutput {
        blob_id: read_in.blob_id.clone(),
        text: "# 简报\n内容".to_owned(),
        total_bytes: 15,
        truncated: false,
    };
    let decoded_read_out: BlobReadTextOutput =
        serde_json::from_str(&serde_json::to_string(&read_out)?)?;
    assert_eq!(decoded_read_out, read_out);

    let dl_in = BlobDownloadInput {
        blob_id: read_in.blob_id.clone(),
        suggested_name: Some("report.md".to_owned()),
        mime: Some("text/markdown".to_owned()),
    };
    let decoded_dl_in: BlobDownloadInput = serde_json::from_str(&serde_json::to_string(&dl_in)?)?;
    assert_eq!(decoded_dl_in, dl_in);

    let dl_out = BlobDownloadOutput {
        saved_path: "/Users/demo/Downloads/report (1).md".to_owned(),
        file_name: "report (1).md".to_owned(),
        byte_len: 14_881,
    };
    let decoded_dl_out: BlobDownloadOutput =
        serde_json::from_str(&serde_json::to_string(&dl_out)?)?;
    assert_eq!(decoded_dl_out, dl_out);

    let open_in = BlobOpenNativeInput {
        blob_id: read_in.blob_id,
        suggested_name: Some("spec.pdf".to_owned()),
        mime: Some("application/pdf".to_owned()),
    };
    let decoded_open_in: BlobOpenNativeInput =
        serde_json::from_str(&serde_json::to_string(&open_in)?)?;
    assert_eq!(decoded_open_in, open_in);

    let open_out = BlobOpenNativeOutput {
        opened_path: "/Users/demo/.o-machine-homie/cache/blobs/01234567/spec.pdf".to_owned(),
    };
    let decoded_open_out: BlobOpenNativeOutput =
        serde_json::from_str(&serde_json::to_string(&open_out)?)?;
    assert_eq!(decoded_open_out, open_out);

    let stage_in = BlobStageUploadsInput {
        paths: vec!["/Users/demo/Desktop/shot.png".to_owned()],
    };
    let decoded_stage_in: BlobStageUploadsInput =
        serde_json::from_str(&serde_json::to_string(&stage_in)?)?;
    assert_eq!(decoded_stage_in, stage_in);

    let upload_item = BlobUploadItem {
        upload_id: "upl_1".to_owned(),
        local_path: "/Users/demo/Desktop/shot.png".to_owned(),
        name: "shot.jpg".to_owned(),
        mime: "image/jpeg".to_owned(),
        is_image: true,
        stage: BlobUploadStage::Ready,
        progress: 1.0,
        original_bytes: 3_736_455,
        uploaded_bytes: Some(284_120),
        blob_id: Some(
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned(),
        ),
        presigned_url: Some("https://oms.local/v1/blobs/sha256:0123?ticket=abc".to_owned()),
        error: None,
    };
    let decoded_upload: BlobUploadItem =
        serde_json::from_str(&serde_json::to_string(&upload_item)?)?;
    assert_eq!(decoded_upload, upload_item);

    let presign_in = BlobPresignInput {
        blob_id: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            .to_owned(),
        force_refresh: true,
    };
    let decoded_presign_in: BlobPresignInput =
        serde_json::from_str(&serde_json::to_string(&presign_in)?)?;
    assert_eq!(decoded_presign_in, presign_in);

    let presign_out = BlobPresignOutput {
        blob_id: presign_in.blob_id,
        presigned_url: "https://oms.local/v1/blobs/sha256:0123?ticket=fresh".to_owned(),
        expires_at_ms: 1_800_000_000_000,
    };
    let decoded_presign_out: BlobPresignOutput =
        serde_json::from_str(&serde_json::to_string(&presign_out)?)?;
    assert_eq!(decoded_presign_out, presign_out);

    let client_err = ClientErrorReportInput {
        surface: "panel".to_owned(),
        kind: "react_boundary".to_owned(),
        message: "TypeError: cannot read property".to_owned(),
        detail: Some("at PanelSurface.tsx:42".to_owned()),
    };
    let decoded_client_err: ClientErrorReportInput =
        serde_json::from_str(&serde_json::to_string(&client_err)?)?;
    assert_eq!(decoded_client_err, client_err);
    Ok(())
}
