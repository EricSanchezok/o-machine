// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 8 (`window`): native OS window drag outcome and live tactile lift/magnet feedback DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contract::avatar::PetDockSide;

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
