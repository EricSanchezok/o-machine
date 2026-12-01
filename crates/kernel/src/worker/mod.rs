// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability execution, lexicographical `Resource` leases, and isolated background `WorkerPool`.

pub(crate) mod agent_loop;
mod lease;
pub(crate) mod pool;
mod registry;

pub use lease::Resource;
pub use pool::{Job, JobKind, JobOutcome, WorkerConfig, WorkerPool};
pub use registry::{Capability, CapabilityRegistry, CapabilitySession, InvokeContext};
