// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Singleton Foreground mind projection, compaction, static prompt composition, two-tier
//! semantic commutativity arbitration, and concurrent trajectory coordinator.

mod commutativity;
mod compactor;
mod context;
mod coordinator;
mod prompt;
mod trajectory;
mod worker;

pub use commutativity::{
    ArrivalVerdict, CommutativityArbiter, DEFAULT_ARBITER_TIMEOUT, MAX_VALIDATION_COMMITS,
    ParsedArrivalResponse, ParsedValidationResponse, StagedActionDigest, Tier1ValidationVerdict,
    TrajectoryFootprint, ValidationVerdict, check_tier1_validation, parse_arrival_response,
    parse_validation_response,
};
pub use compactor::{FOREGROUND_COMPACTION_KEY, ForegroundCompaction};
pub use context::ForegroundHistorySnapshot;
pub use trajectory::{CoalescedDelta, CommitBatch, SpeculativeTrajectory, TrajectoryEntry};

pub(crate) use compactor::{ForegroundCompactor, ForegroundCompactorInit};
pub(crate) use context::{
    ForegroundInspectDeps, compact_foreground_locked, inspect_foreground_context,
    inspect_foreground_surface,
};
pub(crate) use coordinator::{
    ForegroundDataPlane, ForegroundTurnGuard, TrajectoryCoordinator, TrajectoryCoordinatorInit,
};
