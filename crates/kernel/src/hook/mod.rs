// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Upcall #2 (`Hook`): hot-pluggable synchronous boundary interception across the four immutable
//! topological crossings of the Oracle Machine (`BeforeInput`, `BeforeInfer`, `BeforeCapability`,
//! `AfterCapability`).

mod registry;
mod runner;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use proto::hook::{HookInput, HookOutput};

use crate::cancel::{CancelToken, Heartbeat};
use crate::error::Result;

pub use proto::Actor;
pub use proto::hook::{
    AfterCapabilityOutput, AfterCapabilityPayload, BeforeCapabilityPayload,
    BeforeCapabilityVerdict, BeforeInferOutput, BeforeInferPayload, BeforeInputPayload,
    BeforeInputVerdict, HookFailurePolicy, HookMeta, HookPoint, HookSummary,
};
pub use registry::HookRegistry;

pub(crate) use runner::{
    AfterCapabilityOutcome, BeforeCapabilityOutcome, BeforeInferParams, run_after_capability,
    run_before_capability, run_before_infer, run_before_input,
};

/// Shared zero-allocation empty `Bot.labels` map for Foreground and non-Bot hook invocations.
pub(crate) fn empty_bot_labels() -> &'static Arc<BTreeMap<String, String>> {
    static EMPTY: OnceLock<Arc<BTreeMap<String, String>>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(BTreeMap::new()))
}

/// Execution context passed to [`Hook::call`], mirroring [`crate::capability::InvokeContext`].
#[derive(Clone)]
pub struct HookContext {
    /// Cooperative cancellation token fired on turn abort, preemption, or hook timeout.
    pub cancel: CancelToken,
    /// Liveness handle resetting the sliding idle timeout when `HookMeta::allow_heartbeat` is set.
    pub heartbeat: Heartbeat,
    /// Authoritative read-only `Bot.labels` snapshot when triggered inside a specialist `Bot` turn
    /// (empty map for Foreground or external `BeforeInput` hooks).
    pub bot_labels: Arc<BTreeMap<String, String>>,
}

impl HookContext {
    /// Creates a [`HookContext`] with a fresh [`Heartbeat`] handle and empty `bot_labels`.
    #[must_use]
    pub fn new(cancel: CancelToken) -> Self {
        Self {
            cancel,
            heartbeat: Heartbeat::new(),
            bot_labels: Arc::clone(empty_bot_labels()),
        }
    }

    /// Attaches the invoking specialist `Bot`'s authoritative read-only coordinate labels.
    #[must_use]
    pub fn with_bot_labels(mut self, labels: Arc<BTreeMap<String, String>>) -> Self {
        self.bot_labels = labels;
        self
    }
}

impl std::fmt::Debug for HookContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookContext")
            .field("cancelled", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

/// Universal synchronous boundary hook interface shared by local extensions and cross-process
/// `RemoteHook` bridges.
///
/// Mirrors [`crate::capability::Capability::invoke`] and [`crate::gateway::ControlNamespace::handle`]
/// with a single typed async method isomorphic to wire `HookInvoke` / `HookResult` frames.
#[async_trait]
pub trait Hook: Send + Sync {
    /// Processes a boundary checkpoint `input` and returns the matching [`HookOutput`] variant.
    async fn call(&self, input: HookInput, ctx: HookContext) -> Result<HookOutput>;
}
