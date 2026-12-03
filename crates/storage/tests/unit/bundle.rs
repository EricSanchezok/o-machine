// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for backend-agnostic [`StorageBundle`] composition and conversion.

#[cfg(feature = "in-memory")]
use std::sync::Arc;

#[cfg(feature = "in-memory")]
use async_trait::async_trait;
#[cfg(feature = "in-memory")]
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
#[cfg(feature = "in-memory")]
use kernel::telemetry::Usage;
#[cfg(feature = "in-memory")]
use kernel::{CancelToken, Kernel, KernelConfig, ManualClock};
#[cfg(feature = "in-memory")]
use proto::event::{AssistantTurn, Part};
#[cfg(feature = "in-memory")]
use storage::in_memory::{
    InMemoryBlobStore, InMemoryBotStore, InMemoryEventStore, InMemoryStateStore, InMemoryTelemetry,
};
#[cfg(feature = "in-memory")]
use storage::{InMemoryStorage, StorageBundle};

#[cfg(feature = "in-memory")]
use crate::TestResult;

#[cfg(feature = "in-memory")]
struct NoopOracle;

#[cfg(feature = "in-memory")]
#[async_trait]
impl Oracle for NoopOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("default")]
    }

    async fn infer(
        &self,
        _req: InferRequest<'_>,
        _blobs: &dyn kernel::store::BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        Ok(InferOutcome {
            turn: AssistantTurn {
                parts: vec![Part::text("ok")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            usage: Usage {
                model: "noop".to_owned(),
                vendor: "test".to_owned(),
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

#[cfg(feature = "in-memory")]
#[tokio::test]
async fn bundle_assembles_mixed_stores_flushes_and_wires_kernel() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let custom = StorageBundle::new(
        Arc::new(InMemoryEventStore::with_clock(Arc::clone(&clock) as _)),
        Arc::new(InMemoryBotStore::new()),
        Arc::new(InMemoryStateStore::new()),
        Arc::new(InMemoryBlobStore::with_clock(Arc::clone(&clock) as _)),
        Arc::new(InMemoryTelemetry::new()),
    );
    custom.flush_telemetry().await?;

    let from_owned: StorageBundle = InMemoryStorage::with_clock(Arc::clone(&clock) as _).into();
    let shared = InMemoryStorage::new();
    let from_ref: StorageBundle = (&shared).into();
    from_ref.flush_telemetry().await?;

    let deps = from_owned.into_kernel_deps(Arc::new(NoopOracle), Vec::new());
    let kernel = Kernel::with_clock(KernelConfig::default(), clock, deps);
    assert!(format!("{kernel:?}").contains("Kernel"));
    assert!(format!("{shared:?}").contains("InMemoryStorage"));
    assert!(format!("{custom:?}").contains("StorageBundle"));
    Ok(())
}
