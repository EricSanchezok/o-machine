// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for [`OracleRouter::probe_model`] covering live success, auth failures,
//! hard timeout cancellation, and input validation.

use std::sync::Arc;
use std::time::Duration;

use kernel::{CancelToken, KernelError, OracleErrorKind};
use oracle::{OracleConfig, OracleRouter, ProviderConfig, WireProtocol};
use tokio::sync::Notify;

use crate::TestResult;
use crate::mock_server::{MockResponse, MockServer, StreamPiece};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_model_verifies_live_stream_classifies_auth_and_enforces_timeout() -> TestResult {
    let gate = Arc::new(Notify::new());
    let cancel_started = Arc::new(Notify::new());
    let cancel_gate = Arc::new(Notify::new());
    let server = MockServer::start(vec![
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"OK.\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]),
        MockResponse::json(
            401,
            r#"{"error":{"message":"invalid api key"}}"#,
            Vec::new(),
        ),
        MockResponse::sse_pieces(vec![StreamPiece::Wait {
            started: Some(Arc::clone(&cancel_started)),
            release: Arc::clone(&cancel_gate),
        }]),
    ])
    .await?;
    // Isolate Step 3's timeout test on its own MockServer so timing out before request accept
    // can never desynchronize `server`'s response queue for Step 4.
    let slow_server = MockServer::start(vec![MockResponse::sse_pieces(vec![StreamPiece::Wait {
        started: None,
        release: Arc::clone(&gate),
    }])])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "demo".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiChat,
            server.url(),
            Some("sk-demo".into()),
        ),
    );
    cfg.providers.insert(
        "slow".to_owned(),
        ProviderConfig::new(
            WireProtocol::OpenAiChat,
            slow_server.url(),
            Some("sk-demo".into()),
        ),
    );
    let router = OracleRouter::new(cfg)?;

    // 1. Live streaming success.
    let report = router
        .probe_model("demo/test-model", Duration::from_secs(5))
        .await?;
    assert_eq!(report.provider, "demo");
    assert_eq!(report.model, "test-model");
    assert_eq!(report.reply_preview, "OK.");

    // 2. HTTP 401 classified cleanly as AuthFailed error.
    let auth_err = router
        .probe_model("demo/test-model", Duration::from_secs(5))
        .await
        .err()
        .ok_or("expected AuthFailed error")?;
    assert!(matches!(
        auth_err,
        KernelError::Oracle {
            kind: OracleErrorKind::AuthFailed,
            ..
        }
    ));

    // 3. Hanging stream cancels cleanly at timeout ceiling.
    let timeout_err = router
        .probe_model("slow/test-model", Duration::from_millis(120))
        .await
        .err()
        .ok_or("expected timeout error")?;
    gate.notify_one();
    assert!(matches!(
        timeout_err,
        KernelError::Oracle {
            kind: OracleErrorKind::Timeout,
            ..
        }
    ));
    assert!(timeout_err.to_string().contains("timed out"));

    // 4. Cooperative CancelToken aborts live probe immediately.
    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();
    let started_wait = Arc::clone(&cancel_started);
    tokio::spawn(async move {
        started_wait.notified().await;
        cancel_trigger.cancel();
    });
    let cancelled = router
        .probe_model_with_cancel("demo/test-model", Duration::from_secs(10), &cancel)
        .await;
    cancel_gate.notify_one();
    assert!(matches!(cancelled, Err(KernelError::Cancelled)));

    // 5. Input guards reject empty model & zero timeout.
    assert!(matches!(
        router.probe_model("  ", Duration::from_secs(1)).await,
        Err(KernelError::InvalidArgument(_))
    ));
    assert!(matches!(
        router.probe_model("demo/test-model", Duration::ZERO).await,
        Err(KernelError::InvalidArgument(_))
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_model_runs_single_shot_without_masking_transient_503_via_retries() -> TestResult {
    let server = MockServer::start(vec![
        MockResponse::json(503, r#"{"error":{"message":"unavailable"}}"#, Vec::new()),
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"should never be reached\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]),
    ])
    .await?;

    let mut cfg = OracleConfig::default();
    cfg.providers.insert(
        "flaky".to_owned(),
        ProviderConfig::new(WireProtocol::OpenAiChat, server.url(), None),
    );
    let router = OracleRouter::new(cfg)?;
    let err = router
        .probe_model("flaky/m1", Duration::from_secs(5))
        .await
        .err()
        .ok_or("expected Unavailable error on single-shot probe")?;
    assert!(matches!(
        err,
        KernelError::Oracle {
            kind: OracleErrorKind::Unavailable,
            ..
        }
    ));
    assert_eq!(
        server.recorded().len(),
        1,
        "probe_model must not hide flaky endpoints behind retries"
    );
    Ok(())
}
