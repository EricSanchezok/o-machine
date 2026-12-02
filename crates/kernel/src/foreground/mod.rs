// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Singleton Foreground mind projection, single-flight async compactor, and built-in capabilities.

mod builtins;
mod compactor;
mod context;
mod driver;

pub use compactor::{FOREGROUND_COMPACTION_KEY, ForegroundCompaction};

pub(crate) use builtins::build_kernel_builtins;
pub(crate) use compactor::{ForegroundCompactor, ForegroundCompactorInit};
pub(crate) use driver::{ForegroundDriver, ForegroundDriverInit};
