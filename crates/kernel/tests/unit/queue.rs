// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sealed `InterruptQueue` priority ordering, same-`SourceId` coalescing, cancelled-input tracking,
//! same-source `JobFinished` piggybacking, and shutdown wakeup exercised via public `ContextHook`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::engine::{ContextHook, Interrupt, InterruptKind, Priority, RuntimeView, TokenPolicy};
use kernel::oracle::{
    Context, FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle,
};
use kernel::store::{
    AppendOutcome, BlobMeta, BlobStore, EventStore, NewEvent, StateStore, Timeline,
};
use kernel::telemetry::{
    MetricsPoint, Telemetry, TelemetryEntry, TraceRecord, Usage, UsageSummary,
};
use kernel::worker::{JobKind, JobOutcome};
use kernel::{CancelToken, Kernel, KernelConfig, KernelError};
use proto::event::{AssistantTurn, BlobData, Event, Part, Source};
use proto::wire::ClientFrame;
use proto::{BlobId, SourceId, Value};

use crate::TestResult;

#[derive(Default)]
struct MiniStores {
    seq: AtomicU64,
}

#[async_trait]
impl EventStore for MiniStores {
    async fn append(&self, ev: NewEvent) -> kernel::Result<AppendOutcome> {
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(AppendOutcome::Created(Event {
            id,
            job_id: ev.job_id,
            source: ev.source,
            kind: ev.kind,
            interrupted: ev.interrupted,
            created_at: 0,
        }))
    }

    async fn list_since(&self, _: Timeline<'_>, _: u64, _: usize) -> kernel::Result<Vec<Event>> {
        Ok(Vec::new())
    }

    async fn tail(&self, _: Timeline<'_>, _: usize) -> kernel::Result<Vec<Event>> {
        Ok(Vec::new())
    }

    async fn range(&self, _: Timeline<'_>, _: u64, _: u64, _: usize) -> kernel::Result<Vec<Event>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl StateStore for MiniStores {
    async fn get(&self, _: &str) -> kernel::Result<Option<Value>> {
        Ok(None)
    }
    async fn set(&self, _: &str, _: Value) -> kernel::Result<()> {
        Ok(())
    }
    async fn compare_and_set(&self, _: &str, _: Option<&Value>, _: Value) -> kernel::Result<bool> {
        Ok(true)
    }
    async fn delete(&self, _: &str) -> kernel::Result<()> {
        Ok(())
    }
    async fn scan(&self, _: &str, _: usize) -> kernel::Result<Vec<(String, Value)>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl BlobStore for MiniStores {
    async fn put(&self, _: BlobData) -> kernel::Result<BlobId> {
        Ok(BlobId::new("sha256:mini")?)
    }
    async fn get(&self, id: &BlobId) -> kernel::Result<BlobData> {
        Err(KernelError::BlobNotFound(id.clone()))
    }
    async fn head(&self, id: &BlobId) -> kernel::Result<BlobMeta> {
        Err(KernelError::BlobNotFound(id.clone()))
    }
    async fn pin(&self, _: &[BlobId]) -> kernel::Result<()> {
        Ok(())
    }
    async fn sweep_expired(&self, _: i64) -> kernel::Result<u64> {
        Ok(0)
    }
}

#[async_trait]
impl Telemetry for MiniStores {
    fn record(&self, _: TelemetryEntry) {}
    async fn query_metrics(&self, _: i64, _: i64, _: usize) -> kernel::Result<Vec<MetricsPoint>> {
        Ok(Vec::new())
    }
    async fn summarize_usage(
        &self,
        _: i64,
        _: i64,
        _: Option<&str>,
    ) -> kernel::Result<UsageSummary> {
        Ok(UsageSummary::default())
    }
    async fn query_traces(
        &self,
        _: i64,
        _: i64,
        _: Option<&str>,
        _: usize,
    ) -> kernel::Result<Vec<TraceRecord>> {
        Ok(Vec::new())
    }
    async fn flush(&self) -> kernel::Result<()> {
        Ok(())
    }
}

struct AckOracle;

#[async_trait]
impl Oracle for AckOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec {
            id: name.to_owned(),
            vendor: "mini".to_owned(),
            supported_mimes: Vec::new(),
            max_context_tokens: 8_192,
            max_output_tokens: 1_024,
        })
    }

    fn models(&self) -> Vec<ModelSpec> {
        Vec::new()
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _: &dyn BlobStore,
        _: &CancelToken,
        _: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![Part::text("ok")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "mini".to_owned(),
                input_tokens: 1,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: 0,
                cost_usd: None,
                ttft_ms: None,
                latency_ms: 1,
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

#[derive(Default)]
struct TriggerSpyHook {
    batches: Mutex<VecDeque<Vec<Interrupt>>>,
}

impl TriggerSpyHook {
    fn pop_recorded(&self) -> Option<Vec<Interrupt>> {
        self.batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
    }
}

#[async_trait]
impl ContextHook for TriggerSpyHook {
    async fn build(
        &self,
        ctx: &mut Context,
        _: &dyn EventStore,
        _: &dyn StateStore,
        view: &RuntimeView,
    ) -> kernel::Result<()> {
        self.batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(view.triggers.clone());
        ctx.items.push(proto::event::EventKind::User {
            parts: vec![Part::text("ok")],
        });
        Ok(())
    }
}

fn build_queue_test_kernel(max_depth: usize) -> (Arc<Kernel>, Arc<TriggerSpyHook>) {
    let stores = Arc::new(MiniStores::default());
    let spy = Arc::new(TriggerSpyHook::default());
    let cfg = KernelConfig {
        max_interrupt_queue_depth: max_depth,
        ..KernelConfig::default()
    };
    let kernel = Arc::new(Kernel::new(
        cfg,
        Arc::clone(&stores) as Arc<dyn EventStore>,
        Arc::clone(&stores) as Arc<dyn StateStore>,
        Arc::clone(&stores) as Arc<dyn BlobStore>,
        Arc::new(AckOracle),
        stores as Arc<dyn Telemetry>,
        vec![Arc::clone(&spy) as Arc<dyn ContextHook>],
    ));
    (kernel, spy)
}

#[tokio::test]
async fn coalesces_same_source_orders_priorities_and_wakes_on_shutdown() -> TestResult {
    let (kernel, spy) = build_queue_test_kernel(16);
    assert!(kernel.inbox.is_empty());

    for (prio, sid, text) in [
        (Priority::Low, "cron:daily", "digest"),
        (Priority::Urgent, "cli:a", "hello"),
        (Priority::Urgent, "cli:a", "world"),
        (Priority::Urgent, "feishu:b", "other"),
    ] {
        kernel
            .gateway
            .submit_trigger(
                prio,
                Source::new(SourceId::new(sid)?, "src"),
                vec![Part::text(text)],
                None,
            )
            .await?;
    }
    assert_eq!(kernel.inbox.len(), 4);

    kernel.step().await?;
    let batch_1 = spy.pop_recorded().ok_or("missing batch_1")?;
    assert_eq!(batch_1.len(), 2);

    kernel.step().await?;
    let batch_2 = spy.pop_recorded().ok_or("missing batch_2")?;
    assert_eq!(
        batch_2[0].source_id().map(SourceId::as_str),
        Some("feishu:b")
    );

    kernel.step().await?;
    let batch_3 = spy.pop_recorded().ok_or("missing batch_3")?;
    assert_eq!(
        batch_3[0].source_id().map(SourceId::as_str),
        Some("cron:daily")
    );
    assert!(kernel.inbox.is_empty());

    kernel.shutdown();
    assert_eq!(kernel.step().await, Err(KernelError::ShuttingDown));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn purged_inputs_record_cancelled_ids_and_same_source_completions_piggyback() -> TestResult {
    let (kernel, spy) = build_queue_test_kernel(2);
    assert_eq!(kernel.inbox.max_depth(), 2);

    let cli_id = SourceId::new("cli:a")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    kernel
        .gateway
        .set_bootstrap_token("tok-a", TokenPolicy::data_only(cli_id));
    let (session_a, _rx_a) = kernel.gateway.connect_data("tok-a", cli_src.clone())?;

    let purged = kernel
        .gateway
        .submit_trigger(
            Priority::Urgent,
            cli_src.clone(),
            vec![Part::text("discard")],
            None,
        )
        .await?;
    kernel
        .gateway
        .handle_client_frame(&session_a, ClientFrame::Cancel)
        .await?;
    assert!(kernel.inbox.is_empty());
    assert_eq!(
        kernel.inbox.cancelled_input_ids().as_ref(),
        &[purged.event().id]
    );

    let _job_a = kernel
        .workers
        .dispatch(
            JobKind::SubTask {
                goal: "job_for_a".to_owned(),
                model: None,
                budget: None,
            },
            Some(cli_src.clone()),
            None,
        )
        .await?;
    let _job_b = kernel
        .workers
        .dispatch(
            JobKind::SubTask {
                goal: "job_for_b".to_owned(),
                model: None,
                budget: None,
            },
            Some(Source::new(SourceId::new("feishu:b")?, "im")),
            None,
        )
        .await?;
    while kernel.inbox.len() < 2 {
        tokio::task::yield_now().await;
    }
    assert!(kernel.inbox.is_saturated());

    // Push via `ClientFrame::Send`? Wait: queue is saturated at 2, so increase or drain after check!
    kernel.step().await?;
    let first_popped = spy.pop_recorded().ok_or("expected first job completion")?;
    assert_eq!(first_popped.len(), 1);

    // Enqueue another job for `cli:a`, wait for it to finish, then submit Urgent input for `cli:a`.
    let job_a2 = kernel
        .workers
        .dispatch(
            JobKind::SubTask {
                goal: "piggyback_a".to_owned(),
                model: None,
                budget: None,
            },
            Some(cli_src.clone()),
            None,
        )
        .await?;
    while !kernel.workers.active_jobs().is_empty() {
        tokio::task::yield_now().await;
    }
    // Wait until the remaining completion for `job_a2` lands in `inbox` (drain `job_b` if still queued).
    while kernel.inbox.len() > 1 {
        kernel.step().await?;
        let _ = spy.pop_recorded();
    }
    let urgent_ev = kernel
        .gateway
        .submit_trigger(Priority::Urgent, cli_src, vec![Part::text("done?")], None)
        .await?;

    kernel.step().await?;
    let piggybacked = spy.pop_recorded().ok_or("expected piggybacked batch")?;
    assert_eq!(piggybacked.len(), 2);
    assert!(matches!(
        &piggybacked[0].kind,
        InterruptKind::Input(ev) if ev.id == urgent_ev.event().id
    ));
    assert!(matches!(
        &piggybacked[1].kind,
        InterruptKind::JobFinished { job, outcome: JobOutcome::Completed { .. } }
            if job.id == job_a2.id
    ));
    Ok(())
}
