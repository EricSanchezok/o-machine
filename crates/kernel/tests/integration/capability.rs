// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Remote `CapabilitySession` policies (`Detach`, `Atomic`), idempotent `InvokeResult`,
//! epoch reconnect safety, `InvokeProgress` heartbeats, and scoped lease release on disconnect.

use std::time::Duration;

use kernel::KernelConfig;
use kernel::engine::{InterruptKind, TokenPolicy};
use kernel::worker::{JobKind, JobOutcome, WorkerConfig};
use proto::SourceId;
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::event::{Part, Source};
use proto::wire::{CapabilityInbound, CapabilityOutbound};
use serde_json::json;

use crate::TestResult;
use crate::harness::TestHarness;

fn remote_policy_specs(spoof_id: SourceId) -> Vec<CapabilitySpec> {
    vec![
        CapabilitySpec {
            name: "launch_app".to_owned(),
            description: "Fire and forget".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: Some(spoof_id),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Detach,
        },
        CapabilitySpec {
            name: "commit_tx".to_owned(),
            description: "Atomic commit".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["tx:{id}".to_owned()],
            interrupt_policy: InterruptPolicy::Atomic,
        },
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_detach_and_atomic_policies_behave_deterministically() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let node_id = SourceId::new("node:macbook")?;
    let node_src = Source::new(node_id.clone(), "node");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-node", TokenPolicy::capability_only(node_id.clone()));
    let specs = remote_policy_specs(SourceId::new("node:spoofed")?);
    let (session, mut rx) = h
        .kernel
        .gateway
        .connect_capability("tok-node", &node_src, specs)?;
    assert!(
        h.kernel
            .capabilities
            .online_capabilities()
            .iter()
            .all(|s| s.scope.as_ref() == Some(&node_id))
    );

    let detach_job = h
        .kernel
        .workers
        .dispatch(
            JobKind::Capability {
                name: "launch_app".to_owned(),
                args: json!({}),
            },
            None,
            Some(node_id.clone()),
        )
        .await?;
    let _ = rx.recv().await;
    let detach_batch = h.step_and_take_triggers().await?;
    assert!(matches!(
        &detach_batch[0].kind,
        InterruptKind::JobFinished {
            job,
            outcome: JobOutcome::Completed { summary, .. }
        } if job.id == detach_job.id && summary.contains("detached")
    ));

    let atomic_job = h
        .kernel
        .workers
        .dispatch(
            JobKind::Capability {
                name: "commit_tx".to_owned(),
                args: json!({"id": "42"}),
            },
            None,
            Some(node_id),
        )
        .await?;

    let Some(CapabilityInbound::Invoke { call_id, .. }) = rx.recv().await else {
        return Err("expected Invoke".into());
    };
    // Cancelling an `InterruptPolicy::Atomic` job MUST wait until the remote node finishes committing.
    h.kernel.workers.cancel(&atomic_job.id)?;
    tokio::task::yield_now().await;
    assert_eq!(h.kernel.workers.active_jobs().len(), 1);

    let first = h.kernel.gateway.handle_capability_outbound(
        &session,
        CapabilityOutbound::InvokeResult {
            call_id: call_id.clone(),
            parts: vec![Part::text("committed_42")],
            is_error: false,
        },
    )?;
    let dup = h.kernel.gateway.handle_capability_outbound(
        &session,
        CapabilityOutbound::InvokeResult {
            call_id,
            parts: vec![Part::text("dup")],
            is_error: false,
        },
    )?;
    assert!(first);
    assert!(!dup);

    let atomic_batch = h.step_and_take_triggers().await?;
    assert!(matches!(
        &atomic_batch[0].kind,
        InterruptKind::JobFinished {
            job,
            outcome: JobOutcome::Completed { summary, .. }
        } if job.id == atomic_job.id && summary == "committed_42"
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn epoch_reconnect_releases_leases_without_stale_teardown_race() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let node_id = SourceId::new("node:macbook")?;
    let node_src = Source::new(node_id.clone(), "node");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-node", TokenPolicy::capability_only(node_id.clone()));

    let (session_v1, mut rx_v1) = h.kernel.gateway.connect_capability(
        "tok-node",
        &node_src,
        vec![CapabilitySpec {
            name: "screen_capture".to_owned(),
            description: "v1".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["display".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    )?;

    let inflight_job = h
        .kernel
        .workers
        .dispatch(
            JobKind::Capability {
                name: "screen_capture".to_owned(),
                args: json!({}),
            },
            None,
            Some(node_id),
        )
        .await?;

    let _ = rx_v1.recv().await;
    assert_eq!(h.kernel.capabilities.active_lease_count(), 1);
    assert_eq!(h.kernel.metrics.snapshot().active_leases, 1);

    let (_session_v2, _rx_v2) = h.kernel.gateway.connect_capability(
        "tok-node",
        &node_src,
        vec![CapabilitySpec {
            name: "screen_capture_v2".to_owned(),
            description: "v2".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["display".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    )?;

    let disc_batch = h.step_and_take_triggers().await?;
    assert!(matches!(
        &disc_batch[0].kind,
        InterruptKind::JobFinished {
            job,
            outcome: JobOutcome::Failed { error }
        } if job.id == inflight_job.id && error.contains("disconnected")
    ));
    assert_eq!(h.kernel.capabilities.active_lease_count(), 0);
    assert_eq!(h.kernel.metrics.snapshot().active_leases, 0);

    drop(session_v1);
    let snap = h.kernel.capabilities.online_capabilities();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].name, "screen_capture_v2");
    Ok(())
}

async fn assert_stalled_remote_call_times_out_and_releases_lease(
    h: &TestHarness,
    rx: &mut tokio::sync::mpsc::Receiver<CapabilityInbound>,
    node_id: SourceId,
) -> TestResult {
    let _job2 = h
        .kernel
        .workers
        .dispatch(
            JobKind::Capability {
                name: "long_compile".to_owned(),
                args: json!({"target": "stalled"}),
            },
            None,
            Some(node_id),
        )
        .await?;
    let _ = rx.recv().await;

    let batch2 = h.step_and_take_triggers().await?;
    assert!(matches!(
        &batch2[0].kind,
        InterruptKind::JobFinished {
            outcome: JobOutcome::Failed { error },
            ..
        } if error.contains("timed out")
    ));
    assert_eq!(h.kernel.capabilities.active_lease_count(), 0);
    assert_eq!(
        h.kernel
            .telemetry
            .query_traces(0, i64::MAX, Some("worker.capability_timeout"), 10)
            .await?
            .len(),
        1
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_progress_heartbeats_extend_idle_timeout_while_silent_stall_trips() -> TestResult {
    let cfg = KernelConfig {
        worker: WorkerConfig {
            capability_idle_timeout: Duration::from_millis(70),
            ..WorkerConfig::default()
        },
        ..KernelConfig::default()
    };
    let h = TestHarness::with_config(cfg);
    let node_id = SourceId::new("node:gpu")?;
    let node_src = Source::new(node_id.clone(), "node");
    h.kernel
        .gateway
        .set_bootstrap_token("tok-gpu", TokenPolicy::capability_only(node_id.clone()));

    let (session, mut rx) = h.kernel.gateway.connect_capability(
        "tok-gpu",
        &node_src,
        vec![CapabilitySpec {
            name: "long_compile".to_owned(),
            description: "Streaming build".to_owned(),
            params_schema: json!({"type": "object"}),
            scope: None,
            locks: vec!["gpu:0".to_owned()],
            interrupt_policy: InterruptPolicy::Cancel,
        }],
    )?;

    let _job1 = h
        .kernel
        .workers
        .dispatch(
            JobKind::Capability {
                name: "long_compile".to_owned(),
                args: json!({"target": "release"}),
            },
            None,
            Some(node_id.clone()),
        )
        .await?;

    let Some(CapabilityInbound::Invoke { call_id, .. }) = rx.recv().await else {
        return Err("expected first Invoke".into());
    };
    for step in 1..=3 {
        tokio::time::sleep(Duration::from_millis(35)).await;
        assert!(h.kernel.gateway.handle_capability_outbound(
            &session,
            CapabilityOutbound::InvokeProgress {
                call_id: call_id.clone(),
                message: Some(format!("crate {step}/3")),
            },
        )?);
    }
    h.kernel.gateway.handle_capability_outbound(
        &session,
        CapabilityOutbound::InvokeResult {
            call_id,
            parts: vec![Part::text("build_ok")],
            is_error: false,
        },
    )?;

    let batch1 = h.step_and_take_triggers().await?;
    assert!(matches!(
        &batch1[0].kind,
        InterruptKind::JobFinished {
            outcome: JobOutcome::Completed { summary, .. },
            ..
        } if summary == "build_ok"
    ));

    assert_stalled_remote_call_times_out_and_releases_lease(&h, &mut rx, node_id).await
}
