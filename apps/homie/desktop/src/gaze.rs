// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Placeholder low-frequency cursor gaze sampler (Phase 1 implementation seam).

/// Initializes the Phase 0 cursor gaze placeholder without spawning background OS pollers.
pub fn init_placeholder() {
    tracing::debug!("homie cursor gaze sampler standing by (Phase 0 placeholder)");
}
