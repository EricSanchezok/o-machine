// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{
    AvatarBotStatus, AvatarCue, AvatarCueKind, AvatarGaze, AvatarMood, AvatarPhase, BotRunState,
    BotSummary, ConnectionState, PetBubble, PetDockSide, PetDockState,
};
use o_machine_homie_core::{ForegroundActivity, RuntimeSignals, reduce_avatar_intent};

#[test]
fn dnd_forces_sleepy_phase_and_suppresses_proactive_bubbles() {
    let intent = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        dnd: true,
        activity: ForegroundActivity::Speaking,
        unread_count: 4,
        bubbles: vec![PetBubble {
            id: "b1".to_owned(),
            text: "Reminder".to_owned(),
            truncated: false,
            reply_preview: None,
        }],
        ..RuntimeSignals::default()
    });
    assert_eq!(intent.phase, AvatarPhase::Sleepy);
    assert!(intent.dnd);
    assert!(intent.bubbles.is_empty());
    // Unread badge count survives DND so accumulated replies are never lost.
    assert_eq!(intent.unread_count, 4);
}

#[test]
fn reducer_maps_bot_states_and_clamps_audio_level() {
    let intent = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        activity: ForegroundActivity::Reasoning,
        audio_level: 1.8,
        gaze: AvatarGaze {
            dx: 0.4,
            dy: -0.2,
            is_near: true,
        },
        bots: vec![
            BotSummary {
                id: "bot-1".to_owned(),
                owner: None,
                name: "researcher".to_owned(),
                role: None,
                model: None,
                reasoning_effort: None,
                project: None,
                status: BotRunState::Running,
                status_note: None,
                updated_at_ms: 100,
            },
            BotSummary {
                id: "bot-2".to_owned(),
                owner: None,
                name: "archived".to_owned(),
                role: None,
                model: None,
                reasoning_effort: None,
                project: None,
                status: BotRunState::Closed,
                status_note: None,
                updated_at_ms: 90,
            },
        ],
        ..RuntimeSignals::default()
    });
    assert_eq!(intent.phase, AvatarPhase::Thinking);
    assert_eq!(intent.mood, AvatarMood::Focused);
    assert_eq!(intent.active_bots.len(), 1);
    assert_eq!(intent.active_bots[0].status, AvatarBotStatus::Running);
    assert!((intent.audio_level - 1.0).abs() < f32::EPSILON);
}

#[test]
fn happy_boost_overrides_focused_and_propagates_dock_state() {
    let intent = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        happy_boost: true,
        dock: PetDockState {
            side: PetDockSide::Left,
            peeking: false,
        },
        ..RuntimeSignals::default()
    });
    assert_eq!(intent.mood, AvatarMood::Happy);
    assert_eq!(intent.dock.side, PetDockSide::Left);
    assert!(!intent.dock.peeking);

    let dnd_intent = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        dnd: true,
        happy_boost: true,
        ..RuntimeSignals::default()
    });
    assert_eq!(dnd_intent.phase, AvatarPhase::Sleepy);
    assert_ne!(dnd_intent.mood, AvatarMood::Happy);
}

#[test]
fn reducer_distinguishes_typing_inspecting_approval_and_dnd_cue_gating() {
    let typing = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        user_typing: true,
        ..RuntimeSignals::default()
    });
    assert_eq!(typing.phase, AvatarPhase::Typing);
    assert_eq!(typing.mood, AvatarMood::Curious);

    let inspecting = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        activity: ForegroundActivity::Inspecting,
        active_capability: Some("memory.search".to_owned()),
        user_typing: true,
        ..RuntimeSignals::default()
    });
    assert_eq!(inspecting.phase, AvatarPhase::Inspecting);
    assert_eq!(inspecting.mood, AvatarMood::Focused);
    assert_eq!(
        inspecting.active_capability.as_deref(),
        Some("memory.search")
    );

    let approval = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        activity: ForegroundActivity::Speaking,
        awaiting_approval: true,
        cue: Some(AvatarCue {
            id: 7,
            kind: AvatarCueKind::Nudge,
        }),
        ..RuntimeSignals::default()
    });
    assert_eq!(approval.phase, AvatarPhase::AwaitingApproval);
    assert_eq!(approval.cue.map(|c| c.id), Some(7));

    // DND suppresses non-Wake cues cleanly.
    let dnd_suppressed = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        dnd: true,
        cue: Some(AvatarCue {
            id: 8,
            kind: AvatarCueKind::Noted,
        }),
        ..RuntimeSignals::default()
    });
    assert!(dnd_suppressed.cue.is_none());
}
