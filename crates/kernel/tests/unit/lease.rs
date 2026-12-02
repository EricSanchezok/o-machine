// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lock template interpolation, total-order ABBA deadlock prevention, and mid-wait cancellation.

use std::sync::Arc;

use async_trait::async_trait;
use kernel::store::{BlobMeta, BlobStore};
use kernel::worker::{Capability, CapabilityRegistry, InvokeContext};
use kernel::{CancelToken, KernelError};
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, Part};
use proto::{BlobId, JobId, SourceId, Value};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;

struct DummyBlobStore;

#[async_trait]
impl BlobStore for DummyBlobStore {
    async fn put(&self, _data: BlobData) -> kernel::Result<BlobId> {
        Ok(BlobId::new("sha256:dummy")?)
    }

    async fn get(&self, id: &BlobId) -> kernel::Result<BlobData> {
        Err(KernelError::BlobNotFound(id.clone()))
    }

    async fn head(&self, id: &BlobId) -> kernel::Result<BlobMeta> {
        Err(KernelError::BlobNotFound(id.clone()))
    }

    async fn pin(&self, _ids: &[BlobId]) -> kernel::Result<()> {
        Ok(())
    }

    async fn sweep_expired(&self, _cutoff_ms: i64) -> kernel::Result<u64> {
        Ok(0)
    }
}

struct LockCap {
    spec: CapabilitySpec,
    hold_until: Option<Arc<Notify>>,
    acquired: Option<Arc<Notify>>,
}

impl LockCap {
    fn plain(name: &str, scope: Option<SourceId>, locks: Vec<String>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: name.to_owned(),
                description: name.to_owned(),
                params_schema: json!({"type": "object"}),
                scope,
                locks,
                interrupt_policy: InterruptPolicy::Cancel,
            },
            hold_until: None,
            acquired: None,
        }
    }
}

#[async_trait]
impl Capability for LockCap {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<Vec<Part>> {
        if let Some(acq) = &self.acquired {
            acq.notify_waiters();
        }
        if let Some(gate) = &self.hold_until {
            gate.notified().await;
        }
        tokio::task::yield_now().await;
        Ok(vec![Part::text("ok")])
    }
}

#[test]
fn capability_interpolates_lock_templates_from_json_args() {
    let cap = LockCap::plain(
        "deploy",
        None,
        vec![
            "desktop".to_owned(),
            "repo:{path}".to_owned(),
            "port:{port}".to_owned(),
        ],
    );
    let args = json!({ "path": "/srv/omachine", "port": 8080 });
    assert_eq!(
        cap.locks(&args),
        vec!["desktop", "repo:/srv/omachine", "port:8080"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registry_prevents_abba_deadlock_under_concurrent_load() -> TestResult {
    let registry = Arc::new(CapabilityRegistry::new());
    let blobs: Arc<dyn BlobStore> = Arc::new(DummyBlobStore);
    let scope = SourceId::new("node:mac")?;

    let cap_ab = Arc::new(LockCap::plain(
        "ab",
        Some(scope.clone()),
        vec!["lock_a".to_owned(), "lock_b".to_owned()],
    ));
    let cap_ba = Arc::new(LockCap::plain(
        "ba",
        Some(scope),
        vec!["lock_b".to_owned(), "lock_a".to_owned()],
    ));

    let mut handles = Vec::new();
    for i in 0..20_u32 {
        let reg = Arc::clone(&registry);
        let bl = Arc::clone(&blobs);
        let cap: Arc<dyn Capability> = if i % 2 == 0 {
            Arc::clone(&cap_ab) as Arc<dyn Capability>
        } else {
            Arc::clone(&cap_ba) as Arc<dyn Capability>
        };
        handles.push(tokio::spawn(async move {
            reg.invoke_with_leases(
                cap.as_ref(),
                json!({}),
                InvokeContext::new(None, None, bl, CancelToken::new()),
            )
            .await
        }));
    }
    for handle in handles {
        assert!(handle.await?.is_ok());
    }
    assert_eq!(registry.active_lease_count(), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registry_cancels_waiting_lease_without_leaking_held_lock() -> TestResult {
    let registry = Arc::new(CapabilityRegistry::new());
    let blobs: Arc<dyn BlobStore> = Arc::new(DummyBlobStore);
    let scope = SourceId::new("node:mac")?;

    let release_holder = Arc::new(Notify::new());
    let holder_acquired = Arc::new(Notify::new());
    let exclusive_cap = Arc::new(LockCap {
        spec: CapabilitySpec {
            name: "exclusive".to_owned(),
            description: "Holds exclusive lock".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: Some(scope),
            locks: vec!["exclusive".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        },
        hold_until: Some(Arc::clone(&release_holder)),
        acquired: Some(Arc::clone(&holder_acquired)),
    });

    let reg_holder = Arc::clone(&registry);
    let bl_holder = Arc::clone(&blobs);
    let cap_holder = Arc::clone(&exclusive_cap);
    let holder_task = tokio::spawn(async move {
        reg_holder
            .invoke_with_leases(
                cap_holder.as_ref(),
                json!({}),
                InvokeContext::new(None, None, bl_holder, CancelToken::new()),
            )
            .await
    });
    holder_acquired.notified().await;
    assert_eq!(registry.active_lease_count(), 1);

    let waiter_cancel = CancelToken::new();
    let waiter_trigger = waiter_cancel.clone();
    let reg_waiter = Arc::clone(&registry);
    let bl_waiter = Arc::clone(&blobs);
    let cap_waiter = Arc::clone(&exclusive_cap);
    let waiter_task = tokio::spawn(async move {
        reg_waiter
            .invoke_with_leases(
                cap_waiter.as_ref(),
                json!({}),
                InvokeContext::new(None, None, bl_waiter, waiter_cancel),
            )
            .await
    });

    tokio::task::yield_now().await;
    waiter_trigger.cancel();
    assert_eq!(waiter_task.await?, Err(KernelError::Cancelled));

    release_holder.notify_waiters();
    assert!(holder_task.await?.is_ok());
    assert_eq!(registry.active_lease_count(), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_job_concurrent_invocations_do_not_bypass_or_prematurely_unlock() -> TestResult {
    let registry = Arc::new(CapabilityRegistry::new());
    let blobs: Arc<dyn BlobStore> = Arc::new(DummyBlobStore);
    let shared_job = JobId::new("job_000001")?;

    let release_first = Arc::new(Notify::new());
    let first_acquired = Arc::new(Notify::new());
    let cap_first = Arc::new(LockCap {
        spec: CapabilitySpec {
            name: "git_commit".to_owned(),
            description: "Commit".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["repo:/srv/app".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        },
        hold_until: Some(Arc::clone(&release_first)),
        acquired: Some(Arc::clone(&first_acquired)),
    });

    let reg_1 = Arc::clone(&registry);
    let bl_1 = Arc::clone(&blobs);
    let jid_1 = shared_job.clone();
    let cap_1 = Arc::clone(&cap_first);
    let t1 = tokio::spawn(async move {
        reg_1
            .invoke_with_leases(
                cap_1.as_ref(),
                json!({}),
                InvokeContext::new(Some(jid_1), None, bl_1, CancelToken::new()),
            )
            .await
    });
    first_acquired.notified().await;

    let second_entered = Arc::new(Notify::new());
    let cap_second = Arc::new(LockCap {
        spec: CapabilitySpec {
            name: "git_push".to_owned(),
            description: "Push".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["repo:/srv/app".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        },
        hold_until: None,
        acquired: Some(Arc::clone(&second_entered)),
    });

    let reg_2 = Arc::clone(&registry);
    let bl_2 = Arc::clone(&blobs);
    let t2 = tokio::spawn(async move {
        reg_2
            .invoke_with_leases(
                cap_second.as_ref(),
                json!({}),
                InvokeContext::new(Some(shared_job), None, bl_2, CancelToken::new()),
            )
            .await
    });

    tokio::task::yield_now().await;
    // Second call from the SAME JobId MUST wait while the first call holds `repo:/srv/app`.
    assert!(!t2.is_finished());

    release_first.notify_waiters();
    assert!(t1.await?.is_ok());
    assert!(t2.await?.is_ok());
    assert_eq!(registry.active_lease_count(), 0);
    Ok(())
}
