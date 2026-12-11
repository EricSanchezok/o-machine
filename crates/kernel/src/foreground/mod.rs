// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Singleton Foreground mind projection, compaction, static prompt composition, and turn driver.

mod compactor;
mod context;
mod driver;
mod prompt;
mod trajectory;

pub use compactor::{FOREGROUND_COMPACTION_KEY, ForegroundCompaction};
pub use context::ForegroundHistorySnapshot;
pub use trajectory::{CommitBatch, SpeculativeTrajectory, TrajectoryEntry};

pub(crate) use compactor::{ForegroundCompactor, ForegroundCompactorInit};
pub(crate) use context::{
    ForegroundInspectDeps, compact_foreground_locked, inspect_foreground_context,
    inspect_foreground_surface,
};
pub(crate) use driver::{
    ForegroundDataPlane, ForegroundDriver, ForegroundDriverInit, ForegroundTurnGuard,
};
