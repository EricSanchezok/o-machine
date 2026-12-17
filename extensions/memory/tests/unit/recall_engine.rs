// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use om_ext_memory::backend::graph::GraphCache;
use om_ext_memory::model::onnx::AbandonOnDropGuard;
use om_ext_memory::{
    CandidateQueryOpts, EdgeKind, Embedder, EmbeddingCalibration, MemoryBackend as _, MemoryHit,
    MemoryKind, MemoryOrigin, MemoryRecord, ProviderStatus, RecallEngine, RecallQuery, Reranker,
    Result as MemoryResult, SqliteBackend, WriteMemoryInput, format_utc_date,
    is_short_or_anaphoric, is_trivial_ack, pack_recalled_memory_xml, parse_temporal_cue,
};
use tempfile::tempdir;

use crate::{DisabledEmbedder, DisabledReranker};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Deterministic unit-test embedder simulating E5's compressed `[0.70, 1.0]` cosine space
/// and counting invocations to prove per-turn memoization across sibling hooks.
struct DeterministicEmbedder {
    calls: AtomicUsize,
}

impl DeterministicEmbedder {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn vector_for(text: &str) -> Vec<f32> {
        // Basis with strong shared baseline axis (dim 0 = 0.85) simulating E5 ~0.72 baseline cosine
        // between unrelated queries, while matched domains share orthogonal signal axes.
        let lower = text.to_lowercase();
        if lower.contains("espresso") || lower.contains("coffee") || lower.contains("咖啡") {
            vec![0.85, 0.5268, 0.0, 0.0]
        } else if lower.contains("weather") || lower.contains("天气") {
            // Cosine with coffee vector is 0.85 * 0.85 = 0.7225 (< 0.78 E5 min_admit_sim!).
            vec![0.85, 0.0, 0.5268, 0.0]
        } else if lower.contains("quantum") {
            vec![0.85, 0.0, 0.0, 0.5268]
        } else {
            vec![0.85, 0.0, 0.0, -0.5268]
        }
    }
}

#[async_trait]
impl Embedder for DeterministicEmbedder {
    fn model_id(&self) -> &'static str {
        "test-e5-small"
    }

    fn dim(&self) -> usize {
        4
    }

    fn status(&self) -> ProviderStatus {
        ProviderStatus::Ready
    }

    async fn embed_query(&self, text: &str) -> MemoryResult<Option<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Self::vector_for(text)))
    }

    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        Ok(texts.iter().map(|t| Some(Self::vector_for(t))).collect())
    }
}

struct ThresholdReranker {
    score_for_match: f32,
}

#[async_trait]
impl Reranker for ThresholdReranker {
    fn model_id(&self) -> &'static str {
        "test-mmarco"
    }

    fn status(&self) -> ProviderStatus {
        ProviderStatus::Ready
    }

    async fn score_pairs(&self, _query: &str, passages: &[&str]) -> MemoryResult<Option<Vec<f32>>> {
        Ok(Some(vec![self.score_for_match; passages.len()]))
    }
}

#[tokio::test]
async fn e5_baseline_cosine_abstains_while_paraphrase_admits_and_memoizes() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("recall.db")).await?);
    let embedder = Arc::new(DeterministicEmbedder::new());
    let reranker = Arc::new(DisabledReranker);
    let engine = RecallEngine::new(backend.clone(), embedder.clone(), reranker);

    let now_ms = 1_733_529_600_000_i64; // 2024-12-07T00:00:00Z
    let coffee_vec = embedder.embed_passages(&["espresso".to_owned()]).await?[0].clone();
    backend
        .remember(WriteMemoryInput {
            bank: "self/prefs".to_owned(),
            kind: MemoryKind::World,
            content: "Morning ritual prefers double shot espresso".to_owned(),
            tags: vec!["preference".to_owned()],
            entities: vec!["Espresso".to_owned()],
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: coffee_vec,
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let base_opts = CandidateQueryOpts {
        allowed_bank_patterns: vec!["self/*".to_owned()],
        requested_bank_pattern: None,
        kind: None,
        tags: Vec::new(),
        since_ms: None,
        until_ms: None,
        include_historical: false,
        limit: 8,
    };

    // 1. Unrelated query with ~0.7225 E5 baseline cosine MUST abstain cleanly (recency never forces hits).
    let unrelated = engine
        .search(&RecallQuery {
            query: "What is the weather forecast tomorrow?".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: base_opts.clone(),
            now_ms,
            recency_alpha: 0.5,
            allow_fast_skip: true,
            use_coreference: true,
            explain: true,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(unrelated.abstained);
    assert_eq!(unrelated.hits, Vec::new());

    // 2. Cross-lingual paraphrase ("咖啡") has ZERO lexical overlap with "espresso" but cosine 1.0 -> admits!
    let before_calls = embedder.call_count();
    let paraphrase = engine
        .search(&RecallQuery {
            query: "我早上喝什么咖啡".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: base_opts.clone(),
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: true,
            use_coreference: false,
            explain: true,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(!paraphrase.abstained);
    assert_eq!(paraphrase.hits.len(), 1);
    let explain = paraphrase.hits[0]
        .explain
        .as_ref()
        .ok_or("explain missing")?;
    assert!(explain.vector_sim.is_some_and(|s| s >= 0.99));
    assert!(explain.admitted);

    // 3. Re-querying the same turn from a sibling hook reuses TurnEmbedCache (zero extra embedder calls!).
    let _sibling = engine
        .search(&RecallQuery {
            query: "我早上喝什么咖啡".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: base_opts.clone(),
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: true,
            use_coreference: false,
            explain: false,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert_eq!(embedder.call_count(), before_calls + 1);

    // 4. Trivial ack fast-skip returns empty without calling embedder.
    let ack = engine
        .search(&RecallQuery {
            query: "好的！".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: base_opts,
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: true,
            use_coreference: true,
            explain: false,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(ack.abstained);
    assert_eq!(embedder.call_count(), before_calls + 1);

    Ok(())
}

#[tokio::test]
async fn reranker_low_probability_forces_abstention() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("rerank.db")).await?);
    let embedder = Arc::new(DeterministicEmbedder::new());
    let low_reranker = Arc::new(ThresholdReranker {
        score_for_match: 0.12,
    });
    let engine = RecallEngine::new(backend.clone(), embedder, low_reranker);

    let now_ms = 1_733_529_600_000_i64;
    backend
        .remember(WriteMemoryInput {
            bank: "self/private".to_owned(),
            kind: MemoryKind::World,
            content: "Project Helios deadline moved to Friday".to_owned(),
            tags: Vec::new(),
            entities: vec!["Helios".to_owned()],
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: None,
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let resp = engine
        .search(&RecallQuery {
            query: "Helios deadline".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: CandidateQueryOpts {
                allowed_bank_patterns: vec!["*".to_owned()],
                requested_bank_pattern: None,
                kind: None,
                tags: Vec::new(),
                since_ms: None,
                until_ms: None,
                include_historical: false,
                limit: 5,
            },
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: true,
            embed_timeout: None,
            limit: 5,
        })
        .await?;
    assert!(resp.abstained);
    assert_eq!(resp.hits, Vec::new());
    assert!(resp.candidates_evaluated >= 1);
    Ok(())
}

#[test]
fn graph_spreading_activation_is_hub_damped_and_prunes_disallowed_banks() {
    let mut graph = GraphCache::new();
    graph.register_memory("m_seed".to_owned(), "work/o-machine".to_owned());
    graph.register_memory("m_hop1".to_owned(), "work/o-machine".to_owned());
    graph.register_memory("m_hop2".to_owned(), "work/o-machine".to_owned());
    graph.register_memory("m_secret".to_owned(), "self/private".to_owned());
    graph.register_memory("m_via_secret".to_owned(), "work/o-machine".to_owned());

    graph.add_edge("m_seed", "m_hop1", EdgeKind::Causal, 1.0);
    graph.add_edge("m_hop1", "m_hop2", EdgeKind::Entity, 1.0);
    // Cross-bank path through `self/private` must NEVER leak when bank_filter only allows `work/*`.
    graph.add_edge("m_seed", "m_secret", EdgeKind::Entity, 1.0);
    graph.add_edge("m_secret", "m_via_secret", EdgeKind::Causal, 1.0);

    let hits = graph.spread_activation(
        &[("m_seed".to_owned(), 1.0)],
        |bank| bank.starts_with("work/"),
        2,
        10,
    );
    let ids: Vec<&str> = hits.iter().map(|(id, _, _)| id.as_str()).collect();
    assert!(ids.contains(&"m_seed"));
    assert!(ids.contains(&"m_hop1"));
    assert!(ids.contains(&"m_hop2"));
    assert!(!ids.contains(&"m_secret"));
    assert!(!ids.contains(&"m_via_secret"));

    let seed_hit = hits.iter().find(|(id, _, _)| id == "m_seed");
    let hop1_hit = hits.iter().find(|(id, _, _)| id == "m_hop1");
    assert!(seed_hit.is_some_and(|(_, _, prop)| !prop));
    assert!(hop1_hit.is_some_and(|(_, _, prop)| *prop));
}

#[tokio::test]
async fn isolated_bm25_seed_does_not_bypass_fallback_lexical_floor() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("iso_bm25.db")).await?);
    let now_ms = 1_796_644_800_000_i64;

    // Single isolated memory with NO entities and NO graph neighbors sharing only 1/4 tokens
    // (`rust`) with the query (~0.25 lexical overlap, >= 0.20 but < 0.34).
    backend
        .remember(WriteMemoryInput {
            bank: "work/o-machine".to_owned(),
            kind: MemoryKind::World,
            content: "Rust compiler toolchain installed on workstation".to_owned(),
            tags: Vec::new(),
            entities: Vec::new(),
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: None,
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let engine = RecallEngine::new(
        backend,
        Arc::new(DisabledEmbedder),
        Arc::new(DisabledReranker),
    );
    let resp = engine
        .search(&RecallQuery {
            query: "rust aerospace orbital telemetry".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: CandidateQueryOpts {
                allowed_bank_patterns: vec!["work/*".to_owned()],
                requested_bank_pattern: None,
                kind: None,
                tags: Vec::new(),
                since_ms: None,
                until_ms: None,
                include_historical: false,
                limit: 5,
            },
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: true,
            embed_timeout: None,
            limit: 5,
        })
        .await?;

    // Isolated BM25 seed self-activation must NOT trigger `graph_pass` to drop the 0.34 floor.
    assert!(resp.abstained);
    assert_eq!(resp.hits, Vec::new());
    Ok(())
}

#[test]
fn temporal_cues_coreference_helpers_and_utf8_xml_budget_behave_accurately() -> TestResult {
    assert!(is_trivial_ack("ok!"));
    assert!(is_trivial_ack("好的。"));
    assert!(!is_trivial_ack("帮我查一下 Rust 的异步锁"));
    assert!(is_short_or_anaphoric("那个怎么改？"));
    assert!(!is_short_or_anaphoric(
        "Explain how SQLite WAL handles concurrent readers and single immediate writers"
    ));

    // Anchor: 2026-12-07T12:00:00Z
    let now_ms = 1_796_644_800_000_i64;
    assert_eq!(format_utc_date(now_ms), "2026-12-07");

    let iso = parse_temporal_cue("What happened on 2026-11-15?", now_ms).ok_or("iso missing")?;
    assert_eq!(format_utc_date(iso.since_ms), "2026-11-15");
    assert_eq!(format_utc_date(iso.until_ms), "2026-11-15");

    let yest = parse_temporal_cue("昨天我们讨论了什么", now_ms).ok_or("yesterday missing")?;
    assert_eq!(format_utc_date(yest.since_ms), "2026-12-06");

    let recent = parse_temporal_cue("最近3天的进展", now_ms).ok_or("recent days missing")?;
    assert_eq!(format_utc_date(recent.since_ms), "2026-12-04");

    // Regression: CJK queries containing ASCII hyphens must NEVER panic on char boundaries.
    assert!(parse_temporal_cue("请帮我看看 O-Machine", now_ms).is_none());
    assert!(parse_temporal_cue("我的-项目 进展如何", now_ms).is_none());
    // Regression: non-epoch ticket/historical numbers must not trigger a hard TemporalWindow filter.
    assert!(parse_temporal_cue("status of ticket 1234-05-06", now_ms).is_none());
    assert!(parse_temporal_cue("Apollo 11 landed on 1969-07-20", now_ms).is_none());
    let cjk_iso =
        parse_temporal_cue("请看下 2026-12-08 的计划", now_ms).ok_or("cjk iso missing")?;
    assert_eq!(format_utc_date(cjk_iso.since_ms), "2026-12-08");

    // Pack multi-byte CJK hits strictly within tight byte budget without panicking.
    let hit = MemoryHit {
        memory: MemoryRecord {
            id: "mem_0123456789abcdef".to_owned(),
            bank: "self/private".to_owned(),
            kind: MemoryKind::World,
            content:
                "这是一段包含很多中文字符的长记忆内容用于测试精确的字节裁剪边界避免切断多字节字符"
                    .repeat(4),
            tags: Vec::new(),
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            access_count: 1,
            last_accessed_ms: None,
            valid_from_ms: Some(now_ms),
            valid_to_ms: None,
            superseded_by: None,
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: Some("foreground".to_owned()),
            start_event_id: Some(1),
            end_event_id: Some(3),
            has_embedding: false,
        },
        score: 0.9,
        explain: None,
    };
    let packed = pack_recalled_memory_xml(&[hit], "self", 180).ok_or("expected packed xml")?;
    assert!(packed.len() <= 180);
    assert!(packed.starts_with("<recalled_memory scope=\"self\">\n"));
    assert!(packed.ends_with("</recalled_memory>"));
    Ok(())
}

struct SlowEmbedder {
    delay: std::time::Duration,
}

#[async_trait]
impl Embedder for SlowEmbedder {
    fn model_id(&self) -> &'static str {
        "slow-e5"
    }

    fn dim(&self) -> usize {
        4
    }

    fn status(&self) -> ProviderStatus {
        ProviderStatus::Ready
    }

    async fn embed_query(&self, _text: &str) -> MemoryResult<Option<Vec<f32>>> {
        tokio::time::sleep(self.delay).await;
        Ok(Some(vec![1.0, 0.0, 0.0, 0.0]))
    }

    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        Ok(vec![None; texts.len()])
    }
}

#[tokio::test]
async fn recall_soft_embed_timeout_degrades_to_bm25_and_graph_without_failing() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("soft_timeout.db")).await?);
    let now_ms = 1_796_644_800_000_i64;

    backend
        .remember(WriteMemoryInput {
            bank: "work/o-machine".to_owned(),
            kind: MemoryKind::World,
            content: "Rust tokio runtime timeout fallback keeps recall hooks responsive".to_owned(),
            tags: vec!["rust".to_owned()],
            entities: vec!["Tokio".to_owned()],
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: None,
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let engine = RecallEngine::new(
        backend,
        Arc::new(SlowEmbedder {
            delay: std::time::Duration::from_millis(400),
        }),
        Arc::new(DisabledReranker),
    );
    let started = std::time::Instant::now();
    let resp = engine
        .search(&RecallQuery {
            query: "Rust tokio runtime timeout fallback".to_owned(),
            actor_key: Some("foreground".to_owned()),
            opts: CandidateQueryOpts {
                allowed_bank_patterns: vec!["work/*".to_owned()],
                requested_bank_pattern: None,
                kind: None,
                tags: Vec::new(),
                since_ms: None,
                until_ms: None,
                include_historical: false,
                limit: 5,
            },
            now_ms,
            recency_alpha: 0.1,
            allow_fast_skip: false,
            use_coreference: false,
            explain: true,
            embed_timeout: Some(std::time::Duration::from_millis(40)),
            limit: 5,
        })
        .await?;

    // Soft timeout must degrade cleanly to BM25/graph well before the 400ms slow embedder finishes.
    assert!(started.elapsed() < std::time::Duration::from_millis(250));
    assert!(!resp.abstained);
    assert_eq!(resp.hits.len(), 1);
    Ok(())
}

struct CountingSlowEmbedder {
    delay: std::time::Duration,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Embedder for CountingSlowEmbedder {
    fn model_id(&self) -> &'static str {
        "counting-slow-e5"
    }

    fn dim(&self) -> usize {
        4
    }

    fn status(&self) -> ProviderStatus {
        ProviderStatus::Ready
    }

    async fn embed_query(&self, _text: &str) -> MemoryResult<Option<Vec<f32>>> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(self.delay).await;
        Ok(Some(vec![1.0, 0.0, 0.0, 0.0]))
    }

    async fn embed_passages(&self, texts: &[String]) -> MemoryResult<Vec<Option<Vec<f32>>>> {
        Ok(vec![None; texts.len()])
    }
}

struct CountingReranker {
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl om_ext_memory::Reranker for CountingReranker {
    fn model_id(&self) -> &'static str {
        "counting-reranker"
    }

    fn status(&self) -> ProviderStatus {
        ProviderStatus::Ready
    }

    async fn score_pairs(&self, _query: &str, passages: &[&str]) -> MemoryResult<Option<Vec<f32>>> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Some(vec![0.9; passages.len()]))
    }
}

#[tokio::test]
async fn recall_soft_timeout_negative_caches_sibling_hooks_and_skips_reranker() -> TestResult {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("neg_cache.db")).await?);
    let now_ms = 1_796_644_800_000_i64;

    backend
        .remember(WriteMemoryInput {
            bank: "work/o-machine".to_owned(),
            kind: MemoryKind::World,
            content: "Negative cooldown cache prevents sibling hook timeout cascades".to_owned(),
            tags: vec!["recall".to_owned()],
            entities: vec!["RecallEngine".to_owned()],
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: Some(vec![1.0, 0.0, 0.0, 0.0]),
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let embedder = Arc::new(CountingSlowEmbedder {
        delay: std::time::Duration::from_millis(120),
        calls: AtomicUsize::new(0),
    });
    let reranker = Arc::new(CountingReranker {
        calls: AtomicUsize::new(0),
    });
    let engine = RecallEngine::new(
        backend,
        Arc::clone(&embedder) as Arc<dyn Embedder>,
        Arc::clone(&reranker) as Arc<dyn om_ext_memory::Reranker>,
    );

    let make_query = |embed_timeout| RecallQuery {
        query: "Negative cooldown cache prevents sibling hook timeout cascades".to_owned(),
        actor_key: Some("foreground".to_owned()),
        opts: CandidateQueryOpts {
            allowed_bank_patterns: vec!["work/*".to_owned()],
            requested_bank_pattern: None,
            kind: None,
            tags: Vec::new(),
            since_ms: None,
            until_ms: None,
            include_historical: false,
            limit: 5,
        },
        now_ms,
        recency_alpha: 0.1,
        allow_fast_skip: false,
        use_coreference: false,
        explain: true,
        embed_timeout,
        limit: 5,
    };

    // 1. Hook #1 hits soft timeout: degrades cleanly to BM25/graph AND skips reranker.
    let r1 = engine
        .search(&make_query(Some(std::time::Duration::from_millis(30))))
        .await?;
    assert!(!r1.abstained && r1.hits.len() == 1);
    assert_eq!(embedder.calls.load(Ordering::Relaxed), 1);
    assert_eq!(reranker.calls.load(Ordering::Relaxed), 0);

    // 2. Sibling Hook #2 for the same turn & query hits the 2s negative cooldown in <15ms with
    //    ZERO duplicate embedder or reranker calls.
    let t2 = std::time::Instant::now();
    let r2 = engine
        .search(&make_query(Some(std::time::Duration::from_millis(30))))
        .await?;
    assert!(t2.elapsed() < std::time::Duration::from_millis(25));
    assert!(!r2.abstained && r2.hits.len() == 1);
    assert_eq!(embedder.calls.load(Ordering::Relaxed), 1);
    assert_eq!(reranker.calls.load(Ordering::Relaxed), 0);

    // 3. Explicit `memory__recall` (`embed_timeout: None`) bypasses the soft-timeout cooldown and
    //    runs both dense embedding and cross-encoder reranking.
    let r3 = engine.search(&make_query(None)).await?;
    assert!(!r3.abstained && r3.hits.len() == 1);
    assert_eq!(embedder.calls.load(Ordering::Relaxed), 2);
    assert_eq!(reranker.calls.load(Ordering::Relaxed), 1);
    Ok(())
}

struct SlowGuardedReranker {
    delay: std::time::Duration,
    calls: AtomicUsize,
    abandoned_flags: Mutex<Vec<Arc<AtomicBool>>>,
}

#[async_trait]
impl Reranker for SlowGuardedReranker {
    fn model_id(&self) -> &'static str {
        "slow-guarded-reranker"
    }

    fn status(&self) -> ProviderStatus {
        ProviderStatus::Ready
    }

    async fn score_pairs(&self, _query: &str, passages: &[&str]) -> MemoryResult<Option<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut guard = AbandonOnDropGuard::new();
        self.abandoned_flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(guard.abandoned_flag());
        tokio::time::sleep(self.delay).await;
        guard.mark_completed();
        Ok(Some(vec![0.92; passages.len()]))
    }
}

fn make_espresso_query(now_ms: i64, embed_timeout: Option<std::time::Duration>) -> RecallQuery {
    RecallQuery {
        query: "espresso".to_owned(),
        actor_key: Some("foreground".to_owned()),
        opts: CandidateQueryOpts {
            allowed_bank_patterns: vec!["self/*".to_owned()],
            requested_bank_pattern: None,
            kind: None,
            tags: Vec::new(),
            since_ms: None,
            until_ms: None,
            include_historical: false,
            limit: 5,
        },
        now_ms,
        recency_alpha: 0.1,
        allow_fast_skip: false,
        use_coreference: false,
        explain: true,
        embed_timeout,
        limit: 5,
    }
}

#[tokio::test]
async fn recall_reranker_timeout_degrades_with_cooldown_and_triggers_abandon_guard() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("rerank_timeout.db")).await?);
    let now_ms = 1_796_644_800_000_i64;
    let embedder = Arc::new(DeterministicEmbedder::new());
    let coffee_vec = embedder.embed_passages(&["espresso".to_owned()]).await?[0].clone();

    backend
        .remember(WriteMemoryInput {
            bank: "self/prefs".to_owned(),
            kind: MemoryKind::World,
            content: "Morning ritual prefers double shot espresso".to_owned(),
            tags: vec!["preference".to_owned()],
            entities: vec!["Espresso".to_owned()],
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: coffee_vec,
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let reranker = Arc::new(SlowGuardedReranker {
        delay: std::time::Duration::from_millis(600),
        calls: AtomicUsize::new(0),
        abandoned_flags: Mutex::new(Vec::new()),
    });
    let engine = RecallEngine::new(
        backend,
        embedder,
        Arc::clone(&reranker) as Arc<dyn Reranker>,
    );

    // 1. Soft budget of 320ms (>= 250ms MIN_RERANK_REMAINING) times out the 600ms reranker,
    //    triggers its RAII AbandonOnDropGuard, and degrades cleanly to calibrated RRF hits.
    let t1 = std::time::Instant::now();
    let r1 = engine
        .search(&make_espresso_query(
            now_ms,
            Some(std::time::Duration::from_millis(320)),
        ))
        .await?;
    assert!(t1.elapsed() < std::time::Duration::from_millis(520));
    assert!(!r1.abstained && r1.hits.len() == 1);
    assert!(
        r1.hits[0]
            .explain
            .as_ref()
            .ok_or("missing explain")?
            .rerank_score
            .is_none()
    );
    assert_eq!(reranker.calls.load(Ordering::SeqCst), 1);
    assert!(
        reranker
            .abandoned_flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)[0]
            .load(Ordering::Acquire)
    );

    // 2. Sibling BeforeInfer hook immediately hits reranker timeout cooldown with 0 extra calls.
    let t2 = std::time::Instant::now();
    let r2 = engine
        .search(&make_espresso_query(
            now_ms,
            Some(std::time::Duration::from_millis(320)),
        ))
        .await?;
    assert!(t2.elapsed() < std::time::Duration::from_millis(50));
    assert!(!r2.abstained && r2.hits.len() == 1);
    assert_eq!(reranker.calls.load(Ordering::SeqCst), 1);

    // 3. Explicit recall (`embed_timeout: None`) bypasses cooldown and completes reranking cleanly.
    let r3 = engine.search(&make_espresso_query(now_ms, None)).await?;
    assert!(!r3.abstained && r3.hits.len() == 1);
    assert_eq!(
        r3.hits[0]
            .explain
            .as_ref()
            .ok_or("missing explain")?
            .rerank_score,
        Some(0.92)
    );
    assert_eq!(reranker.calls.load(Ordering::SeqCst), 2);
    assert!(
        !reranker
            .abandoned_flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)[1]
            .load(Ordering::Acquire)
    );
    Ok(())
}
