// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure semantic visual contract consumed by `apps/homie/web/src/avatar/` and the `pet` window.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// High-level connectivity posture of Homie relative to its paired `oms` server.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    /// No O-Machine server has been paired yet.
    #[default]
    Unpaired,
    /// Connected to `oms` Data and Signal planes.
    Connected,
    /// Temporarily disconnected and retrying with backoff.
    Reconnecting,
    /// Explicitly offline or unreachable.
    Offline,
}

/// Primary behavioral phase driving Homie's avatar animation state machine.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AvatarPhase {
    /// Calm ambient resting state.
    #[default]
    Idle,
    /// Low-energy drowsy or Do-Not-Disturb sleeping state.
    Sleepy,
    /// Awake and actively listening for user input or voice.
    Listening,
    /// Foreground reasoning or step execution in progress.
    Thinking,
    /// Actively delivering a streamed text or voice response.
    Speaking,
    /// Gently seeking attention for a proactive reminder or scheduled ping.
    Proactive,
}

/// Subtle emotional tint layered orthogonally onto [`AvatarPhase`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AvatarMood {
    /// Baseline calm expression.
    #[default]
    Neutral,
    /// Warm pleased expression (e.g. petted or task completed).
    Happy,
    /// Attentive curious expression (e.g. hover / file dragged nearby).
    Curious,
    /// Focused expression while coordinating background Bots.
    Focused,
    /// Mild concern (e.g. offline, Bot failed, or error encountered).
    Concerned,
}

/// Normalized pointer gaze vector relative to the `pet` stage center (`-1.0..=1.0`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AvatarGaze {
    /// Horizontal offset (`-1.0` far left .. `1.0` far right).
    pub dx: f32,
    /// Vertical offset (`-1.0` far up .. `1.0` far down).
    pub dy: f32,
    /// Whether the pointer is near the companion body.
    pub is_near: bool,
}

/// Minimal indicator of a background specialist Bot rendered around the avatar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AvatarBotIndicator {
    /// Persistent Bot identifier.
    pub id: String,
    /// Short display label.
    pub name: String,
    /// Whether this Bot is currently running or recently failed.
    pub status: AvatarBotStatus,
}

/// Condensed Bot status visible on the `pet` stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AvatarBotStatus {
    /// Actively executing a background task.
    Running,
    /// Terminated with an error requiring user attention.
    Failed,
}

/// Optional read-only floating speech bubble attached to the `pet` stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PetBubble {
    /// Monotonic bubble identifier used for `AnimatePresence` transitions.
    pub id: String,
    /// Short human-readable text snippet.
    pub text: String,
    /// Whether clicking the bubble opens the `panel` chat view.
    pub actionable: bool,
}

/// Complete, art-style-agnostic semantic snapshot driving `apps/homie/web/src/avatar/`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AvatarIntent {
    /// Current `oms` connection posture.
    pub connection: ConnectionState,
    /// Current behavioral animation phase.
    pub phase: AvatarPhase,
    /// Current subtle emotional tint.
    pub mood: AvatarMood,
    /// Active background specialist Bots rendered as subtle ambient indicators.
    pub active_bots: Vec<AvatarBotIndicator>,
    /// Normalized cursor gaze vector.
    pub gaze: AvatarGaze,
    /// Normalized audio amplitude (`0.0..=1.0`) reserved for voice/realtime mode.
    pub audio_level: f32,
    /// Number of unread proactive/incoming channel messages.
    pub unread_count: u32,
    /// Whether Do-Not-Disturb mode is enabled.
    pub dnd: bool,
    /// Optional non-activating speech bubble above Homie.
    pub bubble: Option<PetBubble>,
}

/// Local physical interactions emitted from `AvatarView` back to `core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AvatarInteraction {
    /// Primary click to open or focus the `panel` window.
    Click,
    /// Gentle hover/pet gesture on the companion.
    Pet,
    /// Playful poke gesture.
    Poke,
    /// User dropped local files onto the companion body.
    DropFiles {
        /// Absolute local file paths staged for upload.
        paths: Vec<String>,
    },
}
