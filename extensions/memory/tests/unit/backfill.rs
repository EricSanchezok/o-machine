// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use om_ext_memory::{
    CandidateQueryOpts, EdgeKind, Embedder, EmbedderMode, EmbeddingCalibration, ForgetMemoryInput,
    LocalOnnxEmbedder, LocalOnnxReranker, MemoryBackend as _, MemoryKind, MemoryOrigin,
    MemoryRuntimeConfig, ModelRuntimeCoordinator, ProviderStatus, RecallEngine, RecallQuery,
    Reranker as _, RerankerMode, Result as MemoryResult, SqliteBackend, WriteMemoryInput,
    run_embedding_backfill,
};
use sdk::CancelToken;
use tempfile::tempdir;
use tokio::net::TcpListener;

use crate::DisabledReranker;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct SwitchableTestEmbedder {
    model_id: RwLock<String>,
    dim: RwLock<usize>,
    status: RwLock<ProviderStatus>,
}

impl SwitchableTestEmbedder {
    fn new(model_id: &str, dim: usize, status: ProviderStatus) -> Self {
        Self {
            model_id: RwLock::new(model_id.to_owned()),
            dim: RwLock::new(dim),
            status: RwLock::new(status),
        }
    }

    fn set_ready(&self, model_id: &str, dim: usize) {
        model_id.clone_into(
            &mut self
                .model_id
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        *self
            .dim
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = dim;
        *self
            .status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ProviderStatus::Ready;
    }

    fn vector_for(&self, text: &str) -> Vec<f32> {
        let dim = *self
            .dim
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let lower = text.to_lowercase();
        let mut vec = vec![0.0_f32; dim];
        vec[0] = 0.85;
        if lower.contains("espresso") || lower.contains("coffee") || lower.contains("咖啡") {
            vec[1] = 0.5268;
        } else if lower.contains("rust") || lower.contains("sqlite") {
            vec[2] = 0.5268;
        } else {
            vec[3] = 0.5268;
        }
        vec
    }
}

#[async_trait]
impl Embedder for SwitchableTestEmbedder {
    fn model_id(&self) -> &str {
        // Return static labels matching our test variants without holding RwLock across borrow.
        let current = self
            .model_id
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if current == "test-e5-v2" {
            "test-e5-v2"
        } else {
            "test-e5-v1"
        }
    }

    fn dim(&self) -> usize {
        *self
            .dim
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn status(&self) -> ProviderStatus {
        self.status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn embed_query(&self, text: &str) -> MemoryResult<Option<Vec<f32>>> {
        if self.status() != ProviderStatus::Ready {
            return Ok(None);
        }
        Ok(Some(self.vector_for(text)))
    }

    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        if self.status() != ProviderStatus::Ready {
            return Ok(vec![None; texts.len()]);
        }
        Ok(texts.iter().map(|t| Some(self.vector_for(t))).collect())
    }
}

fn make_unembedded(bank: &str, content: &str, ts_ms: i64) -> WriteMemoryInput {
    WriteMemoryInput {
        bank: bank.to_owned(),
        kind: MemoryKind::World,
        content: content.to_owned(),
        tags: Vec::new(),
        entities: Vec::new(),
        origin: MemoryOrigin::Explicit,
        source_actor: "foreground".to_owned(),
        confidence: 1.0,
        valid_from_ms: Some(ts_ms),
        ingested_at_ms: ts_ms,
        episode_id: None,
        stream_key: None,
        start_event_id: None,
        end_event_id: None,
        embedding: None,
        calibration: EmbeddingCalibration::default(),
    }
}

async fn seed_three_unembedded(
    backend: &SqliteBackend,
    now_ms: i64,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let m1 = backend
        .remember(make_unembedded(
            "self/prefs",
            "Morning ritual prefers double shot espresso",
            now_ms,
        ))
        .await?
        .memory;
    let m2 = backend
        .remember(make_unembedded(
            "self/prefs",
            "Favorite café serves single origin espresso beans",
            now_ms + 1_000,
        ))
        .await?
        .memory;
    backend
        .remember(make_unembedded(
            "work/o-machine",
            "SQLite WAL uses single immediate writer with reader pool",
            now_ms + 2_000,
        ))
        .await?;
    Ok((m1.id, m2.id))
}

#[tokio::test]
async fn async_backfill_hydrates_unembedded_rows_weaves_edges_and_enables_paraphrase_recall()
-> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("backfill.db")).await?);
    let embedder = Arc::new(SwitchableTestEmbedder::new(
        "test-e5-v1",
        4,
        ProviderStatus::PendingDownload,
    ));
    let reranker = Arc::new(DisabledReranker);
    let engine = RecallEngine::new(backend.clone(), embedder.clone(), reranker);
    let now_ms = 1_733_529_600_000_i64;

    // 1. Insert 3 memories while embedder is still PendingDownload.
    let (m1_id, m2_id) = seed_three_unembedded(&backend, now_ms).await?;

    let stats_before = backend.stats().await?;
    assert_eq!(stats_before.embeddings_ready, 0);
    assert_eq!(stats_before.embeddings_pending, 3);

    // Lexical recall already serves immediately during PendingDownload; cross-lingual paraphrase abstains.
    let opts = CandidateQueryOpts {
        allowed_bank_patterns: vec!["*".to_owned()],
        requested_bank_pattern: None,
        kind: None,
        tags: Vec::new(),
        since_ms: None,
        until_ms: None,
        include_historical: false,
        limit: 5,
    };
    let lexical = engine
        .search(&RecallQuery {
            query: "SQLite WAL".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: opts.clone(),
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: false,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(!lexical.abstained);

    let paraphrase_before = engine
        .search(&RecallQuery {
            query: "我早上喝什么咖啡".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: opts.clone(),
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: false,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(paraphrase_before.abstained);

    // 2. Embedder finishes loading -> run bounded backfill (batch_size = 2 -> 2 batches).
    embedder.set_ready("test-e5-v1", 4);
    let cancel = CancelToken::new();
    let summary = run_embedding_backfill(
        backend.as_ref(),
        embedder.as_ref(),
        2,
        Duration::ZERO,
        &cancel,
    )
    .await?;
    assert_eq!(summary.invalidated_rows, 0);
    assert_eq!(summary.embeddings_stored, 3);
    assert_eq!(summary.batches_processed, 2);
    assert!(summary.semantic_edges_created >= 1);

    let stats_after = backend.stats().await?;
    assert_eq!(stats_after.embeddings_ready, 3);
    assert_eq!(stats_after.embeddings_pending, 0);

    // m1 and m2 share bank `self/prefs` and high cosine -> semantic edge woven.
    let detail_m1 = backend
        .get_memory(&m1_id)
        .await?
        .ok_or("m1 detail missing")?;
    assert!(detail_m1.edges.iter().any(|e| {
        e.edge_kind == EdgeKind::Semantic && (e.src_id == m2_id || e.dst_id == m2_id)
    }));

    // 3. Cross-lingual paraphrase immediately recalls both espresso memories (TurnEmbedCache never cached None!).
    let paraphrase_after = engine
        .search(&RecallQuery {
            query: "我早上喝什么咖啡".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts,
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: true,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(!paraphrase_after.abstained);
    assert_eq!(paraphrase_after.hits.len(), 2);

    Ok(())
}

#[tokio::test]
async fn model_upgrade_reconciles_space_and_re_embeds_all_active_rows() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("upgrade.db")).await?);
    let embedder = Arc::new(SwitchableTestEmbedder::new(
        "test-e5-v1",
        4,
        ProviderStatus::Ready,
    ));
    let cancel = CancelToken::new();
    let now_ms = 1_733_529_600_000_i64;

    backend
        .remember(make_unembedded(
            "self/prefs",
            "Morning espresso preference",
            now_ms,
        ))
        .await?;
    backend
        .remember(make_unembedded(
            "work/o-machine",
            "Rust SQLite WAL backend",
            now_ms + 1_000,
        ))
        .await?;

    let first = run_embedding_backfill(
        backend.as_ref(),
        embedder.as_ref(),
        16,
        Duration::ZERO,
        &cancel,
    )
    .await?;
    assert_eq!(first.embeddings_stored, 2);
    assert_eq!(
        backend.get_meta("embedding_model").await?,
        Some("test-e5-v1".to_owned())
    );

    // Upgrade to a new model space (`test-e5-v2`, dim 8) -> clears old vectors and re-embeds cleanly.
    embedder.set_ready("test-e5-v2", 8);
    let upgraded = run_embedding_backfill(
        backend.as_ref(),
        embedder.as_ref(),
        16,
        Duration::ZERO,
        &cancel,
    )
    .await?;
    assert_eq!(upgraded.invalidated_rows, 2);
    assert_eq!(upgraded.embeddings_stored, 2);
    assert_eq!(
        backend.get_meta("embedding_model").await?,
        Some("test-e5-v2".to_owned())
    );
    assert_eq!(
        backend.get_meta("embedding_dim").await?,
        Some("8".to_owned())
    );

    let hits = backend
        .vector_search(
            &[0.85, 0.5268, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            &CandidateQueryOpts {
                allowed_bank_patterns: vec!["*".to_owned()],
                requested_bank_pattern: None,
                kind: None,
                tags: Vec::new(),
                since_ms: None,
                until_ms: None,
                include_historical: false,
                limit: 5,
            },
            0.78,
        )
        .await?;
    assert_eq!(hits.len(), 1);
    Ok(())
}

#[tokio::test]
async fn coordinator_handles_unavailable_mirror_and_disabled_hot_reload_without_blocking()
-> TestResult {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("coord.db")).await?);
    let embedder = Arc::new(LocalOnnxEmbedder::new(EmbedderMode::LocalOnnx));
    let reranker = Arc::new(LocalOnnxReranker::new(RerankerMode::LocalOnnx));

    // Deterministic loopback HTTP 500 mirror (avoids ephemeral-port reuse races).
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let mock_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let unavailable_endpoint = format!("http://{addr}");

    let cfg = MemoryRuntimeConfig {
        embedder: EmbedderMode::LocalOnnx,
        reranker: RerankerMode::LocalOnnx,
        hf_endpoint: Some(unavailable_endpoint.clone()),
        ..MemoryRuntimeConfig::default()
    };

    let coordinator = ModelRuntimeCoordinator::spawn(
        dir.path().join("models"),
        backend.clone(),
        Arc::clone(&embedder),
        Arc::clone(&reranker),
        cfg,
        false,
    );

    // Wait for the non-blocking worker to hit HTTP 500 and surface Unavailable.
    let unavail_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < unavail_deadline {
        if matches!(embedder.status(), ProviderStatus::Unavailable { .. }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(matches!(
        embedder.status(),
        ProviderStatus::Unavailable { .. }
    ));
    assert_eq!(
        coordinator.resolved_hf_endpoint(),
        Some(unavailable_endpoint)
    );

    // Hot-reload to disabled clears sessions and resets status immediately.
    coordinator.notify_config_changed(MemoryRuntimeConfig {
        embedder: EmbedderMode::Disabled,
        reranker: RerankerMode::Disabled,
        hf_endpoint: None,
        ..MemoryRuntimeConfig::default()
    });
    let disabled_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < disabled_deadline {
        if embedder.status() == ProviderStatus::Disabled
            && reranker.status() == ProviderStatus::Disabled
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(embedder.status(), ProviderStatus::Disabled);
    assert_eq!(reranker.status(), ProviderStatus::Disabled);
    assert_eq!(coordinator.resolved_hf_endpoint(), None);

    coordinator.shutdown().await;
    mock_server.abort();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn supervised_coordinator_waits_for_initial_config_before_external_probe() -> TestResult {
    use std::sync::atomic::AtomicUsize;

    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("supervised.db")).await?);
    let embedder = Arc::new(LocalOnnxEmbedder::new(EmbedderMode::LocalOnnx));
    let reranker = Arc::new(LocalOnnxReranker::new(RerankerMode::LocalOnnx));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let server = tokio::spawn(async move {
        while let Ok((_stream, _)) = listener.accept().await {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        }
    });

    let cfg = MemoryRuntimeConfig {
        embedder: EmbedderMode::LocalOnnx,
        reranker: RerankerMode::LocalOnnx,
        hf_endpoint: Some(format!("http://{addr}")),
        ..MemoryRuntimeConfig::default()
    };
    let coordinator = ModelRuntimeCoordinator::spawn(
        dir.path().join("models"),
        backend,
        Arc::clone(&embedder),
        Arc::clone(&reranker),
        cfg,
        true,
    );

    // Advance virtual time well past immediate scheduling while staying inside the 5s startup grace
    // window: `await_initial_config` must hold back any outbound probe until host config arrives.
    tokio::time::advance(Duration::from_millis(100)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "await_initial_config must suppress outbound mirror probes before initial config"
    );

    // Host delivers `embedder = disabled` before the grace window elapses.
    coordinator.notify_config_changed(MemoryRuntimeConfig {
        embedder: EmbedderMode::Disabled,
        reranker: RerankerMode::Disabled,
        hf_endpoint: None,
        ..MemoryRuntimeConfig::default()
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if embedder.status() == ProviderStatus::Disabled
            && reranker.status() == ProviderStatus::Disabled
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(embedder.status(), ProviderStatus::Disabled);
    assert_eq!(reranker.status(), ProviderStatus::Disabled);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    coordinator.shutdown().await;
    server.abort();
    Ok(())
}

struct ForgetFirstBatchEmbedder {
    backend: Arc<SqliteBackend>,
    forget_ids: Vec<String>,
    did_forget: AtomicBool,
}

#[async_trait]
impl Embedder for ForgetFirstBatchEmbedder {
    fn model_id(&self) -> &'static str {
        "test-forget-race"
    }

    fn dim(&self) -> usize {
        4
    }

    fn status(&self) -> ProviderStatus {
        ProviderStatus::Ready
    }

    async fn embed_query(&self, _text: &str) -> MemoryResult<Option<Vec<f32>>> {
        Ok(Some(vec![1.0, 0.0, 0.0, 0.0]))
    }

    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        if !self.did_forget.swap(true, Ordering::SeqCst) {
            for id in &self.forget_ids {
                let _ = self
                    .backend
                    .forget(ForgetMemoryInput {
                        memory_id: id.clone(),
                        now_ms: 1_733_529_700_000,
                        superseded_by: None,
                    })
                    .await?;
            }
        }
        Ok(vec![Some(vec![1.0, 0.0, 0.0, 0.0]); texts.len()])
    }
}

#[tokio::test]
async fn backfill_continues_when_entire_batch_is_forgotten_concurrently() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("concurrent_forget.db")).await?);
    let now_ms = 1_733_529_600_000_i64;

    let mut ids = Vec::new();
    for i in 0..4_i64 {
        let mem = backend
            .remember(make_unembedded(
                "work/backfill",
                &format!("Backfill memory item #{i}"),
                now_ms + i * 1_000,
            ))
            .await?
            .memory;
        ids.push(mem.id);
    }

    // `list_unembedded_memories(2)` returns newest 2 first (`ids[3]`, `ids[2]`).
    // Forgetting both concurrently during batch 1 yields `embeddings_stored == 0`,
    // yet backfill MUST continue and embed `ids[1]` and `ids[0]` in batch 2.
    let embedder = ForgetFirstBatchEmbedder {
        backend: Arc::clone(&backend),
        forget_ids: vec![ids[3].clone(), ids[2].clone()],
        did_forget: AtomicBool::new(false),
    };
    let cancel = CancelToken::new();
    let summary =
        run_embedding_backfill(backend.as_ref(), &embedder, 2, Duration::ZERO, &cancel).await?;

    assert_eq!(summary.embeddings_stored, 2);
    assert_eq!(summary.batches_processed, 2);
    let stats = backend.stats().await?;
    assert_eq!(stats.embeddings_ready, 2);
    assert_eq!(stats.embeddings_pending, 0);
    Ok(())
}
