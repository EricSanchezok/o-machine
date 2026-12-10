// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{
    AvatarBotStatus, AvatarGaze, AvatarMood, AvatarPhase, BotRunState, BotSummary, ConnectionState,
    PetBubble, PetDockSide, PetDockState,
};
use o_machine_homie_core::{ForegroundActivity, RuntimeSignals, reduce_avatar_intent};

#[test]
fn dnd_forces_sleepy_phase_and_suppresses_proactive_bubbles() {
    let intent = reduce_avatar_intent(&RuntimeSignals {
        connection: ConnectionState::Connected,
        dnd: true,
        activity: ForegroundActivity::Speaking,
        bubble: Some(PetBubble {
            id: "b1".to_owned(),
            text: "Reminder".to_owned(),
            actionable: true,
        }),
        ..RuntimeSignals::default()
    });
    assert_eq!(intent.phase, AvatarPhase::Sleepy);
    assert!(intent.dnd);
    assert!(intent.bubble.is_none());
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
                name: "researcher".to_owned(),
                role: None,
                status: BotRunState::Running,
                status_note: None,
                updated_at_ms: 100,
            },
            BotSummary {
                id: "bot-2".to_owned(),
                name: "archived".to_owned(),
                role: None,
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
