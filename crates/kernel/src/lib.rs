// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure cloud-authoritative microkernel for O-Machine.
//!
//! Subdomains form a strict one-way acyclic dependency graph:
//! `store` & `telemetry` & `oracle` <- `hook` & `signal` & `skill` <- `capability` <- `runtime` <- `bot` <- `foreground` <- `gateway` <- `kernel`.

mod builtins;
mod cancel;
mod clock;
mod error;
mod kernel;
mod text;

pub mod bot;
pub mod capability;
pub mod foreground;
pub mod gateway;
pub mod hook;
pub mod identity;
pub mod oracle;
pub mod runtime;
pub mod signal;
pub mod skill;
pub mod store;
pub mod telemetry;

pub use cancel::{CancelGuard, CancelToken, Heartbeat};
pub use clock::{Clock, ManualClock, SystemClock};
pub use error::{KernelError, OracleErrorKind, RecoveryClass, Result, StoreErrorKind};
pub use kernel::{Kernel, KernelConfig, KernelDeps};
