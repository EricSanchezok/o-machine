// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deadlock-free lexicographical `Resource` lease manager and `{arg}` lock template interpolation.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use proto::{SourceId, Value};
use tokio::sync::Notify;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::telemetry::RuntimeMetrics;

/// Scoped mutual-exclusion resource identifier ordered deterministically to prevent AB-BA deadlocks.
#[derive(Debug, Hash, Eq, PartialEq, Ord, PartialOrd, Clone)]
pub struct Resource {
    /// Owning capability node scope (`None` for cloud-local resources).
    pub scope: Option<SourceId>,
    /// Resolved lock key (e.g. `"desktop"`, `"repo:/srv/app"`).
    pub key: String,
}

/// Interpolates `{field}` placeholders in lock templates using top-level JSON object fields in `args`.
pub(super) fn interpolate_locks(templates: &[String], args: &Value) -> Vec<String> {
    let obj = args.as_object();
    templates
        .iter()
        .map(|tpl| {
            let Some(map) = obj else {
                return tpl.clone();
            };
            let mut resolved = String::with_capacity(tpl.len());
            let mut rest = tpl.as_str();
            while let Some(open) = rest.find('{') {
                resolved.push_str(&rest[..open]);
                let after_open = &rest[open + 1..];
                if let Some(close) = after_open.find('}') {
                    let key = &after_open[..close];
                    if let Some(val) = map.get(key) {
                        match val {
                            Value::String(s) => resolved.push_str(s),
                            Value::Number(n) => resolved.push_str(&n.to_string()),
                            Value::Bool(b) => resolved.push_str(if *b { "true" } else { "false" }),
                            _ => {
                                resolved.push('{');
                                resolved.push_str(key);
                                resolved.push('}');
                            }
                        }
                    } else {
                        resolved.push('{');
                        resolved.push_str(key);
                        resolved.push('}');
                    }
                    rest = &after_open[close + 1..];
                } else {
                    resolved.push('{');
                    resolved.push_str(after_open);
                    rest = "";
                }
            }
            resolved.push_str(rest);
            resolved
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LeaseHolder {
    invocation_id: u64,
    epoch: Option<u64>,
}

#[derive(Debug, Default)]
struct LeaseTable {
    held: BTreeMap<Resource, LeaseHolder>,
    next_invocation_id: u64,
}

/// Deadlock-free atomic batch lease coordinator where every acquisition owns a unique `invocation_id`.
#[derive(Debug, Default)]
pub(super) struct LeaseManager {
    inner: Arc<LeaseManagerInner>,
}

#[derive(Debug, Default)]
struct LeaseManagerInner {
    table: Mutex<LeaseTable>,
    notify: Notify,
    metrics: Arc<RuntimeMetrics>,
}

/// RAII guard that automatically releases acquired [`Resource`] leases when dropped.
#[derive(Debug)]
pub struct ResourceLease {
    inner: Option<Arc<LeaseManagerInner>>,
    resources: Vec<Resource>,
    invocation_id: u64,
}

impl Drop for ResourceLease {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        if self.resources.is_empty() {
            return;
        }
        let mut released_any = false;
        {
            let mut table = inner
                .table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for res in &self.resources {
                if table.held.get(res).map(|h| h.invocation_id) == Some(self.invocation_id) {
                    table.held.remove(res);
                    released_any = true;
                }
            }
            if released_any {
                inner.metrics.set_active_leases(table.held.len());
            }
        }
        if released_any {
            inner.notify.notify_waiters();
        }
    }
}

impl LeaseManager {
    /// Creates an empty [`LeaseManager`] reporting live lease counts into `metrics`.
    #[inline]
    pub(super) fn with_metrics(metrics: Arc<RuntimeMetrics>) -> Self {
        Self {
            inner: Arc::new(LeaseManagerInner {
                table: Mutex::new(LeaseTable::default()),
                notify: Notify::new(),
                metrics,
            }),
        }
    }

    /// Sorts and deduplicates `(scope, keys)`, then waits until all [`Resource`]s can be leased
    /// atomically under a unique `(invocation_id, epoch)` or `cancel` triggers.
    pub(super) async fn acquire(
        &self,
        scope: Option<&SourceId>,
        epoch: Option<u64>,
        keys: &[String],
        cancel: &CancelToken,
    ) -> Result<ResourceLease> {
        let ordered: BTreeSet<Resource> = keys
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .map(|k| Resource {
                scope: scope.cloned(),
                key: k.to_owned(),
            })
            .collect();

        if ordered.is_empty() {
            return Ok(ResourceLease {
                inner: None,
                resources: Vec::new(),
                invocation_id: 0,
            });
        }

        let invocation_id = {
            let mut table = self
                .inner
                .table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            table.next_invocation_id = table.next_invocation_id.saturating_add(1);
            table.next_invocation_id
        };

        loop {
            if cancel.is_cancelled() {
                return Err(KernelError::Cancelled);
            }

            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut table = self
                    .inner
                    .table
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);

                if ordered.iter().all(|res| !table.held.contains_key(res)) {
                    let mut acquired = Vec::with_capacity(ordered.len());
                    let holder = LeaseHolder {
                        invocation_id,
                        epoch,
                    };
                    for res in &ordered {
                        table.held.insert(res.clone(), holder);
                        acquired.push(res.clone());
                    }
                    self.inner.metrics.set_active_leases(table.held.len());
                    return Ok(ResourceLease {
                        inner: Some(Arc::clone(&self.inner)),
                        resources: acquired,
                        invocation_id,
                    });
                }
            }

            if cancel.run_until_cancelled(&mut notified).await.is_none() {
                return Err(KernelError::Cancelled);
            }
        }
    }

    /// Immediately releases only active leases held by a specific disconnected `(scope, epoch)`,
    /// never disturbing leases already acquired by a newer reconnected epoch of the same node.
    pub(super) fn release_remote_epoch(&self, scope: &SourceId, epoch: u64) -> usize {
        let removed = {
            let mut table = self
                .inner
                .table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = table.held.len();
            table.held.retain(|res, holder| {
                !(res.scope.as_ref() == Some(scope) && holder.epoch == Some(epoch))
            });
            let removed = before - table.held.len();
            if removed > 0 {
                self.inner.metrics.set_active_leases(table.held.len());
            }
            removed
        };
        if removed > 0 {
            self.inner.notify.notify_waiters();
        }
        removed
    }

    /// Returns the current number of held resource leases.
    pub(super) fn active_lease_count(&self) -> usize {
        self.inner
            .table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .len()
    }
}
