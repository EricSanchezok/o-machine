// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 6 (`avatar`) runtime operations: semantic companion snapshot, local physical
//! interactions, deadband-deduplicated gaze/dock updates, happy boost relaxation, and bubbles.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::contract::{
    AvatarGaze, AvatarIntent, AvatarInteraction, HomieEvent, MAX_AVATAR_SIZE, MIN_AVATAR_SIZE,
    PetDockSide, PetDockState,
};
use crate::runtime::HomieRuntime;

const GAZE_EPSILON: f32 = 0.025;
const POKE_HAPPY_BOOST: Duration = Duration::from_millis(2_200);

impl HomieRuntime {
    /// Returns the deterministic [`AvatarIntent`] derived from current runtime signals.
    pub fn avatar_snapshot(&self) -> AvatarIntent {
        self.shared.read_state().avatar_intent()
    }

    /// Zero-allocation read of the minimal fields needed by the desktop cursor gaze sampler:
    /// `(dnd, dock, clamped_avatar_size)`.
    #[must_use]
    pub fn gaze_context(&self) -> (bool, PetDockState, u16) {
        let guard = self.shared.read_state();
        (
            guard.preferences.dnd,
            guard.dock,
            guard
                .preferences
                .avatar_size
                .clamp(MIN_AVATAR_SIZE, MAX_AVATAR_SIZE),
        )
    }

    /// Zero-chat-clone read of the minimal state needed to synchronize the `pet-bubble` window:
    /// `(dnd, top_bubble_id, has_bubbles, streaming)`.
    #[must_use]
    pub fn bubble_sync_state(&self) -> (bool, Option<String>, bool, bool) {
        let guard = self.shared.read_state();
        let top_bubble_id = guard.bubbles.first().map(|b| b.id.clone());
        let has_bubbles = !guard.bubbles.is_empty();
        let streaming = guard.chat.chat_activity().active_count > 0;
        (guard.preferences.dnd, top_bubble_id, has_bubbles, streaming)
    }

    /// Handles a local companion interaction (`poke` or `typing`).
    pub fn interact_avatar(&self, interaction: &AvatarInteraction) -> AvatarIntent {
        match interaction {
            AvatarInteraction::Poke => {
                tracing::debug!(?interaction, "received local companion interaction");
                self.trigger_happy_boost(POKE_HAPPY_BOOST)
            }
            AvatarInteraction::Typing { active } => {
                let changed = {
                    let mut guard = self.shared.write_state();
                    if guard.user_typing == *active {
                        return guard.avatar_intent();
                    }
                    guard.user_typing = *active;
                    guard.avatar_intent()
                };
                self.shared.emit(HomieEvent::AvatarChanged(changed.clone()));
                changed
            }
        }
    }

    /// Updates global cursor gaze (with deadband deduplication) and optional screen-edge dock state.
    ///
    /// Pure `dx`/`dy` gaze motion emits only lightweight [`HomieEvent::AvatarGazeChanged`] (routed
    /// strictly to `pet`), avoiding `AvatarIntent` cloning and sibling-window wakeups; discrete
    /// `dock` or `is_near` transitions additionally emit [`HomieEvent::AvatarChanged`].
    ///
    /// Returns `true` if any avatar or gaze event was emitted.
    pub fn update_gaze_and_dock(&self, gaze: AvatarGaze, dock: Option<PetDockState>) -> bool {
        let clamped = AvatarGaze {
            dx: gaze.dx.clamp(-1.0, 1.0),
            dy: gaze.dy.clamp(-1.0, 1.0),
            is_near: gaze.is_near,
        };
        let (emit_gaze, next_avatar) = {
            let mut guard = self.shared.write_state();
            let near_changed = guard.gaze.is_near != clamped.is_near;
            let gaze_changed = near_changed
                || (guard.gaze.dx - clamped.dx).abs() >= GAZE_EPSILON
                || (guard.gaze.dy - clamped.dy).abs() >= GAZE_EPSILON;
            let dock_changed = dock.is_some_and(|next| guard.dock != next);
            if !gaze_changed && !dock_changed {
                return false;
            }
            if gaze_changed {
                guard.gaze = clamped;
            }
            if let Some(next_dock) = dock {
                guard.dock = next_dock;
            }
            let avatar_snap = (dock_changed || near_changed).then(|| guard.avatar_intent());
            (gaze_changed.then_some(clamped), avatar_snap)
        };
        if let Some(next_gaze) = emit_gaze {
            self.shared.emit(HomieEvent::AvatarGazeChanged(next_gaze));
        }
        if let Some(avatar) = next_avatar {
            self.shared.emit(HomieEvent::AvatarChanged(avatar));
        }
        true
    }

    /// Explicitly sets Homie's screen-edge docking posture and emits [`HomieEvent::AvatarChanged`].
    pub fn set_pet_dock(&self, side: PetDockSide, peeking: bool) -> AvatarIntent {
        let next = PetDockState {
            side,
            peeking: side != PetDockSide::None && peeking,
        };
        let avatar = {
            let mut guard = self.shared.write_state();
            if guard.dock == next {
                return guard.avatar_intent();
            }
            guard.dock = next;
            guard.avatar_intent()
        };
        self.shared.emit(HomieEvent::AvatarChanged(avatar.clone()));
        avatar
    }

    /// Triggers a brief [`crate::contract::AvatarMood::Happy`] boost that relaxes automatically.
    pub(crate) fn trigger_happy_boost(&self, duration: Duration) -> AvatarIntent {
        let deadline = Instant::now() + duration;
        let avatar = {
            let mut guard = self.shared.write_state();
            guard.happy_until = Some(deadline);
            guard.avatar_intent()
        };
        self.shared.emit(HomieEvent::AvatarChanged(avatar.clone()));

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let shared = Arc::clone(&self.shared);
            handle.spawn(async move {
                tokio::time::sleep(duration).await;
                let relaxed = {
                    let mut guard = shared.write_state();
                    if guard
                        .happy_until
                        .is_some_and(|until| Instant::now() >= until)
                    {
                        guard.happy_until = None;
                        Some(guard.avatar_intent())
                    } else {
                        None
                    }
                };
                if let Some(next) = relaxed {
                    shared.emit(HomieEvent::AvatarChanged(next));
                }
            });
        }

        avatar
    }

    /// Suppresses (`true`) or restores (`false`) proactive `PetBubble` accumulation (e.g. while
    /// the user is actively chatting inside Box 2 `panel`) without affecting live `BoopFace`
    /// animations (`phase`, `mood`, `cue`, `gaze`, `active_capability`).
    pub fn set_bubble_suppressed(&self, suppressed: bool) {
        let maybe_avatar = {
            let mut guard = self.shared.write_state();
            if guard.bubble_suppressed == suppressed {
                return;
            }
            guard.bubble_suppressed = suppressed;
            if suppressed && guard.clear_bubbles() {
                Some(guard.avatar_intent())
            } else {
                None
            }
        };
        if let Some(avatar) = maybe_avatar {
            self.shared.emit(HomieEvent::AvatarChanged(avatar));
        }
    }

    /// Dismisses either a single floating card (`Some(bubble_id)`) or the entire unread bubble stack
    /// (`None`), keeping `unread_count` and `AvatarPhase` synchronized.
    pub fn dismiss_bubble(&self, bubble_id: Option<&str>) -> AvatarIntent {
        let avatar = {
            let mut guard = self.shared.write_state();
            if let Some(target_id) = bubble_id {
                let before = guard.bubbles.len();
                guard.bubbles.retain(|b| b.id != target_id);
                if guard.bubbles.len() < before {
                    guard.unread_count = guard.unread_count.saturating_sub(1);
                }
                if guard.bubbles.is_empty() {
                    guard.awaiting_approval = false;
                }
            } else {
                guard.clear_bubbles();
            }
            guard.avatar_intent()
        };
        self.shared.emit(HomieEvent::AvatarChanged(avatar.clone()));
        avatar
    }
}
