// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Context occupancy without summaries, model inputs or tool output.

use proto::TimelineContextSnapshot;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextOccupancy {
    pub usage_percent: Option<u8>,
    pub has_compacted_history: bool,
}

impl From<&TimelineContextSnapshot> for ContextOccupancy {
    fn from(snapshot: &TimelineContextSnapshot) -> Self {
        Self {
            usage_percent: snapshot.usage_pct,
            has_compacted_history: snapshot.compacted_through_id != 0,
        }
    }
}
