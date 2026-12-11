// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 8 (`window`): native OS window drag outcome, dynamic tight Pet stage envelope, and
//! live tactile lift/magnet feedback DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contract::avatar::PetDockSide;
use crate::contract::settings::{MAX_AVATAR_SIZE, MIN_AVATAR_SIZE};

/// Horizontal breathing room added around `avatar_size` for antenna tilt, lift scale, and orbiting bots.
pub const PET_AVATAR_WIDTH_PAD_PT: u16 = 32;
/// Vertical breathing room added around `avatar_size` for lift (`y: -7, scale: 1.06`) and shadow.
pub const PET_AVATAR_HEIGHT_PAD_PT: u16 = 28;
/// Top bubble slot height reserved strictly while a thinking pill or reply card stack is mounted.
pub const PET_BUBBLE_TOP_PT: u16 = 304;
/// Minimum stage width required while a reply card stack is mounted (`324pt` card + `24pt` margins).
pub const PET_BUBBLE_MIN_WIDTH_PT: u16 = 348;
/// Bottom slot height reserved while `PetActionBar` (4 floating droplet orbs) is mounted.
pub const PET_ACTIONS_BOTTOM_PT: u16 = 64;
/// Minimum stage width required while `PetActionBar` is mounted.
pub const PET_ACTIONS_MIN_WIDTH_PT: u16 = 224;
/// Bottom slot height reserved while `PetMiniComposer` (input capsule + attachment chips) is mounted.
pub const PET_COMPOSER_BOTTOM_PT: u16 = 88;
/// Minimum stage width required while `PetMiniComposer` is mounted (`276pt` capsule + shadow margins).
pub const PET_COMPOSER_MIN_WIDTH_PT: u16 = 312;

/// Outcome returned when a native OS-cursor window drag/press interaction completes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WindowDragOutcome {
    /// Whether the pointer moved past the drag threshold and repositioned the OS window.
    pub moved: bool,
    /// Total logical pointer travel distance in desktop points.
    pub moved_dist: f64,
    /// Elapsed press duration in milliseconds.
    pub hold_ms: u32,
    /// Whether rapid horizontal oscillations occurred during the drag (triggers dizzy Easter egg).
    pub shook: bool,
}

/// Live tactile physics & magnetic edge-dock preview emitted while Box 1 (`pet`) is being dragged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PetDragFeedback {
    /// `true` once pointer movement exceeds the drag threshold and Homie is actively lifted.
    pub lifting: bool,
    /// Smoothed horizontal pendulum tilt in degrees (`-13.0..=13.0`) derived from drag velocity.
    pub tilt_deg: f32,
    /// Screen edge currently primed for magnetic half-peek dock upon release.
    pub near_edge: PetDockSide,
}

/// Current visibility posture of Box 2 (`panel`) synchronized across OS window chrome and Pet UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PanelWindowState {
    /// `true` while Box 2 (`panel`) is visible and unminimized on screen.
    pub open: bool,
}

/// Active bottom micro-interaction tray beneath Homie's chin inside Box 1 (`pet`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PetTrayMode {
    /// Idle compact posture (no bottom tray mounted).
    #[default]
    Closed,
    /// Four floating droplet action orbs (`PetActionBar`).
    Actions,
    /// Inline quick-chat capsule (`PetMiniComposer`).
    Composer,
}

/// Desired Box 1 (`pet`) stage occupancy reported by `PetSurface` so the OS window hugs Homie tightly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PetStageInput {
    /// `true` while a thinking pill or committed `PetBubble` is mounted (including exit fade).
    pub has_bubble: bool,
    /// Currently mounted bottom micro-tray (kept active until exit animation finishes).
    pub tray: PetTrayMode,
}

/// Canonical logical geometry of Box 1 (`pet`) computed from `(avatar_size, PetStageInput)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PetStageEnvelope {
    /// Total logical window width in desktop points.
    pub width_pt: u16,
    /// Total logical window height in desktop points (`top_pt + avatar_slot_pt + bottom_pt`).
    pub height_pt: u16,
    /// Height reserved above the avatar slot for `PetBubble` (`0` when no bubble is mounted).
    pub top_pt: u16,
    /// Height reserved for Homie's 3D `BoopFace` body, antenna, lift headroom, and orbiting bots.
    pub avatar_slot_pt: u16,
    /// Height reserved below the avatar slot for `PetActionBar` or `PetMiniComposer` (`0` when closed).
    pub bottom_pt: u16,
    /// Horizontal center of Homie's avatar inside the window in logical points (locks Homie at 0px
    /// shift when docked to Left/Right edges or clamped near a monitor boundary).
    pub avatar_center_x_pt: u16,
}

impl PetStageEnvelope {
    /// Computes the exact single-source Box 1 (`pet`) envelope for `avatar_size` (`72..=160`),
    /// active bubble/tray occupancy, and horizontal screen-edge `dock_side`.
    #[must_use]
    pub fn compute(avatar_size: u16, input: PetStageInput, dock_side: PetDockSide) -> Self {
        let clamped = avatar_size.clamp(MIN_AVATAR_SIZE, MAX_AVATAR_SIZE);
        let tight_w = clamped + PET_AVATAR_WIDTH_PAD_PT;
        let avatar_slot_pt = clamped + PET_AVATAR_HEIGHT_PAD_PT;
        let top_pt = if input.has_bubble {
            PET_BUBBLE_TOP_PT
        } else {
            0
        };
        let (bottom_pt, tray_min_w) = match input.tray {
            PetTrayMode::Closed => (0, 0),
            PetTrayMode::Actions => (PET_ACTIONS_BOTTOM_PT, PET_ACTIONS_MIN_WIDTH_PT),
            PetTrayMode::Composer => (PET_COMPOSER_BOTTOM_PT, PET_COMPOSER_MIN_WIDTH_PT),
        };
        let bubble_min_w = if input.has_bubble {
            PET_BUBBLE_MIN_WIDTH_PT
        } else {
            0
        };
        let width_pt = tight_w.max(tray_min_w).max(bubble_min_w);
        let height_pt = top_pt + avatar_slot_pt + bottom_pt;
        let half_tight = tight_w / 2;
        let avatar_center_x_pt = match dock_side {
            PetDockSide::Left => half_tight,
            PetDockSide::Right => width_pt.saturating_sub(half_tight),
            PetDockSide::None => width_pt / 2,
        };
        Self {
            width_pt,
            height_pt,
            top_pt,
            avatar_slot_pt,
            bottom_pt,
            avatar_center_x_pt,
        }
    }
}
