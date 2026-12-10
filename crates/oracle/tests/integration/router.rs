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
    CatalogFetchOutcome, ModelCatalog, OracleConfig, OracleRouter, ProviderConfig, RetryPolicy,
    RouteConfig, RouteTarget, WireProtocol,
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
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"upstream overloaded mid-stream\"}}\n\n",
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
    let infer_smart = || {
        router.infer(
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
    };

    // Attempt 1: primary fails 429 pre-first-delta -> seamlessly fails over to backup!
    let ok_outcome = infer_smart().await?;
    assert_eq!(ok_outcome.turn.parts, vec![Part::text("backup ok")]);
    assert_eq!(backup.recorded().len(), 1);

    // Attempt 2 (TCP drop after delta) and Attempt 3 (in-band SSE error after delta) BOTH upgrade
    // to StreamInterrupted and never silently fail over to backup!
    for label in ["tcp drop", "sse error frame"] {
        let err = infer_smart()
            .await
            .err()
            .ok_or_else(|| format!("expected StreamInterrupted on mid-stream {label}"))?;
        assert!(matches!(
            err,
            KernelError::Oracle {
                kind: OracleErrorKind::StreamInterrupted,
                ..
            }
        ));
        assert_eq!(backup.recorded().len(), 1);
    }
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

    let first_delta = Arc::new(Notify::new());
    let cancel_bg = cancel.clone();
    let delta_wait = Arc::clone(&first_delta);
    tokio::spawn(async move {
        // Wait for BOTH the server to flush the partial tool_call chunk (`started`) AND the client
        // to receive at least one text delta before firing `CancelToken` deterministically.
        started.notified().await;
        delta_wait.notified().await;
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
            &|delta| {
                if matches!(delta, kernel::oracle::InferDelta::Text(_)) {
                    first_delta.notify_one();
                }
            },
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
                reply_to: None,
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

fn simple_infer_req<'a>(model: &'a str, context: &'a Context) -> InferRequest<'a> {
    InferRequest {
        model,
        context,
        capabilities: &[],
        temperature: None,
        max_tokens: None,
        reasoning_effort: None,
        extra: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_target_retries_transient_429_and_503_and_fails_fast_on_oversized_retry_after()
-> TestResult {
    let flaky = MockServer::start(vec![
        MockResponse::json(
            429,
            r#"{"error":{"message":"rate limited"}}"#,
            vec![("retry-after-ms".to_owned(), "15".to_owned())],
        ),
        MockResponse::json(503, r#"{"error":{"message":"backend busy"}}"#, Vec::new()),
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"recovered ok\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]),
    ])
    .await?;

    let mut cfg = OracleConfig {
        retry_policy: RetryPolicy {
            max_retries_per_target: 2,
            initial_delay_ms: 5,
            max_delay_ms: 25,
            max_retry_after_ms: 100,
        },
        ..OracleConfig::default()
    };
    cfg.providers.insert(
        "p1".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, flaky.url(), None),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = simple_ctx("retry me");

    let out = router
        .infer(simple_infer_req("p1/m1", &ctx), &blobs, &cancel, &|_| {})
        .await?;
    assert_eq!(out.turn.parts, vec![Part::text("recovered ok")]);
    assert_eq!(flaky.recorded().len(), 3);

    // Oversized Retry-After (> max_retry_after_ms) fails fast without sleeping.
    let quota_out = MockServer::start(vec![MockResponse::json(
        429,
        r#"{"error":{"message":"hourly quota exhausted"}}"#,
        vec![("retry-after".to_owned(), "3600".to_owned())],
    )])
    .await?;
    router.upsert_provider(
        "p_quota",
        ProviderConfig::new(WireProtocol::OpenAiChat, quota_out.url(), None),
    );
    let started = std::time::Instant::now();
    let err = router
        .infer(
            simple_infer_req("p_quota/m1", &ctx),
            &blobs,
            &cancel,
            &|_| {},
        )
        .await
        .err()
        .ok_or("expected RateLimited")?;
    assert!(matches!(
        err,
        KernelError::Oracle {
            kind: OracleErrorKind::RateLimited {
                retry_after_ms: Some(3_600_000)
            },
            ..
        }
    ));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "oversized retry-after should fail fast without sleeping"
    );
    assert_eq!(quota_out.recorded().len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backoff_sleep_aborts_immediately_when_cancel_token_fires() -> TestResult {
    let slow_retry = Arc::new(
        MockServer::start(vec![MockResponse::json(
            429,
            r#"{"error":{"message":"wait"}}"#,
            vec![("retry-after".to_owned(), "5".to_owned())],
        )])
        .await?,
    );
    let mut cfg = OracleConfig {
        retry_policy: RetryPolicy {
            max_retries_per_target: 2,
            initial_delay_ms: 100,
            max_delay_ms: 5_000,
            max_retry_after_ms: 10_000,
        },
        ..OracleConfig::default()
    };
    cfg.providers.insert(
        "p_cancel".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, slow_retry.url(), None),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let ctx = simple_ctx("cancel during sleep");
    let cancel_sleep = CancelToken::new();
    let cancel_bg = cancel_sleep.clone();
    let retry_probe = Arc::clone(&slow_retry);
    tokio::spawn(async move {
        while retry_probe.recorded().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        cancel_bg.cancel();
    });
    let started = std::time::Instant::now();
    let cancelled = router
        .infer(
            simple_infer_req("p_cancel/m1", &ctx),
            &blobs,
            &cancel_sleep,
            &|_| {},
        )
        .await;
    assert!(matches!(cancelled, Err(KernelError::Cancelled)));
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(slow_retry.recorded().len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_delta_sse_rate_limit_upgrades_to_stream_interrupted_without_retry_or_failover()
-> TestResult {
    let primary = MockServer::start(vec![MockResponse::sse(&[
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"half\"}}\n\n",
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"rate limit mid-stream\"}}\n\n",
    ])])
    .await?;
    let backup = MockServer::start(vec![MockResponse::sse(&[
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"must not run\"}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ])])
    .await?;

    let mut cfg = OracleConfig {
        retry_policy: RetryPolicy {
            max_retries_per_target: 2,
            initial_delay_ms: 5,
            max_delay_ms: 20,
            max_retry_after_ms: 100,
        },
        ..OracleConfig::default()
    };
    cfg.providers.insert(
        "a1".to_owned(),
        ProviderConfig::new(WireProtocol::Anthropic, primary.url(), Some("k".to_owned())),
    );
    cfg.providers.insert(
        "a2".to_owned(),
        ProviderConfig::new(WireProtocol::Anthropic, backup.url(), Some("k".to_owned())),
    );
    cfg.routes.insert(
        "claude".to_owned(),
        RouteConfig::new(vec![
            RouteTarget::new("a1", "claude-sonnet-4-5"),
            RouteTarget::new("a2", "claude-sonnet-4-5"),
        ]),
    );
    let router = OracleRouter::new(cfg)?;
    let blobs = InMemoryBlobStore::new();
    let cancel = CancelToken::new();
    let ctx = simple_ctx("hi");

    let err = router
        .infer(
            InferRequest {
                model: "claude",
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
    assert_eq!(primary.recorded().len(), 1);
    assert_eq!(backup.recorded().len(), 0);
    Ok(())
}

#[test]
fn router_exposes_sorted_route_aliases_and_supports_reasoning_override() -> TestResult {
    let mut cfg = OracleConfig::default();
    let mut provider = ProviderConfig::new(
        WireProtocol::OpenAiChat,
        "http://127.0.0.1:9",
        Some("k".to_owned()),
    );
    provider.models.insert(
        "plain-chat".to_owned(),
        oracle::ModelOverride {
            supports_reasoning: Some(false),
            ..oracle::ModelOverride::default()
        },
    );
    provider.models.insert(
        "custom-unknown".to_owned(),
        oracle::ModelOverride::default(),
    );
    cfg.providers.insert("local".to_owned(), provider);
    cfg.routes.insert(
        "smart".to_owned(),
        RouteConfig::new(vec![RouteTarget::new("local", "custom-unknown")]),
    );
    cfg.routes.insert(
        "fast".to_owned(),
        RouteConfig::new(vec![RouteTarget::new("local", "plain-chat")]),
    );

    let router = OracleRouter::new(cfg)?;
    let trait_ref: &dyn Oracle = &router;
    assert_eq!(trait_ref.route_aliases(), vec!["fast", "smart"]);
    assert_eq!(
        trait_ref
            .model("local/plain-chat")
            .and_then(|s| s.supports_reasoning),
        Some(false)
    );
    assert_eq!(
        trait_ref.model("fast").and_then(|s| s.supports_reasoning),
        Some(false)
    );
    assert_eq!(
        trait_ref
            .model("local/custom-unknown")
            .and_then(|s| s.supports_reasoning),
        None
    );
    Ok(())
}
