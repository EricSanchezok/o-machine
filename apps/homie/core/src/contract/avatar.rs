// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure semantic visual contract consumed by `apps/homie/web/src/avatar/` and Box 1 (`pet`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contract::chat::ChatActivity;
use crate::contract::machine::ConnectionState;

/// Primary behavioral phase driving Homie's avatar animation state machine.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AvatarPhase {
    /// Calm ambient resting state.
    #[default]
    Idle,
    /// Low-energy drowsy or Do-Not-Disturb sleeping state.
    Sleepy,
    /// User is actively composing a message in Box 2 (`panel`).
    Typing,
    /// Awake and actively listening for user input or voice.
    Listening,
    /// Foreground pure reasoning in progress.
    Thinking,
    /// Foreground actively invoking an external capability or extension tool.
    Inspecting,
    /// Actively delivering a streamed text or voice response.
    Speaking,
    /// A high-risk tool or extension is awaiting explicit user confirmation.
    AwaitingApproval,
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

/// Condensed Bot status visible on the `pet` stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AvatarBotStatus {
    /// Actively executing a background task.
    Running,
    /// Terminated with an error requiring user attention.
    Failed,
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

/// Maximum number of unread reply cards retained in Box 1 (`pet`)'s layered bubble stack.
pub const MAX_PET_BUBBLES: usize = 5;

/// Read-only floating speech card inside Box 1 (`pet`)'s layered bubble stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PetBubble {
    /// Monotonic bubble identifier used for animated stack transitions and per-card dismissal.
    pub id: String,
    /// Multi-line human-readable Markdown preview snippet (up to ~900 characters).
    pub text: String,
    /// `true` when the underlying reply exceeded the preview budget or contains fenced code blocks.
    #[serde(default)]
    pub truncated: bool,
    /// Optional single-line preview of the referenced user message strictly when replying out-of-order.
    #[serde(default)]
    pub reply_preview: Option<String>,
}

/// Horizontal screen edge against which the `pet` companion is currently docked.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PetDockSide {
    /// Freely floating anywhere on the desktop.
    #[default]
    None,
    /// Snapped flush to the left edge of the active monitor work area.
    Left,
    /// Snapped flush to the right edge of the active monitor work area.
    Right,
}

/// Edge-docking posture driving the companion's half-peek tuck animation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PetDockState {
    /// Active screen edge (`none`, `left`, or `right`).
    pub side: PetDockSide,
    /// `true` while the cursor is hovering near the docked edge so Homie slides out cleanly.
    pub peeking: bool,
}

/// One-shot transient emotional pulse emitted on discrete O-Machine lifecycle events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AvatarCueKind {
    /// A Foreground turn or background specialist Bot completed successfully.
    Celebrate,
    /// A background extension quietly noted new knowledge (e.g. `memory.*`).
    Noted,
    /// A scheduled or proactive nudge arrived (e.g. `scheduler.*`).
    Nudge,
    /// Session recovered smoothly from a transient disconnect.
    Reconnected,
    /// Homie woke up from Do-Not-Disturb / sleepy mode.
    Wake,
    /// An in-flight turn was cancelled or preempted cleanly.
    Cancelled,
    /// An error, disconnect, or Bot failure occurred.
    Error,
}

/// Monotonically numbered one-shot cue so the avatar plays each discrete reaction exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AvatarCue {
    /// Monotonic sequence ID incremented on every cue emission.
    #[ts(type = "number")]
    pub id: u64,
    /// Semantic cue category.
    pub kind: AvatarCueKind,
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
    /// Name of the capability/tool currently executing during [`AvatarPhase::Inspecting`].
    pub active_capability: Option<String>,
    /// Most recent monotonic one-shot emotional pulse, if any.
    pub cue: Option<AvatarCue>,
    /// Normalized cursor gaze vector.
    pub gaze: AvatarGaze,
    /// Screen-edge docking and peek posture.
    pub dock: PetDockState,
    /// Normalized audio amplitude (`0.0..=1.0`) reserved for voice/realtime mode.
    pub audio_level: f32,
    /// Number of unread proactive/incoming channel messages.
    pub unread_count: u32,
    /// Whether Do-Not-Disturb mode is enabled.
    pub dnd: bool,
    /// Newest-first stack of unread speech cards above Homie (capped at [`MAX_PET_BUBBLES`]).
    pub bubbles: Vec<PetBubble>,
    /// Lightweight active Foreground turn presence (`active_count`, `kind`) for Pet satellites.
    #[serde(default)]
    pub chat_activity: ChatActivity,
}

/// Local physical interactions emitted from `PetSurface` or `ChatComposer` back to `core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AvatarInteraction {
    /// Playful poke, double-click, or Drop-to-Ask happy reaction on the companion.
    Poke,
    /// User started or stopped typing inside `PetMiniComposer` or Box 2 (`panel`)'s chat composer.
    Typing {
        /// `true` while actively typing; `false` when idle/submitted/blurred.
        active: bool,
    },
}
