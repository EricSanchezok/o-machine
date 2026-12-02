// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability execution, lexicographical `Resource` leases, long-horizon guardrails, and `WorkerPool`.

pub(crate) mod guard;
mod lease;
pub(crate) mod offload;
pub(crate) mod pool;
mod registry;
pub(crate) mod turn;

pub use guard::{Heartbeat, JobBudget};
pub use lease::Resource;
pub use pool::{Job, JobKind, JobOutcome, WorkerConfig, WorkerPool};
pub use registry::{Capability, CapabilityRegistry, CapabilitySession, InvokeContext};
