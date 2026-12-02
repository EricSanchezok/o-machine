// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability execution, lexicographical `Resource` leases, long-horizon guardrails, and `WorkerPool`.

mod guard;
mod job;
mod lease;
mod offload;
mod pool;
mod registry;
mod turn;

pub use guard::{Heartbeat, JobBudget};
pub use job::{Job, JobKind, JobOutcome, WorkerConfig};
pub use lease::{Resource, ResourceLease};
pub use pool::WorkerPool;
pub use registry::{Capability, CapabilityRegistry, CapabilitySession, InvokeContext};

pub(crate) use offload::ReadBlobCapability;
pub(crate) use pool::{JobFinishCallback, WorkerPoolInit};
pub(crate) use turn::{TurnOutcome, TurnParams, execute_turn};
