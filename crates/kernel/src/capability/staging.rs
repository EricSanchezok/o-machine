// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Scoped resource-footprint extraction (`R^res`, `W^res`), speculative execution mode,
//! private `Deferrable` side-effect staging buffer (`B_u`), and Agent-Native staged receipts.

use std::collections::BTreeSet;

use proto::capability::{CapabilityEffect, resolve_effect_resources, scope_resource};
use proto::{SourceId, Value};
use serde_json::json;

/// Execution discipline controlling whether `Deferrable` and `Immediate` capabilities run directly
/// or through speculative trajectory isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Execute every validated capability immediately (used by Bots and leased Foreground turns).
    Direct,
    /// Execute `ReadOnly` calls directly, buffer `Deferrable` calls into `StagedActionBuffer`,
    /// and pause atomically on `ImmediateBarrier` for `Immediate` calls.
    Speculative {
        /// Trajectory turn identifier used to derive deterministic flush idempotency keys.
        turn_id: u64,
    },
}

/// Scoped resource access footprint (`R^res`, `W^res`) resolved for a single capability call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceAccess {
    /// Sorted, deduplicated scoped read resource keys (`kernel:<res>` or `<source_id>:<res>`).
    pub reads: Vec<String>,
    /// Sorted, deduplicated scoped write resource keys (`kernel:<res>` or `<source_id>:<res>`).
    pub writes: Vec<String>,
}

impl ResourceAccess {
    /// Returns `true` when neither reads nor writes were recorded.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.reads.is_empty() && self.writes.is_empty()
    }
}

/// Resolves a capability's declarative [`CapabilityEffect`] patterns against concrete `args`
/// and namespaces every resource under its owning scope (`kernel:` or `<source_id>:`).
#[must_use]
pub fn resolve_scoped_access(
    scope: Option<&SourceId>,
    effect: &CapabilityEffect,
    args: &Value,
) -> ResourceAccess {
    let reads = resolve_effect_resources(effect.reads(), args)
        .into_iter()
        .map(|res| scope_resource(scope, &res))
        .collect();
    let writes = resolve_effect_resources(effect.writes(), args)
        .into_iter()
        .map(|res| scope_resource(scope, &res))
        .collect();
    ResourceAccess { reads, writes }
}

/// One `Deferrable` capability call buffered privately inside a speculative trajectory (`B_u`)
/// awaiting lease-guarded FIFO flush at commit or barrier transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedAction {
    /// Model-assigned `CapabilityCall::call_id` matching the recorded tool call.
    pub call_id: String,
    /// Fully qualified encoded capability name (`<group>__<name>` or built-in name).
    pub name: String,
    /// Validated JSON object arguments captured when the call was staged.
    pub args: Value,
    /// Deterministic per-call idempotency key (`traj:{turn_id}:call:{call_id}`) for safe retries.
    pub idempotency_key: String,
    /// Scoped resource footprint resolved from `effect` and `args`.
    pub access: ResourceAccess,
}

impl StagedAction {
    /// Constructs a [`StagedAction`] with a deterministic `traj:{turn_id}:call:{call_id}` key.
    #[must_use]
    pub fn new(
        turn_id: u64,
        call_id: String,
        name: String,
        args: Value,
        access: ResourceAccess,
    ) -> Self {
        let idempotency_key = format!("traj:{turn_id}:call:{call_id}");
        Self {
            call_id,
            name,
            args,
            idempotency_key,
            access,
        }
    }
}

/// Strict-FIFO private buffer holding `Deferrable` side effects staged by one speculative trajectory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StagedActionBuffer {
    actions: Vec<StagedAction>,
}

impl StagedActionBuffer {
    /// Appends one staged action at the tail of the FIFO buffer.
    pub fn push(&mut self, action: StagedAction) {
        self.actions.push(action);
    }

    /// Borrows all currently staged actions in FIFO order.
    #[inline]
    #[must_use]
    pub fn actions(&self) -> &[StagedAction] {
        &self.actions
    }

    /// Returns `true` when no staged actions are pending.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// Returns the number of currently staged actions.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// Removes every staged action whose `call_id` appears in `call_ids`, preserving FIFO order
    /// for both the remaining and pruned actions.
    pub fn prune_calls(&mut self, call_ids: &BTreeSet<String>) -> Vec<StagedAction> {
        if call_ids.is_empty() || self.actions.is_empty() {
            return Vec::new();
        }
        let mut kept = Vec::with_capacity(self.actions.len());
        let mut pruned = Vec::new();
        for action in self.actions.drain(..) {
            if call_ids.contains(&action.call_id) {
                pruned.push(action);
            } else {
                kept.push(action);
            }
        }
        self.actions = kept;
        pruned
    }

    /// Drains and returns all buffered actions in strict FIFO order.
    pub fn take_all(&mut self) -> Vec<StagedAction> {
        std::mem::take(&mut self.actions)
    }

    /// Discards all buffered actions without executing them.
    pub fn clear(&mut self) {
        self.actions.clear();
    }
}

/// Formats the Agent-Native flat JSON receipt returned to the model when a `Deferrable` call
/// is buffered during speculative execution.
///
/// Avoids internal concurrency jargon and never fabricates external IDs, while instructing
/// the model not to issue duplicate retry calls.
#[must_use]
pub fn format_staged_receipt(tool_name: &str) -> String {
    json!({
        "status": "staged",
        "tool": tool_name,
        "note": "Action queued to execute when this turn finishes; do not repeat this call."
    })
    .to_string()
}
