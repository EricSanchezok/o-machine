// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure cloud-authoritative microkernel for O-Machine.
//!
//! Subdomains form a strict one-way acyclic dependency graph:
//! `store` & `telemetry` <- `oracle` <- `worker` <- `engine`.

pub mod cancel;
pub mod engine;
pub mod error;
pub mod oracle;
pub mod store;
pub mod telemetry;
pub mod worker;

pub use cancel::CancelToken;
pub use engine::{Kernel, KernelConfig, KernelDeps};
pub use error::{KernelError, Result};
