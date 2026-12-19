// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Explicit turn targets for the SDK Control Plane. No request here represents a global abort.

use super::{identifiers::TurnId, machine::SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum CancellationScope {
    Trajectory { turn_id: TurnId },
    ActiveChannelTrajectories,
}

/// The adapter dispatches one targeted timeline cancellation per turn and observes completion separately.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct CancellationPlan {
    pub session_id: SessionId,
    pub turn_ids: Vec<TurnId>,
}
