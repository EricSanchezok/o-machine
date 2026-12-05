// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for [`OracleRouter`] pre-first-delta failover, post-first-delta
//! `StreamInterrupted`, mid-stream `CancelToken` preemption, Day-0 passthrough, `ETag` catalog
//! refresh, live hot-reload, and real `Kernel` composition.

use std::sync::Arc;

use kernel::gateway::TokenPolicy;
use kernel::oracle::{Context, FinishReason, InferRequest, Oracle};
use kernel::store::{EventStore, Timeline};
use kernel::{CancelToken, Kernel, KernelConfig, KernelError, ManualClock, OracleErrorKind};
use oracle::{
    CatalogFetchOutcome, ModelCatalog, OracleConfig, OracleRouter, ProviderConfig, RouteConfig,
    RouteTarget, WireProtocol,
};
use proto::SourceId;
use proto::event::{EventKind, Part, Priority, Source};
use proto::wire::DataClientFrame;
use storage::InMemoryStorage;
use storage::in_memory::InMemoryBlobStore;
use tokio::sync::Notify;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer, StreamPiece};

fn simple_ctx(prompt: &str) -> Context {
    Context {
        system: vec![Part::text("sys")],
        items: vec![EventKind::User {
            parts: vec![Part::text(prompt)],
        }],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_fails_over_before_first_delta_but_never_splices_after_first_delta() -> TestResult {
    let primary = MockServer::start(vec![
        MockResponse::json(
            429,
            r#"{"error":{"message":"rate limited"}}"#,
            vec![("retry-after".to_owned(), "1".to_owned())],
        ),
        MockResponse::sse_pieces(vec![
            StreamPiece::Bytes(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".to_vec(),
            ),
            StreamPiece::DropConnection,
        ]),
    ])
    .await?;
    let backup = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"backup ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "p1".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, primary.url(), None),
    );
    cfg.providers.insert(
        "p2".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, backup.url(), None),
    );
    cfg.routes.insert(
        "smart".to_owned(),
        RouteConfig::new(vec![
            RouteTarget::new("p1", "m1"),
            RouteTarget::new("p2", "m2"),
        ]),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = simple_ctx("hi");

    // Attempt 1: primary fails 429 pre-first-delta -> seamlessly fails over to backup!
    let ok_outcome = router
        .infer(
            InferRequest {
                model: "smart",
                context: &ctx,
                capabilities: &[],
                temperature: None,
                max_tokens: None,
                reasoning_effort: None,
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;
    assert_eq!(ok_outcome.turn.parts, vec![Part::text("backup ok")]);
    assert_eq!(backup.recorded().len(), 1);

    // Attempt 2: primary emits first delta then drops TCP mid-chunk -> StreamInterrupted, NO backup call!
    let err = router
        .infer(
            InferRequest {
                model: "smart",
                context: &ctx,
                capabilities: &[],
                temperature: None,
                max_tokens: None,
                reasoning_effort: None,
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await
        .err()
        .ok_or("expected StreamInterrupted")?;
    assert!(matches!(
        err,
        KernelError::Oracle {
            kind: OracleErrorKind::StreamInterrupted,
            ..
        }
    ));
    assert_eq!(backup.recorded().len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_delta_sse_error_event_upgrades_to_stream_interrupted_without_failover() -> TestResult
{
    let primary = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n",
        "data: {\"error\":{\"message\":\"upstream overloaded mid-stream\"}}\n\n",
    ])])
    .await?;
    let backup = MockServer::start(vec![MockResponse::sse(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"must not run\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "p1".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, primary.url(), None),
    );
    cfg.providers.insert(
        "p2".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, backup.url(), None),
    );
    cfg.routes.insert(
        "smart".to_owned(),
        RouteConfig::new(vec![
            RouteTarget::new("p1", "m1"),
            RouteTarget::new("p2", "m2"),
        ]),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = simple_ctx("hi");

    let err = router
        .infer(
            InferRequest {
                model: "smart",
                context: &ctx,
                capabilities: &[],
                temperature: None,
                max_tokens: None,
                reasoning_effort: None,
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await
        .err()
        .ok_or("expected StreamInterrupted on mid-stream SSE error frame")?;
    assert!(matches!(
        err,
        KernelError::Oracle {
            kind: OracleErrorKind::StreamInterrupted,
            ..
        }
    ));
    assert_eq!(
        backup.recorded().len(),
        0,
        "post-delta SSE error must never silently fail over to backup target"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_stream_cancel_returns_partial_outcome_and_strips_incomplete_tool_calls() -> TestResult
{
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let server = MockServer::start(vec![MockResponse::sse_pieces(vec![
        StreamPiece::Bytes(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Halfway \",\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"send\",\"arguments\":\"{\\\"broken\"}}]}}]}\n\n"
                .to_vec(),
        ),
        StreamPiece::Wait {
            started: Some(Arc::clone(&started)),
            release: Arc::clone(&release),
        },
        StreamPiece::Bytes(b"data: [DONE]\n\n".to_vec()),
    ])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "p1".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, server.url(), None),
    );
    let router = Arc::new(OracleRouter::new(cfg)?);
    let cancel = CancelToken::new();

    let cancel_bg = cancel.clone();
    tokio::spawn(async move {
        started.notified().await;
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        cancel_bg.cancel();
    });

    let ctx = simple_ctx("go");
    let blobs = InMemoryBlobStore::new();
    let outcome = router
        .infer(
            InferRequest {
                model: "p1/day-zero-brand-new-model",
                context: &ctx,
                capabilities: &[],
                temperature: None,
                max_tokens: None,
                reasoning_effort: None,
                extra: None,
            },
            &blobs,
            &cancel,
            &|_| {},
        )
        .await?;
    release.notify_one();

    assert_eq!(outcome.finish_reason, FinishReason::Cancelled);
    assert_eq!(outcome.turn.parts, vec![Part::text("Halfway ")]);
    assert!(
        outcome.turn.calls.is_empty(),
        "unexpected calls on cancelled stream: {:?}",
        outcome.turn.calls
    );
    assert!(outcome.usage.ttft_ms.is_some());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_reload_day0_passthrough_etag_refresh_and_live_kernel_smoke() -> TestResult {
    let catalog_json = r#"{"live_ds":{"id":"live_ds","name":"Live DS","npm":"@ai-sdk/openai-compatible","api":"https://example.invalid","env":["LIVE_DS_KEY"],"models":{"ds-v9":{"id":"ds-v9","limit":{"context":500000,"output":32768}}}}}"#;
    let server = MockServer::start(vec![
        MockResponse::json(200, catalog_json, vec![("etag".to_owned(), "\"v1\"".to_owned())]),
        MockResponse::empty(304, vec![("etag".to_owned(), "\"v1\"".to_owned())]),
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"k_send\",\"type\":\"function\",\"function\":{\"name\":\"send\",\"arguments\":\"{\\\"target\\\":\\\"cli:live\\\",\\\"parts\\\":[{\\\"type\\\":\\\"text\\\",\\\"text\\\":\\\"Hello from real HTTP SSE!\\\"}]}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        ]),
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"replied\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]),
    ])
    .await?;

    let router = Arc::new(OracleRouter::new(OracleConfig::default())?);
    assert!(router.model("live_ds/ds-v9").is_none());

    // 1. ETag 200 -> 304 catalog hot-swap.
    let updated = ModelCatalog::fetch_models_dev(router.http_client(), server.url(), None).await?;
    let (fresh_catalog, etag) = match updated {
        CatalogFetchOutcome::Updated { catalog, etag, .. } => (catalog, etag),
        CatalogFetchOutcome::NotModified => return Err("expected Updated".into()),
    };
    assert_eq!(etag.as_deref(), Some("\"v1\""));
    router.replace_catalog(fresh_catalog);

    let not_mod =
        ModelCatalog::fetch_models_dev(router.http_client(), server.url(), etag.as_deref()).await?;
    assert_eq!(not_mod, CatalogFetchOutcome::NotModified);

    // 2. Live provider hot-reload (no restart!) + Day-0 passthrough on uncataloged model.
    router.upsert_provider(
        "live_ds",
        ProviderConfig::new(WireProtocol::OpenAiChat, server.url(), Some("k".to_owned())),
    );
    assert_eq!(
        router.model("live_ds/ds-v9").map(|m| m.max_context_tokens),
        Some(500_000)
    );
    assert_eq!(
        router.model("live_ds/brand-new-day0").map(|m| m.id),
        Some("brand-new-day0".to_owned())
    );

    // 3. Full live `Kernel` + `StorageBundle::in_memory` + `OracleRouter` over real loopback HTTP!
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage = InMemoryStorage::with_clock(Arc::clone(&clock) as _);
    let cfg = KernelConfig {
        default_model: "live_ds/ds-v9".to_owned(),
        ..KernelConfig::default()
    };
    let kernel = Kernel::with_clock(cfg, clock, storage.bundle().into_kernel_deps(router));

    let sid = SourceId::new("cli:live")?;
    let source = Source::new(sid.clone(), "cli");
    kernel
        .gateway()
        .set_memory_token("tok-live", TokenPolicy::data_only(sid))?;
    let (session, _rx) = kernel.gateway().connect_data("tok-live", source)?;
    kernel
        .gateway()
        .handle_data_frame(
            &session,
            DataClientFrame::Send {
                idempotency_key: "live-1".to_owned(),
                parts: vec![Part::text("say hi")],
                priority: Priority::High,
                meta: proto::Map::new(),
            },
        )
        .await?;
    kernel.step().await?;

    let ch_events = storage
        .events
        .list_since(Timeline::Channel("cli:live"), 0, 10)
        .await?;
    assert_eq!(ch_events.len(), 2);
    kernel.shutdown();
    Ok(())
}
