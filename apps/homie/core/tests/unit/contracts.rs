// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;

use o_machine_homie_core::contract::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, AvatarIntent, AvatarInteraction, BotExecutionTrace,
    BotToolCall, BotToolStatus, BotWorkspaceBinding, BotsSnapshot, ChatActivity, ChatDeliveryState,
    ChatPresenceKind, ChatSnapshot, DirectConnectInput, ExtensionConfigPatchInput,
    ExtensionsSnapshot, LocalWorkspaceState, MachineSnapshot, OAuthLoopbackCallback,
    OAuthLoopbackStart, OracleAvailableModel, OracleDefaultsPatchInput, OracleEffortOverridePatch,
    OracleModelDefaults, OracleModelOverridePatch, OracleProbeInput, OracleProviderPutInput,
    OracleReasoningEffort, OracleSnapshot, OracleWireProtocol, PairMachineInput, PanelWindowState,
    PetDockSide, PetDragFeedback, PetOverlayAlign, PetOverlayState, PetSatelliteKind, PetTrayMode,
    PetTrayPlacement, RenameMachineInput, SettingsSnapshot, TelemetryOverview,
};

use crate::TestResult;

#[test]
fn ipc_command_and_event_names_are_unique_and_prefixed() {
    assert_eq!(ALL_IPC_COMMANDS.len(), 63);
    assert_eq!(ALL_IPC_EVENTS.len(), 12);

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
        bubble_folded: true,
        bubble_visible: true,
        staged_attachments: vec!["/tmp/demo.png".to_owned()],
        tray_anchor_x_pt: 242,
        bubble_anchor_x_pt: 278,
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
fn bot_trace_and_oracle_routing_contracts_round_trip_json() -> TestResult {
    let bot_trace = BotExecutionTrace {
        turn_id: Some(7),
        thinking_text: "checking repo".to_owned(),
        steps: vec![BotToolCall {
            call_id: "c1".to_owned(),
            name: "workspace_exec".to_owned(),
            args_summary: "git status".to_owned(),
            args_json: r#"{"command":"git status"}"#.to_owned(),
            status: BotToolStatus::Staged,
            output_summary: Some("clean".to_owned()),
            output_text: Some("clean".to_owned()),
            duration_ms: Some(12),
        }],
        active_capability: None,
        last_error: None,
    };
    let decoded_trace: BotExecutionTrace =
        serde_json::from_str(&serde_json::to_string(&bot_trace)?)?;
    assert_eq!(decoded_trace, bot_trace);

    let binding = BotWorkspaceBinding {
        root_dir: "/workspace/project".to_owned(),
        sub_dirs: vec!["crates/kernel".to_owned()],
        workspace_extension_id: Some("ws-homie-mac".to_owned()),
    };
    let decoded_binding: BotWorkspaceBinding =
        serde_json::from_str(&serde_json::to_string(&binding)?)?;
    assert_eq!(decoded_binding, binding);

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
