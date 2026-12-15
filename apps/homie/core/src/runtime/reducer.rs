// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure deterministic reducer translating runtime signals into [`AvatarIntent`].

use crate::contract::{
    AvatarBotIndicator, AvatarBotStatus, AvatarCue, AvatarCueKind, AvatarGaze, AvatarIntent,
    AvatarMood, AvatarPhase, BotRunState, BotSummary, ChatActivity, ConnectionState, PetBubble,
    PetDockState,
};

/// Orthogonal Foreground conversational activity state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundActivity {
    /// No active turn or capture in progress.
    #[default]
    Idle,
    /// Actively listening for user input or voice.
    Listening,
    /// Foreground pure reasoning in progress.
    Reasoning,
    /// Foreground actively invoking an external capability or extension tool.
    Inspecting,
    /// Actively delivering a streamed text or voice reply.
    Speaking,
}

/// Minimal side-effect-free input snapshot fed into [`reduce_avatar_intent`].
#[derive(Debug, Default, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct RuntimeSignals {
    /// Current `oms` connection posture.
    pub connection: ConnectionState,
    /// Whether the user has Do-Not-Disturb enabled.
    pub dnd: bool,
    /// Active Foreground conversational phase.
    pub activity: ForegroundActivity,
    /// Lightweight active Foreground turn presence mirrored onto [`AvatarIntent`].
    pub chat_activity: ChatActivity,
    /// Name of the capability/tool currently executing, if any.
    pub active_capability: Option<String>,
    /// Whether the user is actively typing inside Box 2 (`panel`)'s chat composer.
    pub user_typing: bool,
    /// Whether a high-risk tool or extension is awaiting user approval.
    pub awaiting_approval: bool,
    /// Active specialist Bot summaries.
    pub bots: Vec<BotSummary>,
    /// Most recent monotonic one-shot cue, if any.
    pub cue: Option<AvatarCue>,
    /// Current normalized pointer gaze vector.
    pub gaze: AvatarGaze,
    /// Current screen-edge docking & peek state.
    pub dock: PetDockState,
    /// Whether a transient joy boost (e.g. head-rub petting or Drop-to-Ask) is active.
    pub happy_boost: bool,
    /// Normalized audio amplitude (`0.0..=1.0`).
    pub audio_level: f32,
    /// Count of unread incoming messages.
    pub unread_count: u32,
    /// Newest-first stack of unread floating speech cards.
    pub bubbles: Vec<PetBubble>,
}

/// Pure deterministic state reducer mapping O-Machine + local signals to [`AvatarIntent`].
pub fn reduce_avatar_intent(signals: &RuntimeSignals) -> AvatarIntent {
    let active_bots: Vec<AvatarBotIndicator> = signals
        .bots
        .iter()
        .filter_map(|bot| {
            let status = match bot.status {
                BotRunState::Running => AvatarBotStatus::Running,
                BotRunState::Failed => AvatarBotStatus::Failed,
                BotRunState::Idle | BotRunState::Cancelled | BotRunState::Closed => return None,
            };
            Some(AvatarBotIndicator {
                id: bot.id.clone(),
                name: bot.name.clone(),
                status,
            })
        })
        .collect();

    let has_failed_bot = active_bots
        .iter()
        .any(|bot| bot.status == AvatarBotStatus::Failed);
    let has_running_bot = active_bots
        .iter()
        .any(|bot| bot.status == AvatarBotStatus::Running);

    let phase = if signals.dnd {
        AvatarPhase::Sleepy
    } else if signals.awaiting_approval {
        AvatarPhase::AwaitingApproval
    } else {
        match signals.activity {
            ForegroundActivity::Speaking => AvatarPhase::Speaking,
            ForegroundActivity::Inspecting => AvatarPhase::Inspecting,
            ForegroundActivity::Reasoning => AvatarPhase::Thinking,
            ForegroundActivity::Listening => AvatarPhase::Listening,
            ForegroundActivity::Idle if signals.user_typing => AvatarPhase::Typing,
            ForegroundActivity::Idle if !signals.bubbles.is_empty() => AvatarPhase::Proactive,
            ForegroundActivity::Idle => AvatarPhase::Idle,
        }
    };

    let mood = if matches!(
        signals.connection,
        ConnectionState::Offline | ConnectionState::Reconnecting
    ) || has_failed_bot
    {
        AvatarMood::Concerned
    } else if signals.happy_boost && !signals.dnd {
        AvatarMood::Happy
    } else if has_running_bot || matches!(phase, AvatarPhase::Inspecting | AvatarPhase::Thinking) {
        AvatarMood::Focused
    } else if signals.gaze.is_near || matches!(phase, AvatarPhase::Typing) {
        AvatarMood::Curious
    } else {
        AvatarMood::Neutral
    };

    let bubbles = if signals.dnd {
        Vec::new()
    } else {
        signals.bubbles.clone()
    };

    // Suppress distracting one-shot cues while DND is enabled (except explicit Wake).
    let cue = if signals.dnd {
        signals
            .cue
            .filter(|c| matches!(c.kind, AvatarCueKind::Wake))
    } else {
        signals.cue
    };

    AvatarIntent {
        connection: signals.connection,
        phase,
        mood,
        active_bots,
        active_capability: signals.active_capability.clone(),
        cue,
        gaze: signals.gaze,
        dock: signals.dock,
        audio_level: signals.audio_level.clamp(0.0, 1.0),
        unread_count: signals.unread_count,
        dnd: signals.dnd,
        bubbles,
        chat_activity: signals.chat_activity.clone(),
    }
}
