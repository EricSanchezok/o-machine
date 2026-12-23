// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 8 (`window`): native OS window drag outcome, immutable tight Pet geometry, and
//! zero-flicker companion satellite window (`pet-tray` / `pet-bubble`) placement & overlay state.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contract::avatar::PetDockSide;
use crate::contract::settings::{MAX_AVATAR_SIZE, MIN_AVATAR_SIZE};

/// Horizontal breathing room added around `avatar_size` for antenna tilt, lift scale, and orbiting bots.
pub const PET_AVATAR_WIDTH_PAD_PT: u16 = 32;
/// Vertical breathing room added around `avatar_size` for lift (`y: -7, scale: 1.06`) and shadow.
pub const PET_AVATAR_HEIGHT_PAD_PT: u16 = 28;
/// Fixed logical width of the `pet-tray` companion window (`PetActionBar` & `PetMiniComposer`).
pub const PET_TRAY_WIDTH_PT: u16 = 312;
/// Fixed logical height of the `pet-tray` companion window (accommodates composer + attachments + error + shadow).
pub const PET_TRAY_HEIGHT_PT: u16 = 124;
/// Fixed logical width of the `pet-bubble` companion window (`324pt` card + `24pt` shadow margins).
pub const PET_BUBBLE_WIDTH_PT: u16 = 348;
/// Fixed logical height of the `pet-bubble` companion window (thinking pill + 5-card stack + pointer beads).
pub const PET_BUBBLE_HEIGHT_PT: u16 = 308;

/// Computes the exact immutable tight logical `(width_pt, height_pt)` of Box 1 (`pet`) for
/// `avatar_size` (`72..=160`), default `(140, 136)` at `108px`.
#[must_use]
pub fn pet_tight_size_pt(avatar_size: u16) -> (u16, u16) {
    let clamped = avatar_size.clamp(MIN_AVATAR_SIZE, MAX_AVATAR_SIZE);
    (
        clamped + PET_AVATAR_WIDTH_PAD_PT,
        clamped + PET_AVATAR_HEIGHT_PAD_PT,
    )
}

/// Request options for opening a native OS directory picker (`homie_window_pick_directory`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WindowPickDirectoryInput {
    /// Optional native dialog window title.
    pub title: Option<String>,
    /// Optional starting directory hint when the folder exists.
    pub default_path: Option<String>,
}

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
    /// `true` while Box 2 (`panel`) is frontmost relative to external apps, including the focus grace period.
    pub open: bool,
}

/// Active mode rendered inside the `pet-tray` satellite window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PetTrayMode {
    /// Tray closed (`pet-tray` hidden -> 0px desktop hitbox).
    #[default]
    Closed,
    /// Four floating droplet action orbs (`PetActionBar`).
    Actions,
    /// Inline quick-chat capsule (`PetMiniComposer`).
    Composer,
}

/// Horizontal inward alignment of a satellite window relative to Homie's stationary body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PetOverlayAlign {
    /// Flush against the left monitor edge; content fans rightward.
    Left,
    /// Centered over/under Homie's body.
    #[default]
    Center,
    /// Flush against the right monitor edge; content fans leftward.
    Right,
}

/// Vertical placement of `pet-tray` relative to Homie's stationary body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PetTrayPlacement {
    /// Default placement directly beneath Homie's chin.
    #[default]
    Below,
    /// Automatic upward flip when Homie sits too close to the bottom monitor edge / Dock.
    Above,
}

/// Adaptive quadrant-aware placement of `pet-bubble` relative to Homie's stationary body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PetBubblePlacement {
    /// Default placement directly above Homie's head (pointer beads point down to antenna).
    #[default]
    Above,
    /// Wing placement on Homie's left when headroom above is insufficient (pointer beads point right).
    Left,
    /// Wing placement on Homie's right when headroom above is insufficient (pointer beads point left).
    Right,
    /// Ultra-narrow fallback directly beneath Homie when neither above nor either wing fits.
    Below,
}

/// Companion overlay satellite window identifier managed by the desktop host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PetSatelliteKind {
    /// Bottom/flipped action bar & mini-composer satellite (`pet-tray`).
    Tray,
    /// Top speech bubble card-stack satellite (`pet-bubble`).
    Bubble,
}

/// Single-source-of-truth transient overlay state owned by the desktop host and broadcast
/// identically to `pet`, `pet-tray`, and `pet-bubble` via `EVENT_WINDOW_PET_OVERLAY`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PetOverlayState {
    /// Active bottom tray mode (`closed` | `actions` | `composer`).
    pub tray: PetTrayMode,
    /// Vertical placement of `pet-tray` (`below` normally, `above` when pinned to bottom edge).
    pub tray_placement: PetTrayPlacement,
    /// Adaptive placement side of `pet-bubble` (`above` normally, `left`/`right` near top, `below` fallback).
    pub bubble_placement: PetBubblePlacement,
    /// `true` when incoming bubbles have folded into Homie's shoulder unread badge (`15s` SMS rule).
    pub bubble_folded: bool,
    /// `true` while `pet-bubble` is actively visible (clears immediately on drag start to prevent stale frames).
    pub bubble_visible: bool,
    /// Staged Domain 11 upload IDs (`upl_<seq>`) queued for `PetMiniComposer` via Pet drop or picker.
    pub staged_upload_ids: Vec<String>,
    /// Horizontal center of Homie's body inside `pet-tray` (`0..=PET_TRAY_WIDTH_PT`).
    pub tray_anchor_x_pt: u16,
    /// Horizontal center of Homie's body inside `pet-bubble` (`0..=PET_BUBBLE_WIDTH_PT`).
    pub bubble_anchor_x_pt: u16,
    /// Vertical center of Homie's face inside `pet-bubble` (`0..=PET_BUBBLE_HEIGHT_PT`, used in wing mode).
    pub bubble_anchor_y_pt: u16,
    /// Horizontal alignment of `PetActionBar` / `PetMiniComposer` inside `pet-tray`.
    pub tray_align: PetOverlayAlign,
    /// Horizontal alignment of `PetBubble` card stack inside `pet-bubble`.
    pub bubble_align: PetOverlayAlign,
}

impl Default for PetOverlayState {
    fn default() -> Self {
        Self {
            tray: PetTrayMode::Closed,
            tray_placement: PetTrayPlacement::Below,
            bubble_placement: PetBubblePlacement::Above,
            bubble_folded: false,
            bubble_visible: false,
            staged_upload_ids: Vec::new(),
            tray_anchor_x_pt: PET_TRAY_WIDTH_PT / 2,
            bubble_anchor_x_pt: PET_BUBBLE_WIDTH_PT / 2,
            bubble_anchor_y_pt: PET_BUBBLE_HEIGHT_PT / 2,
            tray_align: PetOverlayAlign::Center,
            bubble_align: PetOverlayAlign::Center,
        }
    }
}

/// Logical desktop monitor work area rectangle in points (`x` right, `y` down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DesktopWorkArea {
    /// Inclusive left edge of usable work area.
    pub left: f64,
    /// Inclusive top edge of usable work area (below macOS menu bar).
    pub top: f64,
    /// Exclusive right edge of usable work area.
    pub right: f64,
    /// Exclusive bottom edge of usable work area (above macOS Dock).
    pub bottom: f64,
}

/// Logical desktop bounding box of Box 1 (`pet`) in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PetBodyRect {
    /// Top-left logical X coordinate on desktop.
    pub x: f64,
    /// Top-left logical Y coordinate on desktop.
    pub y: f64,
    /// Logical width (`avatar_size + 32`).
    pub width: f64,
    /// Logical height (`avatar_size + 28`).
    pub height: f64,
}

/// Deterministic desktop placement for one companion satellite window (`pet-tray` or `pet-bubble`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PetSatellitePlacement<P = PetTrayPlacement> {
    /// Target top-left logical X coordinate of the satellite window.
    pub x: f64,
    /// Target top-left logical Y coordinate of the satellite window.
    pub y: f64,
    /// Horizontal offset of Homie's avatar center inside the satellite window (`0..=sat_w`).
    pub anchor_x_pt: u16,
    /// Vertical offset of Homie's avatar center inside the satellite window (`0..=sat_h`).
    pub anchor_y_pt: u16,
    /// Derived inward horizontal alignment (`left` / `center` / `right`).
    pub align: PetOverlayAlign,
    /// Resolved placement side (`PetTrayPlacement` for `pet-tray`, `PetBubblePlacement` for `pet-bubble`).
    pub placement: P,
}

fn compute_horizontal_satellite_anchor(
    pet: PetBodyRect,
    area: DesktopWorkArea,
    dock_side: PetDockSide,
    sat_w: u16,
) -> (f64, u16, PetOverlayAlign) {
    let sat_w_f = f64::from(sat_w);
    let max_x = (area.right - sat_w_f).max(area.left);
    let pet_cx = pet.x + pet.width * 0.5;
    let x = match dock_side {
        PetDockSide::Left => area.left,
        PetDockSide::Right => max_x,
        PetDockSide::None => (pet_cx - sat_w_f * 0.5).clamp(area.left, max_x),
    };
    let raw_anchor = (pet_cx - x).clamp(16.0, (sat_w_f - 16.0).max(16.0));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let anchor_x_pt = raw_anchor.round() as u16;
    let align = match dock_side {
        PetDockSide::Left => PetOverlayAlign::Left,
        PetDockSide::Right => PetOverlayAlign::Right,
        PetDockSide::None => {
            if f64::from(anchor_x_pt) < sat_w_f * 0.42 {
                PetOverlayAlign::Left
            } else if f64::from(anchor_x_pt) > sat_w_f * 0.58 {
                PetOverlayAlign::Right
            } else {
                PetOverlayAlign::Center
            }
        }
    };
    (x.round(), anchor_x_pt, align)
}

impl PetSatellitePlacement<PetTrayPlacement> {
    /// Computes `pet-tray`'s desktop position directly below `pet` (flipping cleanly above `pet`
    /// when fewer than [`PET_TRAY_HEIGHT_PT`] points remain above the bottom monitor edge).
    #[must_use]
    pub fn compute_tray(pet: PetBodyRect, area: DesktopWorkArea, dock_side: PetDockSide) -> Self {
        let (x, anchor_x_pt, align) =
            compute_horizontal_satellite_anchor(pet, area, dock_side, PET_TRAY_WIDTH_PT);
        let tray_h = f64::from(PET_TRAY_HEIGHT_PT);
        let below_y = pet.y + pet.height;
        let max_y = (area.bottom - tray_h).max(area.top);
        let (y, placement) = if below_y + tray_h <= area.bottom {
            (below_y.clamp(area.top, max_y), PetTrayPlacement::Below)
        } else {
            (
                (pet.y - tray_h).clamp(area.top, max_y),
                PetTrayPlacement::Above,
            )
        };
        Self {
            x,
            y: y.round(),
            anchor_x_pt,
            anchor_y_pt: PET_TRAY_HEIGHT_PT / 2,
            align,
            placement,
        }
    }
}

impl PetSatellitePlacement<PetBubblePlacement> {
    /// Computes `pet-bubble`'s quadrant-aware desktop position so it never covers `pet`:
    /// - Keeps classic [`PetBubblePlacement::Above`] whenever `pet.y - area.top >= PET_BUBBLE_HEIGHT_PT`.
    /// - Near the top edge, switches cleanly to comic-style wing placement ([`PetBubblePlacement::Left`]
    ///   or [`PetBubblePlacement::Right`]) on whichever horizontal side has room (respecting dock side),
    ///   forming a non-overlapping L-shape with `pet-tray`.
    /// - Falls back to [`PetBubblePlacement::Below`] only on ultra-narrow displays where neither wing fits.
    #[must_use]
    pub fn compute_bubble(pet: PetBodyRect, area: DesktopWorkArea, dock_side: PetDockSide) -> Self {
        let bubble_w = f64::from(PET_BUBBLE_WIDTH_PT);
        let bubble_h = f64::from(PET_BUBBLE_HEIGHT_PT);
        let max_x = (area.right - bubble_w).max(area.left);
        let max_y = (area.bottom - bubble_h).max(area.top);
        let space_above = pet.y - area.top;

        if space_above >= bubble_h {
            let (x, anchor_x_pt, align) =
                compute_horizontal_satellite_anchor(pet, area, dock_side, PET_BUBBLE_WIDTH_PT);
            let y = (pet.y - bubble_h).clamp(area.top, max_y);
            return Self {
                x,
                y: y.round(),
                anchor_x_pt,
                anchor_y_pt: PET_BUBBLE_HEIGHT_PT / 2,
                align,
                placement: PetBubblePlacement::Above,
            };
        }

        let space_left = (pet.x - area.left).max(0.0);
        let space_right = (area.right - (pet.x + pet.width)).max(0.0);
        let can_left = space_left >= bubble_w;
        let can_right = space_right >= bubble_w;

        let wing = match dock_side {
            PetDockSide::Right if can_left => Some(PetBubblePlacement::Left),
            PetDockSide::Left if can_right => Some(PetBubblePlacement::Right),
            _ if can_left && can_right => Some(if space_left >= space_right {
                PetBubblePlacement::Left
            } else {
                PetBubblePlacement::Right
            }),
            _ if can_left => Some(PetBubblePlacement::Left),
            _ if can_right => Some(PetBubblePlacement::Right),
            _ => None,
        };

        if let Some(side) = wing {
            let (x, align) = match side {
                PetBubblePlacement::Left => (
                    (pet.x - bubble_w).clamp(area.left, max_x),
                    PetOverlayAlign::Right,
                ),
                PetBubblePlacement::Right => (
                    (pet.x + pet.width).clamp(area.left, max_x),
                    PetOverlayAlign::Left,
                ),
                PetBubblePlacement::Above | PetBubblePlacement::Below => {
                    (area.left, PetOverlayAlign::Center)
                }
            };
            let y = (pet.y - 8.0).clamp(area.top, max_y);
            let pet_cy = pet.y + pet.height * 0.5;
            let raw_anchor_y = (pet_cy - y).clamp(36.0, (bubble_h - 36.0).max(36.0));
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let anchor_y_pt = raw_anchor_y.round() as u16;
            return Self {
                x: x.round(),
                y: y.round(),
                anchor_x_pt: PET_BUBBLE_WIDTH_PT / 2,
                anchor_y_pt,
                align,
                placement: side,
            };
        }

        let (x, anchor_x_pt, align) =
            compute_horizontal_satellite_anchor(pet, area, dock_side, PET_BUBBLE_WIDTH_PT);
        let y = (pet.y + pet.height).clamp(area.top, max_y);
        Self {
            x,
            y: y.round(),
            anchor_x_pt,
            anchor_y_pt: PET_BUBBLE_HEIGHT_PT / 2,
            align,
            placement: PetBubblePlacement::Below,
        }
    }
}
