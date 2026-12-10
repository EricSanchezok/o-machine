// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain 8 (`window`): native OS window drag and click-vs-hold outcome contracts.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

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
