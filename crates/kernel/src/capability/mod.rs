// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability group registry, Stage-1 exposure gates, lexicographical `Resource` leases,
//! sliding `Heartbeat` watchdogs, `StuckDetector`, and single-step concurrent `execute_batch`.

mod executor;
mod guard;
mod lease;
mod offload;
mod registry;
mod staging;
mod validate;

pub use guard::{Heartbeat, ObservedCall, RunBudget, StuckDetector, StuckVerdict};
pub use lease::{Resource, ResourceLease};
pub use proto::CapabilityOutput;
pub use registry::{
    Caller, Capability, CapabilityGroupMeta, CapabilityRegistry, GroupClaim, GroupInstructions,
    InvokeContext,
};
pub use staging::{
    ExecutionMode, ResourceAccess, StagedAction, StagedActionBuffer, format_staged_receipt,
    resolve_scoped_access,
};

pub(crate) use executor::{
    BatchCallOutcome, BatchDeps, BatchOutcome, CallSignals, execute_batch, execute_bot_capability,
    execute_staged_action,
};
pub(crate) use guard::BudgetTracker;
pub(crate) use offload::ReadBlobCapability;
pub(crate) use registry::{MissingGroupPrerequisite, RemoteCapabilityGroup};
pub(crate) use validate::{format_detached, suggest_similar_names};
