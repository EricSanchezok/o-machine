// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Conformance and live `Kernel` smoke suite for the `in_memory` reference backend.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::gateway::TokenPolicy;
use kernel::oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::{BlobStore, EventStore, Timeline};
use kernel::telemetry::Usage;
use kernel::{CancelToken, Kernel, KernelConfig, ManualClock};
use proto::SourceId;
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, BlobData, Part, Priority, Source};
use proto::wire::{DataClientFrame, DataServerFrame};
use serde_json::json;
use storage::InMemoryStorage;

use crate::TestResult;
use crate::conformance;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_store_conformance() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage = InMemoryStorage::with_clock(Arc::clone(&clock) as _);
    conformance::event_store::run(storage.events, clock).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bot_store_conformance() -> TestResult {
    let storage = InMemoryStorage::new();
    conformance::bot_store::run(storage.bots).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn state_store_conformance() -> TestResult {
    let storage = InMemoryStorage::new();
    conformance::state_store::run(storage.state).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blob_store_conformance() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage = InMemoryStorage::with_clock(Arc::clone(&clock) as _);
    conformance::blob_store::run(storage.blobs, clock).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn telemetry_conformance() -> TestResult {
    let storage = InMemoryStorage::new();
    conformance::telemetry::run(storage.telemetry).await
}

struct ScriptedOracle {
    turns: Mutex<VecDeque<(AssistantTurn, FinishReason)>>,
}

impl ScriptedOracle {
    fn new(turns: Vec<(AssistantTurn, FinishReason)>) -> Self {
        Self {
            turns: Mutex::new(VecDeque::from(turns)),
        }
    }
}

#[async_trait]
impl Oracle for ScriptedOracle {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec::fallback(name))
    }

    fn models(&self) -> Vec<ModelSpec> {
        vec![ModelSpec::fallback("fg-smoke")]
    }

    async fn infer(
        &self,
        req: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        on_delta: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        let (turn, finish_reason) = self
            .turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .unwrap_or((
                AssistantTurn {
                    parts: vec![Part::text("done")],
                    reasoning: Vec::new(),
                    calls: Vec::new(),
                },
                FinishReason::Stop,
            ));
        for part in &turn.parts {
            if let Part::Text { text } = part {
                on_delta(InferDelta::Text(text));
            }
        }
        Ok(InferOutcome {
            turn,
            usage: Usage {
                model: req.model.to_owned(),
                vendor: "scripted".to_owned(),
                input_tokens: 20,
                cached_read_tokens: 0,
                cached_write_tokens: 0,
                output_tokens: 10,
                reasoning_tokens: 0,
                cost_usd: Some(0.01),
                ttft_ms: Some(1),
                latency_ms: 5,
            },
            finish_reason,
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kernel_with_in_memory_storage_end_to_end_smoke() -> TestResult {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage = InMemoryStorage::with_clock(Arc::clone(&clock) as _);

    let report_id = storage
        .blobs
        .put(BlobData::new(
            "application/pdf",
            Some("report.pdf".to_owned()),
            b"%PDF-1.7 smoke".as_slice(),
        ))
        .await?;
    let temp_id = storage
        .blobs
        .put(BlobData::new(
            "text/plain",
            None,
            b"ephemeral-scratch".as_slice(),
        ))
        .await?;

    let oracle = Arc::new(ScriptedOracle::new(vec![
        (
            AssistantTurn {
                parts: Vec::new(),
                reasoning: Vec::new(),
                calls: vec![CapabilityCall {
                    call_id: "c_send".to_owned(),
                    name: "send".to_owned(),
                    args: json!({
                        "target": "cli:smoke",
                        "parts": [
                            { "type": "text", "text": "Here is your report" },
                            { "type": "blob", "id": report_id, "mime": "application/pdf", "name": "report.pdf" }
                        ]
                    }),
                }],
            },
            FinishReason::ToolCalls,
        ),
        (
            AssistantTurn {
                parts: vec![Part::text("sent")],
                reasoning: Vec::new(),
                calls: Vec::new(),
            },
            FinishReason::Stop,
        ),
    ]));

    let cfg = KernelConfig {
        default_model: "fg-smoke".to_owned(),
        ephemeral_blob_ttl: Duration::from_secs(60),
        ..KernelConfig::default()
    };
    let kernel = Kernel::with_clock(
        cfg,
        Arc::clone(&clock) as _,
        storage.bundle().into_kernel_deps(oracle),
    );

    let sid = SourceId::new("cli:smoke")?;
    let source = Source::new(sid.clone(), "cli");
    kernel
        .gateway()
        .set_memory_token("tok-smoke", TokenPolicy::data_only(sid))?;
    let (session, mut rx) = kernel.gateway().connect_data("tok-smoke", source)?;
    kernel
        .gateway()
        .handle_data_frame(
            &session,
            DataClientFrame::Send {
                idempotency_key: "smoke-1".to_owned(),
                parts: vec![Part::text("send me the report")],
                priority: Priority::High,
                meta: proto::Map::new(),
            },
        )
        .await?;

    kernel.step().await?;

    let ch_events = storage
        .events
        .list_since(Timeline::Channel("cli:smoke"), 0, 10)
        .await?;
    assert_eq!(ch_events.len(), 2);

    let mut saw_assistant_event = false;
    while let Ok(frame) = rx.try_recv() {
        if matches!(frame, DataServerFrame::Event { event } if event.id == ch_events[1].id) {
            saw_assistant_event = true;
        }
    }
    assert!(saw_assistant_event);

    // Sweeping after TTL removes unpinned `temp_id` while retaining pinned `report_id`.
    clock.advance_ms(120_000);
    let swept = kernel.sweep_expired_blobs().await?;
    assert_eq!(swept, 1);
    assert!(storage.blobs.head(&report_id).await.is_ok());
    assert!(storage.blobs.head(&temp_id).await.is_err());

    kernel.shutdown();
    Ok(())
}

#[tokio::test]
async fn secret_store_conformance() -> TestResult {
    use kernel::store::SecretStore as _;

    let storage = InMemoryStorage::new();
    let secrets = &storage.secrets;

    assert!(secrets.get("mcp", "api_key").await?.is_none());
    secrets
        .set("mcp", "api_key", "super-secret-123".to_owned())
        .await?;
    secrets
        .set("mcp", "oauth.token", "tok-abc".to_owned())
        .await?;
    secrets
        .set("memory", "api_key", "other-secret".to_owned())
        .await?;

    // Debug output must never leak plaintext credentials.
    let dbg = format!("{secrets:?}");
    assert!(!dbg.contains("super-secret-123"));
    assert!(!dbg.contains("tok-abc"));

    assert_eq!(
        secrets.get("mcp", "api_key").await?.as_deref(),
        Some("super-secret-123")
    );
    assert_eq!(
        secrets.list_keys("mcp").await?,
        vec!["api_key", "oauth.token"]
    );
    assert!(secrets.delete("mcp", "api_key").await?);
    assert!(!secrets.delete("mcp", "api_key").await?);
    // Atomic compare_and_set create, rotate, mismatch, and conditional delete.
    assert!(
        secrets
            .compare_and_set("mcp", "cas_key", None, Some("v1".to_owned()))
            .await?
    );
    assert!(
        !secrets
            .compare_and_set("mcp", "cas_key", None, Some("v2".to_owned()))
            .await?
    );
    assert!(
        secrets
            .compare_and_set("mcp", "cas_key", Some("v1"), Some("v2".to_owned()))
            .await?
    );
    assert_eq!(secrets.get("mcp", "cas_key").await?.as_deref(), Some("v2"));
    assert!(
        secrets
            .compare_and_set("mcp", "cas_key", Some("v2"), None)
            .await?
    );
    assert!(secrets.get("mcp", "cas_key").await?.is_none());

    // Quota enforcement matches FsSecretStore.
    let bounded = storage::in_memory::InMemorySecretStore::with_quota(storage::SecretStoreQuota {
        max_keys_per_namespace: 1,
        max_value_bytes: 8,
        max_namespace_bytes: 16,
    });
    assert!(
        bounded
            .set("mcp", "k1", "123456789".to_owned())
            .await
            .is_err()
    );
    bounded.set("mcp", "k1", "12345678".to_owned()).await?;
    assert!(bounded.set("mcp", "k2", "x".to_owned()).await.is_err());

    assert_eq!(secrets.clear_namespace("mcp").await?, 1);
    let cleared_keys = secrets.list_keys("mcp").await?;
    assert!(
        cleared_keys.is_empty(),
        "expected no keys after clear_namespace: {cleared_keys:?}"
    );
    // Clearing `mcp` must never touch `memory`.
    assert_eq!(
        secrets.get("memory", "api_key").await?.as_deref(),
        Some("other-secret")
    );
    assert!(secrets.set("Bad Ns", "k", "v".to_owned()).await.is_err());
    assert!(
        secrets
            .set("mcp", "bad key!", "v".to_owned())
            .await
            .is_err()
    );
    Ok(())
}
