// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deadlock-free lexicographical `Resource` lease manager and `{arg}` lock template interpolation.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use proto::{JobId, SourceId, Value};
use tokio::sync::Notify;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::telemetry::RuntimeMetrics;

/// Scoped mutual-exclusion resource identifier ordered deterministically to prevent AB-BA deadlocks.
#[derive(Debug, Hash, Eq, PartialEq, Ord, PartialOrd, Clone)]
pub struct Resource {
    /// Owning capability scope (`None` for cloud-global resources).
    pub scope: Option<SourceId>,
    /// Resolved local lock key (e.g. `"desktop"`, `"repo:/srv/app"`).
    pub key: String,
}

/// Interpolates `{field}` placeholders in lock templates using top-level JSON object fields in `args`.
pub(crate) fn interpolate_locks(templates: &[String], args: &Value) -> Vec<String> {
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

/// Owner identity of an active [`Resource`] lease.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LeaseHolder {
    /// Held by a specific background job (reentrant across steps within the same job if needed).
    Job(JobId),
    /// Held by a foreground or anonymous invocation with a unique token ID.
    Invocation(u64),
}

#[derive(Debug, Default)]
struct LeaseTable {
    held: BTreeMap<Resource, LeaseHolder>,
    next_invocation_id: u64,
}

/// Deadlock-free atomic batch lease coordinator.
#[derive(Debug, Default)]
pub(crate) struct LeaseManager {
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
pub(crate) struct LeaseGuard {
    inner: Option<Arc<LeaseManagerInner>>,
    resources: Vec<Resource>,
    holder: LeaseHolder,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        if self.resources.is_empty() {
            return;
        }
        let mut released_any = false;
        if let Ok(mut table) = inner.table.lock() {
            for res in &self.resources {
                if table.held.get(res) == Some(&self.holder) {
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
    /// Creates an empty [`LeaseManager`] with standalone metrics.
    #[cfg(test)]
    #[inline]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Creates an empty [`LeaseManager`] reporting live lease counts into `metrics`.
    #[inline]
    pub(crate) fn with_metrics(metrics: Arc<RuntimeMetrics>) -> Self {
        Self {
            inner: Arc::new(LeaseManagerInner {
                table: Mutex::new(LeaseTable::default()),
                notify: Notify::new(),
                metrics,
            }),
        }
    }

    /// Sorts and deduplicates `(scope, keys)`, then waits until all [`Resource`]s can be leased
    /// atomically or `cancel` triggers.
    pub(crate) async fn acquire(
        &self,
        scope: Option<&SourceId>,
        keys: &[String],
        job_id: Option<&JobId>,
        cancel: &CancelToken,
    ) -> Result<LeaseGuard> {
        let ordered: BTreeSet<Resource> = keys
            .iter()
            .filter(|k| !k.trim().is_empty())
            .map(|k| Resource {
                scope: scope.cloned(),
                key: k.clone(),
            })
            .collect();

        if ordered.is_empty() {
            return Ok(LeaseGuard {
                inner: None,
                resources: Vec::new(),
                holder: LeaseHolder::Invocation(0),
            });
        }

        let holder = if let Some(id) = job_id {
            LeaseHolder::Job(id.clone())
        } else {
            let mut table = self
                .inner
                .table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            table.next_invocation_id += 1;
            LeaseHolder::Invocation(table.next_invocation_id)
        };

        loop {
            if cancel.is_cancelled() {
                return Err(KernelError::Cancelled);
            }

            // Enable notification before inspecting the lock table to prevent lost wakeups.
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut table = self
                    .inner
                    .table
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);

                let can_acquire = ordered.iter().all(|res| match table.held.get(res) {
                    None => true,
                    Some(existing) => existing == &holder,
                });

                if can_acquire {
                    let mut newly_acquired = Vec::with_capacity(ordered.len());
                    for res in &ordered {
                        if !table.held.contains_key(res) {
                            table.held.insert(res.clone(), holder.clone());
                            newly_acquired.push(res.clone());
                        }
                    }
                    if !newly_acquired.is_empty() {
                        self.inner.metrics.set_active_leases(table.held.len());
                    }
                    return Ok(LeaseGuard {
                        inner: Some(Arc::clone(&self.inner)),
                        resources: newly_acquired,
                        holder,
                    });
                }
            }

            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(KernelError::Cancelled),
                () = &mut notified => {}
            }
        }
    }

    /// Immediately releases all active leases belonging to a disconnected remote `scope`.
    pub(crate) fn release_scope(&self, scope: &SourceId) -> usize {
        let removed = {
            let mut table = self
                .inner
                .table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = table.held.len();
            table
                .held
                .retain(|res, _| res.scope.as_ref() != Some(scope));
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
    pub(crate) fn active_lease_count(&self) -> usize {
        self.inner
            .table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .len()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use proto::SourceId;
    use serde_json::json;

    use super::{LeaseManager, interpolate_locks};
    use crate::cancel::CancelToken;
    use crate::error::KernelError;

    #[test]
    fn interpolates_lock_templates_from_json_args() {
        let templates = vec![
            "desktop".to_owned(),
            "repo:{path}".to_owned(),
            "port:{port}".to_owned(),
        ];
        let args = json!({ "path": "/srv/omachine", "port": 8080 });
        assert_eq!(
            interpolate_locks(&templates, &args),
            vec!["desktop", "repo:/srv/omachine", "port:8080"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prevents_abba_deadlock_and_respects_cancellation() {
        let manager = Arc::new(LeaseManager::new());
        let Ok(scope) = SourceId::new("node:mac") else {
            panic!("valid scope");
        };

        let mut handles = Vec::new();
        for i in 0..20_u32 {
            let mgr = Arc::clone(&manager);
            let sc = scope.clone();
            handles.push(tokio::spawn(async move {
                let keys = if i % 2 == 0 {
                    vec!["lock_a".to_owned(), "lock_b".to_owned()]
                } else {
                    vec!["lock_b".to_owned(), "lock_a".to_owned()]
                };
                let cancel = CancelToken::new();
                let _guard = mgr.acquire(Some(&sc), &keys, None, &cancel).await;
                tokio::task::yield_now().await;
            }));
        }

        for handle in handles {
            assert!(handle.await.is_ok());
        }
        assert_eq!(manager.active_lease_count(), 0);

        // Verify mid-wait cancellation leaves zero leaked leases.
        let root_cancel = CancelToken::new();
        let Ok(_held) = manager
            .acquire(Some(&scope), &["exclusive".to_owned()], None, &root_cancel)
            .await
        else {
            panic!("must acquire");
        };

        let waiter_cancel = CancelToken::new();
        let waiter_cancel_trigger = waiter_cancel.clone();
        let mgr_clone = Arc::clone(&manager);
        let sc_clone = scope.clone();
        let waiter = tokio::spawn(async move {
            mgr_clone
                .acquire(
                    Some(&sc_clone),
                    &["exclusive".to_owned()],
                    None,
                    &waiter_cancel,
                )
                .await
        });

        tokio::task::yield_now().await;
        waiter_cancel_trigger.cancel();
        let res = waiter.await;
        assert!(matches!(res, Ok(Err(KernelError::Cancelled))));
    }
}
