// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeSet;

use o_machine_homie_core::contract::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, AvatarCueKind, AvatarGaze, AvatarIntent, AvatarInteraction,
    AvatarMood, AvatarPhase, BotsSnapshot, ChatSnapshot, ChatToolStatus, DEFAULT_AVATAR_SIZE,
    DesktopWorkArea, DirectConnectInput, ExtensionsSnapshot, LocalWorkspaceState, MAX_AVATAR_SIZE,
    MIN_AVATAR_SIZE, MachineSnapshot, OAuthLoopbackCallback, OAuthLoopbackStart,
    OracleAvailableModel, OracleDefaultsPatchInput, OracleEffortOverridePatch, OracleModelDefaults,
    OracleModelOverridePatch, OracleProbeInput, OracleProviderPutInput, OracleReasoningEffort,
    OracleSnapshot, OracleWireProtocol, PET_BUBBLE_HEIGHT_PT, PET_BUBBLE_WIDTH_PT,
    PET_TRAY_HEIGHT_PT, PET_TRAY_WIDTH_PT, PairMachineInput, PanelWindowState, PetBodyRect,
    PetDockSide, PetDockState, PetDragFeedback, PetOverlayAlign, PetOverlayState, PetSatelliteKind,
    PetSatellitePlacement, PetTrayMode, PetTrayPlacement, RenameMachineInput, SendMessageInput,
    SettingsPatchInput, SettingsSnapshot, TelemetryOverview, ThemeMode, pet_tight_size_pt,
};
use o_machine_homie_core::runtime::{
    ChatState, ForegroundActivity, extract_bubble_preview, summarize_tool_args,
};
use o_machine_homie_core::{HomieError, HomieLayout, HomieRuntime};
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part, StreamFrame};
use serde_json::json;
use tempfile::TempDir;

use crate::TestResult;

#[test]
fn ipc_command_and_event_names_are_unique_and_prefixed() {
    assert_eq!(ALL_IPC_COMMANDS.len(), 64);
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

    let defaults_patch = OracleDefaultsPatchInput {
        default_model: Some("deepseek/deepseek-chat".to_owned()),
        default_reasoning_effort: OracleEffortOverridePatch::Set(OracleReasoningEffort::Medium),
        bot_model: OracleModelOverridePatch::Clear,
        bot_reasoning_effort: OracleEffortOverridePatch::Clear,
        utility_model: OracleModelOverridePatch::Set("deepseek/deepseek-flash".to_owned()),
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

#[tokio::test]
async fn unpaired_runtime_persists_settings_and_rejects_online_ops_cleanly() -> TestResult {
    let dir = TempDir::new()?;
    let runtime = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);
    assert_eq!(runtime.avatar_size(), DEFAULT_AVATAR_SIZE);

    let updated = runtime.patch_settings(&SettingsPatchInput {
        theme: Some(ThemeMode::Dark),
        panel_skin: Some("glass".to_owned()),
        avatar_skin: Some("1010".to_owned()),
        avatar_roundness: Some(72),
        avatar_size: Some(124),
        dnd: Some(true),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(updated.preferences.theme, ThemeMode::Dark);
    assert_eq!(updated.preferences.panel_skin, "glass");
    assert_eq!(updated.preferences.avatar_skin, "1010");
    assert_eq!(updated.preferences.avatar_roundness, 72);
    assert_eq!(updated.preferences.avatar_size, 124);
    assert_eq!(runtime.avatar_size(), 124);
    assert!(updated.preferences.dnd);
    assert!(runtime.avatar_snapshot().dnd);

    // Extreme avatar sizes clamp strictly to MIN_AVATAR_SIZE..=MAX_AVATAR_SIZE.
    let too_small = runtime.patch_settings(&SettingsPatchInput {
        avatar_size: Some(24),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(too_small.preferences.avatar_size, MIN_AVATAR_SIZE);
    let too_large = runtime.patch_settings(&SettingsPatchInput {
        avatar_size: Some(400),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(too_large.preferences.avatar_size, MAX_AVATAR_SIZE);
    let _ = runtime.patch_settings(&SettingsPatchInput {
        avatar_size: Some(124),
        ..SettingsPatchInput::default()
    })?;

    let bad_skin = runtime.patch_settings(&SettingsPatchInput {
        panel_skin: Some("../invalid".to_owned()),
        ..SettingsPatchInput::default()
    });
    assert!(matches!(bad_skin, Err(HomieError::InvalidArgument(_))));

    let bad_avatar_skin = runtime.patch_settings(&SettingsPatchInput {
        avatar_skin: Some("nope".to_owned()),
        ..SettingsPatchInput::default()
    });
    assert!(matches!(
        bad_avatar_skin,
        Err(HomieError::InvalidArgument(_))
    ));

    // Turning DND off emits a monotonic Wake cue.
    let _ = runtime.patch_settings(&SettingsPatchInput {
        dnd: Some(false),
        ..SettingsPatchInput::default()
    })?;
    assert_eq!(
        runtime.avatar_snapshot().cue.map(|c| c.kind),
        Some(AvatarCueKind::Wake)
    );

    // Reloading a fresh runtime from the same directory preserves persisted settings.
    let reloaded = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);
    assert_eq!(
        reloaded.settings_snapshot().preferences.theme,
        ThemeMode::Dark
    );
    assert_eq!(reloaded.settings_snapshot().preferences.panel_skin, "glass");
    assert_eq!(reloaded.settings_snapshot().preferences.avatar_skin, "1010");
    assert_eq!(
        reloaded.settings_snapshot().preferences.avatar_roundness,
        72
    );
    assert_eq!(reloaded.settings_snapshot().preferences.avatar_size, 124);
    assert!(!reloaded.settings_snapshot().preferences.dnd);

    // Typing interaction drives AvatarPhase::Typing without mutating panel focus.
    let typing = runtime.interact_avatar(&AvatarInteraction::Typing { active: true });
    assert_eq!(typing.phase, AvatarPhase::Typing);
    let stopped = runtime.interact_avatar(&AvatarInteraction::Typing { active: false });
    assert_eq!(stopped.phase, AvatarPhase::Idle);

    let send_err = runtime
        .send_message(&SendMessageInput {
            text: "hello homie".to_owned(),
            attachment_paths: Vec::new(),
            urgent: false,
        })
        .await;
    assert!(matches!(send_err, Err(HomieError::NotConnected)));
    Ok(())
}

#[tokio::test]
async fn poke_happy_boost_and_gaze_deadband_deduplicates() -> TestResult {
    let dir = TempDir::new()?;
    let runtime = HomieRuntime::with_options(HomieLayout::new(dir.path()), None, None);

    let avatar = runtime.interact_avatar(&AvatarInteraction::Poke);
    assert_eq!(avatar.mood, AvatarMood::Happy);

    // Gaze deadband deduplicates tiny jitter but emits meaningful updates & dock transitions.
    assert!(runtime.update_gaze_and_dock(
        AvatarGaze {
            dx: 0.4,
            dy: -0.2,
            is_near: true,
        },
        Some(PetDockState {
            side: PetDockSide::Right,
            peeking: true,
        }),
    ));
    assert!(!runtime.update_gaze_and_dock(
        AvatarGaze {
            dx: 0.405,
            dy: -0.195,
            is_near: true,
        },
        Some(PetDockState {
            side: PetDockSide::Right,
            peeking: true,
        }),
    ));
    let snap = runtime.avatar_snapshot();
    assert_eq!(snap.dock.side, PetDockSide::Right);
    assert!(snap.dock.peeking);
    Ok(())
}

#[test]
fn bubble_preview_preserves_paragraphs_and_enforces_900_char_budget() -> TestResult {
    let make_assistant = |text: &str| Event {
        id: 1,
        stream: EventStream::Foreground,
        created_at: 0,
        source: None,
        kind: EventKind::Assistant(AssistantTurn {
            parts: vec![Part::Text {
                text: text.to_owned(),
            }],
            calls: Vec::new(),
            reasoning: Vec::new(),
        }),
        interrupted: false,
        idempotency_key: None,
    };

    // Multi-paragraph Markdown under 900 chars keeps paragraph breaks intact without truncating.
    let multi_para = "这问题好 👇\n\n\n**1. 先干一件小事**\n\n比如摸一下西红柿。";
    let (preview, truncated) =
        extract_bubble_preview(&make_assistant(multi_para)).ok_or("missing assistant preview")?;
    assert_eq!(
        preview,
        "这问题好 👇\n\n**1. 先干一件小事**\n\n比如摸一下西红柿。"
    );
    assert!(!truncated);

    // Fenced code blocks mark `truncated = true` so the user gets an explicit Panel expand cue.
    let with_code = "示例：\n```rust\nfn main() {}\n```";
    let (_, code_truncated) =
        extract_bubble_preview(&make_assistant(with_code)).ok_or("missing code preview")?;
    assert!(code_truncated);

    // Over-budget replies (> 900 chars) truncate cleanly with an ellipsis.
    let long = "啊".repeat(950);
    let (clipped, long_truncated) =
        extract_bubble_preview(&make_assistant(&long)).ok_or("missing long preview")?;
    assert!(long_truncated);
    assert_eq!(clipped.chars().count(), 900);
    assert!(clipped.ends_with('…'));
    Ok(())
}

fn sample_assistant_event(id: u64, text: &str) -> Event {
    Event {
        id,
        stream: EventStream::Foreground,
        created_at: 1_700_000_000_000,
        source: None,
        kind: EventKind::Assistant(AssistantTurn {
            parts: vec![Part::Text {
                text: text.to_owned(),
            }],
            calls: Vec::new(),
            reasoning: Vec::new(),
        }),
        interrupted: false,
        idempotency_key: None,
    }
}

#[test]
fn chat_state_pure_turn_stays_clean_and_silences_post_send() {
    assert_eq!(
        summarize_tool_args(&json!({ "command": "ls -la /tmp", "cwd": "/tmp" })),
        "ls -la /tmp"
    );
    assert_eq!(
        summarize_tool_args(&json!({ "content": "你的 Mac 已挂上 workspace 节点" })),
        "你的 Mac 已挂上 workspace 节点"
    );
    assert_eq!(summarize_tool_args(&json!({})), "");

    let mut chat = ChatState::default();
    chat.apply_stream_frame(
        1,
        &StreamFrame::Reasoning {
            text: "thinking".to_owned(),
        },
    );
    chat.apply_stream_frame(
        1,
        &StreamFrame::CapabilityCall {
            call_id: "send-1".to_owned(),
            name: "send".to_owned(),
            args: json!({ "parts": [] }),
        },
    );
    let _ = chat.ingest_live_event(&sample_assistant_event(10, "纯聊天回复"));
    let snap = chat.snapshot();
    assert!(snap.stream.silent);
    assert!(snap.stream.thinking_text.is_empty());
    assert_eq!(chat.activity(), ForegroundActivity::Idle);
    assert!(snap.messages[0].tools.is_empty());

    chat.apply_stream_frame(
        1,
        &StreamFrame::Text {
            text: "已回复，本轮结束".to_owned(),
        },
    );
    assert!(chat.snapshot().stream.silent);
    assert!(chat.snapshot().stream.thinking_text.is_empty());
    assert_eq!(chat.activity(), ForegroundActivity::Idle);
    chat.apply_stream_frame(1, &StreamFrame::End { event_id: None });
}

#[test]
fn chat_state_attaches_parallel_and_follow_up_tool_traces() -> TestResult {
    let mut chat = ChatState::default();
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityCall {
            call_id: "c1".to_owned(),
            name: "memory_write".to_owned(),
            args: json!({ "content": "Mac 已挂载" }),
        },
    );
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityCall {
            call_id: "send-2".to_owned(),
            name: "send".to_owned(),
            args: json!({}),
        },
    );
    let _ = chat.ingest_live_event(&sample_assistant_event(20, "已帮你演示了一下"));
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityResult {
            call_id: "c1".to_owned(),
            name: "memory_write".to_owned(),
            parts: vec![Part::text("saved mem_1")],
            is_error: false,
        },
    );

    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityCall {
            call_id: "c2".to_owned(),
            name: "memory_expire".to_owned(),
            args: json!({ "id": "mem_old" }),
        },
    );
    assert!(!chat.snapshot().stream.silent);
    chat.apply_stream_frame(
        2,
        &StreamFrame::CapabilityResult {
            call_id: "c2".to_owned(),
            name: "memory_expire".to_owned(),
            parts: vec![Part::text("expired")],
            is_error: false,
        },
    );
    chat.apply_stream_frame(2, &StreamFrame::End { event_id: None });

    let _ = chat.ingest_events(&[sample_assistant_event(20, "已帮你演示了一下")], None);

    let final_snap = chat.snapshot();
    let msg20 = final_snap
        .messages
        .iter()
        .find(|m| m.event_id == Some(20))
        .ok_or("missing event 20")?;
    assert_eq!(msg20.tools.len(), 2);
    assert_eq!(msg20.tools[0].name, "memory_write");
    assert_eq!(msg20.tools[0].status, ChatToolStatus::Ok);
    assert_eq!(msg20.tools[0].args_summary, "Mac 已挂载");
    assert_eq!(
        msg20.tools[0].output_summary.as_deref(),
        Some("saved mem_1")
    );
    assert_eq!(msg20.tools[1].name, "memory_expire");
    assert_eq!(msg20.tools[1].status, ChatToolStatus::Ok);
    Ok(())
}

fn assert_pt_eq(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn pet_satellite_geometry_locks_anchor_and_flips_tray() {
    assert_eq!(pet_tight_size_pt(DEFAULT_AVATAR_SIZE), (140, 136));
    assert_eq!(
        pet_tight_size_pt(0),
        (MIN_AVATAR_SIZE + 32, MIN_AVATAR_SIZE + 28)
    );
    assert_eq!(
        pet_tight_size_pt(400),
        (MAX_AVATAR_SIZE + 32, MAX_AVATAR_SIZE + 28)
    );

    let area = DesktopWorkArea {
        left: 0.0,
        top: 25.0,
        right: 1440.0,
        bottom: 900.0,
    };
    let (tight_w, tight_h) = pet_tight_size_pt(DEFAULT_AVATAR_SIZE);

    let center_pet = PetBodyRect {
        x: 650.0,
        y: 500.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let center_tray = PetSatellitePlacement::compute_tray(center_pet, area, PetDockSide::None);
    assert_eq!(center_tray.placement, PetTrayPlacement::Below);
    assert_eq!(center_tray.align, PetOverlayAlign::Center);
    assert_pt_eq(center_tray.x, 564.0);
    assert_pt_eq(center_tray.y, 636.0);
    assert_eq!(center_tray.anchor_x_pt, PET_TRAY_WIDTH_PT / 2);

    let center_bubble = PetSatellitePlacement::compute_bubble(center_pet, area, PetDockSide::None);
    assert_eq!(center_bubble.align, PetOverlayAlign::Center);
    assert_pt_eq(center_bubble.x, 546.0);
    assert_pt_eq(center_bubble.y, 500.0 - f64::from(PET_BUBBLE_HEIGHT_PT));
    assert_eq!(center_bubble.anchor_x_pt, PET_BUBBLE_WIDTH_PT / 2);

    let right_pet = PetBodyRect {
        x: area.right - f64::from(tight_w),
        y: 420.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let right_tray = PetSatellitePlacement::compute_tray(right_pet, area, PetDockSide::Right);
    assert_pt_eq(right_tray.x, area.right - f64::from(PET_TRAY_WIDTH_PT));
    assert_eq!(right_tray.align, PetOverlayAlign::Right);
    assert_eq!(right_tray.anchor_x_pt, PET_TRAY_WIDTH_PT - tight_w / 2);
    assert_eq!(right_tray.placement, PetTrayPlacement::Below);

    let right_bubble = PetSatellitePlacement::compute_bubble(right_pet, area, PetDockSide::Right);
    assert_pt_eq(right_bubble.x, area.right - f64::from(PET_BUBBLE_WIDTH_PT));
    assert_eq!(right_bubble.align, PetOverlayAlign::Right);
    assert_eq!(right_bubble.anchor_x_pt, PET_BUBBLE_WIDTH_PT - tight_w / 2);

    let left_pet = PetBodyRect {
        x: area.left,
        y: 420.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let left_tray = PetSatellitePlacement::compute_tray(left_pet, area, PetDockSide::Left);
    assert_pt_eq(left_tray.x, area.left);
    assert_eq!(left_tray.align, PetOverlayAlign::Left);
    assert_eq!(left_tray.anchor_x_pt, tight_w / 2);

    let bottom_pet = PetBodyRect {
        x: 650.0,
        y: area.bottom - f64::from(tight_h) - 20.0,
        width: f64::from(tight_w),
        height: f64::from(tight_h),
    };
    let flipped_tray = PetSatellitePlacement::compute_tray(bottom_pet, area, PetDockSide::None);
    assert_eq!(flipped_tray.placement, PetTrayPlacement::Above);
    assert_pt_eq(flipped_tray.y, bottom_pet.y - f64::from(PET_TRAY_HEIGHT_PT));
}

#[test]
fn pet_satellite_geometry_stays_clamped_across_sizes_and_edges() {
    let area = DesktopWorkArea {
        left: 0.0,
        top: 25.0,
        right: 1440.0,
        bottom: 900.0,
    };
    for size in [0_u16, 72, 108, 160, 400] {
        let (w, h) = pet_tight_size_pt(size);
        for x in [
            area.left,
            10.0,
            700.0,
            area.right - f64::from(w) - 10.0,
            area.right - f64::from(w),
        ] {
            for y in [area.top, 400.0, area.bottom - f64::from(h)] {
                let rect = PetBodyRect {
                    x,
                    y,
                    width: f64::from(w),
                    height: f64::from(h),
                };
                for side in [PetDockSide::None, PetDockSide::Left, PetDockSide::Right] {
                    let tray = PetSatellitePlacement::compute_tray(rect, area, side);
                    assert!(
                        tray.x >= area.left && tray.x + f64::from(PET_TRAY_WIDTH_PT) <= area.right
                    );
                    assert!(
                        tray.y >= area.top && tray.y + f64::from(PET_TRAY_HEIGHT_PT) <= area.bottom
                    );
                    assert!(tray.anchor_x_pt >= 16 && tray.anchor_x_pt <= PET_TRAY_WIDTH_PT - 16);

                    let bubble = PetSatellitePlacement::compute_bubble(rect, area, side);
                    assert!(
                        bubble.x >= area.left
                            && bubble.x + f64::from(PET_BUBBLE_WIDTH_PT) <= area.right
                    );
                    assert!(
                        bubble.y >= area.top
                            && bubble.y + f64::from(PET_BUBBLE_HEIGHT_PT) <= area.bottom
                    );
                    assert!(
                        bubble.anchor_x_pt >= 16 && bubble.anchor_x_pt <= PET_BUBBLE_WIDTH_PT - 16
                    );
                }
            }
        }
    }
}
