// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability execution, lexicographical `Resource` leases, and isolated background `WorkerPool`.

pub mod lease;
pub mod pool;
pub mod registry;
pub mod runner;

pub use lease::{LeaseGuard, LeaseManager, Resource, interpolate_locks};
pub use pool::{
    Job, JobFinishCallback, JobKind, JobOutcome, RUNNING_JOB_PREFIX, SpawnedJob, WorkerConfig,
    WorkerPool, WorkerPoolDeps,
};
pub use registry::{Capability, CapabilityRegistry, InvokeContext, RemoteNodeSession};
pub use runner::{
    ReadBlobCapability, TurnLoopParams, TurnOutcome, offload_oversized_parts, run_turn_loop,
};
