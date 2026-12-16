// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Copy-on-write, hot-pluggable [`HookRegistry`] supporting deterministic `(priority, owner, id)`
//! execution ordering, point-indexed snapshot lookup (`BTreeMap<HookPoint, Arc<[RegisteredHook]>>`),
//! and epoch-safe remote session teardown.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, RwLock};

use proto::SourceId;
use proto::hook::{
    HookFailurePolicy, HookMeta, HookPoint, HookSummary, MAX_HOOK_TIMEOUT_MS, is_valid_hook_id,
};

use crate::error::{KernelError, Result};
use crate::hook::Hook;
use crate::telemetry::RuntimeMetrics;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HookOwner {
    Local(String),
    Remote { source_id: SourceId, epoch: u64 },
}

impl HookOwner {
    pub(crate) fn label(&self) -> &str {
        match self {
            Self::Local(owner) => owner.as_str(),
            Self::Remote { source_id, .. } => source_id.as_str(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct RegisteredHook {
    pub(crate) owner: HookOwner,
    pub(crate) meta: HookMeta,
    pub(crate) hook: Arc<dyn Hook>,
}

#[derive(Default)]
struct HookRegistryState {
    entries: Vec<RegisteredHook>,
    by_point: BTreeMap<HookPoint, Arc<[RegisteredHook]>>,
}

impl HookRegistryState {
    fn rebuild_snapshots(&mut self) {
        self.entries.sort_by(|a, b| {
            a.meta
                .priority
                .cmp(&b.meta.priority)
                .then_with(|| a.owner.label().cmp(b.owner.label()))
                .then_with(|| a.meta.hook_id.cmp(&b.meta.hook_id))
        });
        let mut grouped: BTreeMap<HookPoint, Vec<RegisteredHook>> = BTreeMap::new();
        for entry in &self.entries {
            grouped
                .entry(entry.meta.point)
                .or_default()
                .push(entry.clone());
        }
        self.by_point = grouped
            .into_iter()
            .map(|(point, items)| (point, Arc::from(items)))
            .collect();
    }
}

/// Thread-safe, hot-pluggable registry of synchronous boundary hooks owned by `Kernel`.
#[derive(Default)]
pub struct HookRegistry {
    state: RwLock<HookRegistryState>,
    empty_snapshot: Arc<[RegisteredHook]>,
    metrics: Option<Arc<RuntimeMetrics>>,
}

impl std::fmt::Debug for HookRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len();
        f.debug_struct("HookRegistry")
            .field("hooks", &count)
            .finish_non_exhaustive()
    }
}

impl HookRegistry {
    /// Creates an empty [`HookRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty [`HookRegistry`] wired to live [`RuntimeMetrics`] counters.
    #[must_use]
    pub fn with_metrics(metrics: Arc<RuntimeMetrics>) -> Self {
        Self {
            metrics: Some(metrics),
            ..Self::default()
        }
    }

    #[inline]
    pub(crate) fn record_outcome(&self, is_error: bool) {
        if let Some(ref metrics) = self.metrics {
            metrics.record_hook_outcome(is_error);
        }
    }

    /// Registers an in-process local hook under `owner_id` (e.g. a host or built-in module).
    ///
    /// Local `owner_id` values may never use the reserved `"ext:"` prefix owned by out-of-process
    /// extensions, preventing local/remote owner collisions.
    pub fn register(
        &self,
        owner_id: impl Into<String>,
        meta: HookMeta,
        hook: Arc<dyn Hook>,
    ) -> Result<()> {
        let owner = owner_id.into();
        if owner.trim().is_empty() {
            return Err(KernelError::InvalidArgument(
                "hook owner_id must not be empty".to_owned(),
            ));
        }
        if owner.starts_with("ext:") {
            return Err(KernelError::InvalidArgument(format!(
                "local hook owner_id '{owner}' may not use reserved 'ext:' prefix"
            )));
        }
        self.insert(HookOwner::Local(owner), meta, hook)
    }

    /// Unregisters a single local hook by `(owner_id, hook_id)`, returning `true` when removed.
    pub fn unregister(&self, owner_id: &str, hook_id: &str) -> bool {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = state.entries.len();
        state.entries.retain(|e| {
            !(matches!(&e.owner, HookOwner::Local(o) if o == owner_id) && e.meta.hook_id == hook_id)
        });
        let removed = state.entries.len() < before;
        if removed {
            state.rebuild_snapshots();
        }
        removed
    }

    /// Atomically removes every remote hook bound to `(source_id, epoch)` on disconnect.
    pub(crate) fn unregister_remote_epoch(&self, source_id: &SourceId, epoch: u64) -> usize {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = state.entries.len();
        state.entries.retain(|e| {
            !matches!(
                &e.owner,
                HookOwner::Remote { source_id: s, epoch: ep } if s == source_id && *ep == epoch
            )
        });
        let removed = before.saturating_sub(state.entries.len());
        if removed > 0 {
            state.rebuild_snapshots();
        }
        removed
    }

    /// Pre-validates a batch of remote [`HookMeta`] registrations against syntax, intra-batch
    /// duplicates, and any colliding [`HookOwner::Local`] entries before mutating any registry.
    pub(crate) fn validate_remote_hooks(
        &self,
        source_id: &SourceId,
        hooks: &[HookMeta],
    ) -> Result<()> {
        let mut seen = HashSet::with_capacity(hooks.len());
        for meta in hooks {
            validate_hook_meta(meta)?;
            if !seen.insert(meta.hook_id.as_str()) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate remote hook_id '{}' in registration",
                    meta.hook_id
                )));
            }
        }
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for meta in hooks {
            let collides_local = state.entries.iter().any(|e| {
                matches!(&e.owner, HookOwner::Local(o) if o == source_id.as_str())
                    && e.meta.hook_id == meta.hook_id
            });
            if collides_local {
                return Err(KernelError::InvalidArgument(format!(
                    "remote hook '{}:{}' conflicts with an existing local hook",
                    source_id, meta.hook_id
                )));
            }
        }
        Ok(())
    }

    /// Atomically replaces every remote hook owned by `source_id` with `entries` under `epoch`.
    pub(crate) fn replace_remote_hooks(
        &self,
        source_id: &SourceId,
        epoch: u64,
        entries: Vec<(HookMeta, Arc<dyn Hook>)>,
    ) -> Result<()> {
        let mut seen = HashSet::with_capacity(entries.len());
        for (meta, _) in &entries {
            validate_hook_meta(meta)?;
            if !seen.insert(meta.hook_id.as_str()) {
                return Err(KernelError::InvalidArgument(format!(
                    "duplicate remote hook_id '{}' in registration",
                    meta.hook_id
                )));
            }
        }
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (meta, _) in &entries {
            let collides_local = state.entries.iter().any(|e| {
                matches!(&e.owner, HookOwner::Local(o) if o == source_id.as_str())
                    && e.meta.hook_id == meta.hook_id
            });
            if collides_local {
                return Err(KernelError::InvalidArgument(format!(
                    "remote hook '{}:{}' conflicts with an existing local hook",
                    source_id, meta.hook_id
                )));
            }
        }
        state.entries.retain(|e| {
            !matches!(
                &e.owner,
                HookOwner::Remote { source_id: s, .. } if s == source_id
            )
        });
        for (meta, hook) in entries {
            state.entries.push(RegisteredHook {
                owner: HookOwner::Remote {
                    source_id: source_id.clone(),
                    epoch,
                },
                meta,
                hook,
            });
        }
        state.rebuild_snapshots();
        Ok(())
    }

    /// Returns a diagnostic snapshot of all mounted hooks in deterministic execution order.
    #[must_use]
    pub fn list(&self) -> Vec<HookSummary> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .iter()
            .map(|e| HookSummary {
                owner: e.owner.label().to_owned(),
                meta: e.meta.clone(),
            })
            .collect()
    }

    /// Returns metadata of hooks active for an actor (`None` = Foreground, `Some(policy)` = Bot).
    #[must_use]
    pub(crate) fn list_for_actor(&self, policy: Option<&crate::store::BotPolicy>) -> Vec<HookMeta> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .iter()
            .filter(|e| match e.meta.point {
                HookPoint::BeforeInput => policy.is_none(),
                HookPoint::BeforeInfer => policy
                    .is_none_or(|p| p.allows_before_infer_hook(e.owner.label(), &e.meta.hook_id)),
                HookPoint::BeforeCapability | HookPoint::AfterCapability => true,
            })
            .map(|e| e.meta.clone())
            .collect()
    }

    pub(crate) fn snapshot_for(&self, point: HookPoint) -> Arc<[RegisteredHook]> {
        let state = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .by_point
            .get(&point)
            .map_or_else(|| Arc::clone(&self.empty_snapshot), Arc::clone)
    }

    fn insert(&self, owner: HookOwner, meta: HookMeta, hook: Arc<dyn Hook>) -> Result<()> {
        validate_hook_meta(&meta)?;
        let mut state = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let duplicate = state
            .entries
            .iter()
            .any(|e| e.owner.label() == owner.label() && e.meta.hook_id == meta.hook_id);
        if duplicate {
            return Err(KernelError::InvalidArgument(format!(
                "hook '{}:{}' is already registered",
                owner.label(),
                meta.hook_id
            )));
        }
        state.entries.push(RegisteredHook { owner, meta, hook });
        state.rebuild_snapshots();
        Ok(())
    }
}

fn validate_hook_meta(meta: &HookMeta) -> Result<()> {
    if !is_valid_hook_id(&meta.hook_id) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid hook_id '{}' (expected 1..=64 lowercase ASCII [a-z0-9_.-])",
            meta.hook_id
        )));
    }
    if meta.timeout_ms == 0 || meta.timeout_ms > MAX_HOOK_TIMEOUT_MS {
        return Err(KernelError::InvalidArgument(format!(
            "hook '{}' timeout_ms must be in 1..={MAX_HOOK_TIMEOUT_MS}",
            meta.hook_id
        )));
    }
    if meta.point == HookPoint::BeforeInfer && meta.on_error == HookFailurePolicy::FailClosed {
        return Err(KernelError::InvalidArgument(format!(
            "hook '{}': before_infer hooks must use fail_open policy",
            meta.hook_id
        )));
    }
    if meta.allow_heartbeat && meta.point != HookPoint::BeforeCapability {
        return Err(KernelError::InvalidArgument(format!(
            "hook '{}': allow_heartbeat is only permitted on before_capability hooks",
            meta.hook_id
        )));
    }
    Ok(())
}
