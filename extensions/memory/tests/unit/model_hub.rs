// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fmt::Write as _;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use om_ext_memory::model::onnx::{AbandonOnDropGuard, HotYieldGate};
use om_ext_memory::{
    CachedModelPaths, E5_SMALL_INT8_BUNDLE, Embedder as _, EmbedderMode, HF_CHINA_MIRROR_ENDPOINT,
    HF_GLOBAL_ENDPOINT, LocalOnnxEmbedder, LocalOnnxReranker, MMARCO_MINILM_INT8_BUNDLE,
    MemoryError, MemoryRuntimeConfig, ModelArtifactSpec, ModelBundleSpec, ProviderStatus,
    Reranker as _, RerankerMode, build_artifact_url, dot_product, ensure_model_bundle,
    extract_reranker_logits, mean_pool_and_normalize, select_hf_endpoint, sigmoid_score,
};
use sdk::CancelToken;
use sha2::{Digest as _, Sha256};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[test]
fn hf_endpoint_selector_handles_explicit_fast_blocked_degraded_and_offline() {
    assert_eq!(
        select_hf_endpoint(
            Some("  https://mirror.internal/hf/// "),
            Some(Duration::from_millis(20)),
            Some(Duration::from_millis(10)),
        ),
        "https://mirror.internal/hf"
    );
    assert_eq!(
        select_hf_endpoint(
            None,
            Some(Duration::from_millis(180)),
            Some(Duration::from_millis(30)),
        ),
        HF_GLOBAL_ENDPOINT
    );
    assert_eq!(
        select_hf_endpoint(None, None, Some(Duration::from_millis(120))),
        HF_CHINA_MIRROR_ENDPOINT
    );
    assert_eq!(
        select_hf_endpoint(
            None,
            Some(Duration::from_millis(900)),
            Some(Duration::from_millis(150)),
        ),
        HF_CHINA_MIRROR_ENDPOINT
    );
    assert_eq!(
        select_hf_endpoint(
            None,
            Some(Duration::from_millis(550)),
            Some(Duration::from_millis(100)),
        ),
        HF_GLOBAL_ENDPOINT
    );
    assert_eq!(select_hf_endpoint(None, None, None), HF_GLOBAL_ENDPOINT);

    let url = build_artifact_url(
        "https://hf-mirror.com/",
        &E5_SMALL_INT8_BUNDLE,
        &E5_SMALL_INT8_BUNDLE.model_file,
    );
    assert_eq!(
        url,
        "https://hf-mirror.com/Xenova/multilingual-e5-small/resolve/main/onnx/model_int8.onnx"
    );
    assert_eq!(E5_SMALL_INT8_BUNDLE.model_file.sha256.len(), 64);
    assert_eq!(E5_SMALL_INT8_BUNDLE.tokenizer_file.sha256.len(), 64);
    assert_eq!(MMARCO_MINILM_INT8_BUNDLE.model_file.sha256.len(), 64);
    assert_eq!(MMARCO_MINILM_INT8_BUNDLE.tokenizer_file.sha256.len(), 64);
}

#[test]
fn pure_onnx_pooling_sigmoid_and_logit_extraction_are_numerically_sound() -> TestResult {
    // Batch=2, seq_len=3, dim=2:
    // Row 0: tokens [1, 0], [3, 0], [99, 99] with mask [1, 1, 0] -> mean [2, 0] -> norm [1, 0].
    // Row 1: tokens [0, 3], [0, 4], [0, 5]   with mask [1, 0, 1] -> mean [0, 4] -> norm [0, 1].
    let hidden = vec![
        1.0, 0.0, 3.0, 0.0, 99.0, 99.0, // row 0
        0.0, 3.0, 0.0, 4.0, 0.0, 5.0, // row 1
    ];
    let mask = vec![1, 1, 0, 1, 0, 1];
    let pooled = mean_pool_and_normalize(&hidden, &mask, 2, 3, 2)?;
    assert_eq!(pooled.len(), 2);
    assert!((pooled[0][0] - 1.0).abs() < 1e-6);
    assert!(pooled[0][1].abs() < 1e-6);
    assert!(pooled[1][0].abs() < 1e-6);
    assert!((pooled[1][1] - 1.0).abs() < 1e-6);
    assert!((dot_product(&pooled[0], &pooled[0]) - 1.0).abs() < 1e-6);

    assert!((sigmoid_score(0.0) - 0.5).abs() < 1e-6);
    assert!(sigmoid_score(100.0) > 0.9999);
    assert!(sigmoid_score(-100.0) < 0.0001);
    assert_eq!(sigmoid_score(f32::NAN).to_bits(), 0.0_f32.to_bits());

    assert_eq!(
        extract_reranker_logits(&[2], &[0.5, -1.0], 2)?,
        vec![0.5, -1.0]
    );
    assert_eq!(
        extract_reranker_logits(&[2, 1], &[0.5, -1.0], 2)?,
        vec![0.5, -1.0]
    );
    assert_eq!(
        extract_reranker_logits(&[2, 2], &[-0.5, 1.2, 2.0, -0.3], 2)?,
        vec![1.2, -0.3]
    );
    assert!(extract_reranker_logits(&[1, 1], &[0.5], 2).is_err());
    Ok(())
}

#[tokio::test]
async fn local_onnx_providers_degrade_gracefully_and_react_to_hot_config() -> TestResult {
    let embedder = LocalOnnxEmbedder::new(EmbedderMode::LocalOnnx);
    assert_eq!(embedder.status(), ProviderStatus::PendingDownload);
    assert!(embedder.embed_query("hello").await?.is_none());
    assert_eq!(
        embedder.embed_passages(&["a".to_owned()]).await?,
        vec![None]
    );

    let reranker = LocalOnnxReranker::new(RerankerMode::LocalOnnx);
    assert_eq!(reranker.status(), ProviderStatus::PendingDownload);
    assert!(reranker.score_pairs("q", &["p"]).await?.is_none());

    let disabled_cfg = MemoryRuntimeConfig {
        embedder: EmbedderMode::Disabled,
        reranker: RerankerMode::Disabled,
        ..MemoryRuntimeConfig::default()
    };
    embedder.apply_config(&disabled_cfg);
    reranker.apply_config(&disabled_cfg);
    assert_eq!(embedder.status(), ProviderStatus::Disabled);
    assert_eq!(reranker.status(), ProviderStatus::Disabled);

    // Regression: sticky Disabled state must never be overwritten by in-flight background transitions.
    assert!(!embedder.try_set_pending_download());
    assert!(!embedder.try_set_loading());
    assert!(!embedder.try_set_unavailable("stale error"));
    assert!(!reranker.try_set_pending_download());
    assert!(!reranker.try_set_loading());
    assert!(!reranker.try_set_unavailable("stale error"));
    let bogus_paths = CachedModelPaths {
        model_path: std::path::PathBuf::from("/nonexistent/model.onnx"),
        tokenizer_path: std::path::PathBuf::from("/nonexistent/tokenizer.json"),
    };
    embedder.load_from_paths(bogus_paths.clone()).await?;
    reranker.load_from_paths(bogus_paths).await?;
    assert_eq!(embedder.status(), ProviderStatus::Disabled);
    assert_eq!(reranker.status(), ProviderStatus::Disabled);

    embedder.apply_config(&MemoryRuntimeConfig::default());
    reranker.apply_config(&MemoryRuntimeConfig::default());
    assert_eq!(embedder.status(), ProviderStatus::PendingDownload);
    assert_eq!(reranker.status(), ProviderStatus::Disabled);

    reranker.apply_config(&MemoryRuntimeConfig {
        reranker: RerankerMode::LocalOnnx,
        ..MemoryRuntimeConfig::default()
    });
    assert_eq!(reranker.status(), ProviderStatus::PendingDownload);
    Ok(())
}

async fn spawn_static_http_server(
    model_body: Vec<u8>,
    tokenizer_body: Vec<u8>,
) -> Result<(String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let requests = Arc::new(AtomicUsize::new(0));
    let req_counter = Arc::clone(&requests);

    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let m_body = model_body.clone();
            let t_body = tokenizer_body.clone();
            let counter = Arc::clone(&req_counter);
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let (status, body) = if path.ends_with("/onnx/model.onnx") {
                    ("200 OK", m_body.as_slice())
                } else if path.ends_with("/tokenizer.json") {
                    ("200 OK", t_body.as_slice())
                } else {
                    ("404 Not Found", &b"not found"[..])
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(body).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    Ok((format!("http://{addr}"), requests, task))
}

#[tokio::test]
async fn downloader_verifies_sha256_reuses_cache_and_cleans_up_corrupt_partials() -> TestResult {
    let model_bytes = b"fake-onnx-binary-payload-v1".to_vec();
    let tok_bytes = b"{\"version\":\"1.0\"}".to_vec();
    let model_sha = Box::leak(sha256_hex(&model_bytes).into_boxed_str());
    let tok_sha = Box::leak(sha256_hex(&tok_bytes).into_boxed_str());

    let bundle = ModelBundleSpec {
        model_id: "test/model:int8",
        slug: "test-model-int8",
        repo_id: "org/test-model",
        revision: "main",
        model_file: ModelArtifactSpec {
            repo_path: "onnx/model.onnx",
            local_filename: "model.onnx",
            sha256: model_sha,
            expected_bytes: u64::try_from(model_bytes.len())?,
        },
        tokenizer_file: ModelArtifactSpec {
            repo_path: "tokenizer.json",
            local_filename: "tokenizer.json",
            sha256: tok_sha,
            expected_bytes: u64::try_from(tok_bytes.len())?,
        },
    };

    let (base_url, req_count, server_task) =
        spawn_static_http_server(model_bytes.clone(), tok_bytes.clone()).await?;
    let dir = tempdir()?;
    let cancel = CancelToken::new();

    // 1. First download fetches both files and verifies exact SHA-256.
    let paths = ensure_model_bundle(dir.path(), &bundle, &base_url, &cancel).await?;
    assert_eq!(req_count.load(Ordering::SeqCst), 2);
    assert_eq!(fs::read(&paths.model_path)?, model_bytes);
    assert_eq!(fs::read(&paths.tokenizer_path)?, tok_bytes);
    assert!(!dir.path().join("test-model-int8/model.onnx.part").exists());

    // 2. Second call hits fast sidecar stamp cache with zero network traffic.
    let paths2 = ensure_model_bundle(dir.path(), &bundle, &base_url, &cancel).await?;
    assert_eq!(paths2, paths);
    assert_eq!(req_count.load(Ordering::SeqCst), 2);

    // 3. Removing sidecar stamp triggers offline SHA-256 re-verification with zero network traffic.
    fs::remove_file(dir.path().join("test-model-int8/model.onnx.verified"))?;
    let _paths3 = ensure_model_bundle(dir.path(), &bundle, &base_url, &cancel).await?;
    assert_eq!(req_count.load(Ordering::SeqCst), 2);

    server_task.abort();

    // 4. Corrupted server payload fails SHA-256 check and cleans up `.part` cleanly.
    let (bad_url, _, bad_server) =
        spawn_static_http_server(b"corrupted-payload-bytes-xxx".to_vec(), tok_bytes).await?;
    let bad_dir = tempdir()?;
    let err = ensure_model_bundle(bad_dir.path(), &bundle, &bad_url, &cancel).await;
    assert!(matches!(err, Err(MemoryError::Embedder(_))));
    assert!(!bad_dir.path().join("test-model-int8/model.onnx").exists());
    assert!(
        !bad_dir
            .path()
            .join("test-model-int8/model.onnx.part")
            .exists()
    );
    bad_server.abort();

    // 5. Pre-cancelled token aborts cleanly before opening HTTP connections.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let empty_dir = tempdir()?;
    let res = ensure_model_bundle(empty_dir.path(), &bundle, &base_url, &cancelled).await;
    assert!(matches!(res, Err(MemoryError::Cancelled)));

    // 6. Oversized server stream aborts immediately mid-download and removes temporary `.part.*` files.
    let oversized_body = vec![b'X'; model_bytes.len() + 4_096];
    let (big_url, _, big_server) =
        spawn_static_http_server(oversized_body, b"{\"version\":\"1.0\"}".to_vec()).await?;
    let big_dir = tempdir()?;
    let err = ensure_model_bundle(big_dir.path(), &bundle, &big_url, &cancel).await;
    assert!(
        matches!(&err, Err(MemoryError::Embedder(msg)) if msg.contains("exceeded expected byte length"))
    );
    let bundle_dir = big_dir.path().join("test-model-int8");
    let remaining_entries: Vec<_> = fs::read_dir(&bundle_dir)?.collect();
    assert!(remaining_entries.is_empty());
    big_server.abort();
    Ok(())
}

#[tokio::test]
async fn ensure_model_bundle_sweeps_stale_part_files() -> TestResult {
    let model_bytes = b"cached-onnx-bytes-v1".to_vec();
    let tok_bytes = b"{\"version\":\"1.0\"}".to_vec();
    let model_sha = Box::leak(sha256_hex(&model_bytes).into_boxed_str());
    let tok_sha = Box::leak(sha256_hex(&tok_bytes).into_boxed_str());

    let bundle = ModelBundleSpec {
        model_id: "test/sweep:int8",
        slug: "test-sweep-int8",
        repo_id: "org/test-sweep",
        revision: "main",
        model_file: ModelArtifactSpec {
            repo_path: "onnx/model.onnx",
            local_filename: "model.onnx",
            sha256: model_sha,
            expected_bytes: u64::try_from(model_bytes.len())?,
        },
        tokenizer_file: ModelArtifactSpec {
            repo_path: "tokenizer.json",
            local_filename: "tokenizer.json",
            sha256: tok_sha,
            expected_bytes: u64::try_from(tok_bytes.len())?,
        },
    };

    let dir = tempdir()?;
    let bundle_dir = dir.path().join(bundle.slug);
    fs::create_dir_all(&bundle_dir)?;
    fs::write(bundle_dir.join("model.onnx"), &model_bytes)?;
    fs::write(bundle_dir.join("tokenizer.json"), &tok_bytes)?;
    let stale_model_part = bundle_dir.join("model.onnx.part.99999.deadbeef01234567");
    let stale_tok_part = bundle_dir.join("tokenizer.json.part.99999.cafebabe01234567");
    let unrelated = bundle_dir.join("README.txt");
    fs::write(&stale_model_part, b"partial-junk")?;
    fs::write(&stale_tok_part, b"partial-junk")?;
    fs::write(&unrelated, b"keep-me")?;

    let cancel = CancelToken::new();
    let paths = ensure_model_bundle(dir.path(), &bundle, "http://127.0.0.1:1", &cancel).await?;
    assert!(paths.model_path.exists());
    assert!(paths.tokenizer_path.exists());
    assert!(!stale_model_part.exists());
    assert!(!stale_tok_part.exists());
    assert!(unrelated.exists());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_yield_gate_wakes_immediately_without_lost_wakeup_and_abandon_guard_tracks_drop()
-> TestResult {
    // 1. AbandonOnDropGuard marks abandoned on early drop, but stays false when mark_completed() is called.
    let dropped_flag = {
        let guard = AbandonOnDropGuard::new();
        let flag = guard.abandoned_flag();
        assert!(!flag.load(Ordering::Acquire));
        flag
    };
    assert!(dropped_flag.load(Ordering::Acquire));

    let completed_flag = {
        let mut guard = AbandonOnDropGuard::new();
        let flag = guard.abandoned_flag();
        guard.mark_completed();
        flag
    };
    assert!(!completed_flag.load(Ordering::Acquire));

    // 2. Repeated concurrent enter_hot / drop / wait_for_hot_idle interleavings must never suffer a
    //    2s lost-wakeup stall on `Notify::notified()`.
    let gate = Arc::new(HotYieldGate::new());
    tokio::time::timeout(Duration::from_secs(5), async {
        for _ in 0..64 {
            let gate_hot = Arc::clone(&gate);
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let hot_task = tokio::spawn(async move {
                let mut guard = gate_hot.enter_hot();
                let _ = entered_tx.send(());
                tokio::task::yield_now().await;
                guard.mark_completed();
                drop(guard);
            });
            let _ = entered_rx.await;
            gate.wait_for_hot_idle().await;
            hot_task.await?;
        }
        Ok::<(), tokio::task::JoinError>(())
    })
    .await
    .map_err(|_| "wait_for_hot_idle stalled (possible lost wakeup)")??;
    Ok(())
}
