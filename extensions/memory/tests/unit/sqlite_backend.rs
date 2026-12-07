// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_memory::backend::tokenize::build_fts_match_query;
use om_ext_memory::{
    BankAclGrantInput, BankPermission, CandidateQueryOpts, EdgeKind, EmbeddingBackfillItem,
    EmbeddingCalibration, EpisodeRecord, ForgetMemoryInput, MemoryAclSetRequest,
    MemoryBackend as _, MemoryKind, MemoryListRequest, MemoryOrigin, SqliteBackend, StreamCursor,
    WriteMemoryInput,
};
use proto::BotId;
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn make_write(bank: &str, content: &str, ingested_at_ms: i64) -> WriteMemoryInput {
    WriteMemoryInput {
        bank: bank.to_owned(),
        kind: MemoryKind::World,
        content: content.to_owned(),
        tags: vec!["preference".to_owned()],
        entities: Vec::new(),
        origin: MemoryOrigin::Explicit,
        source_actor: "foreground".to_owned(),
        confidence: 1.0,
        valid_from_ms: Some(ingested_at_ms),
        ingested_at_ms,
        episode_id: None,
        stream_key: Some("foreground".to_owned()),
        start_event_id: Some(10),
        end_event_id: Some(12),
        embedding: None,
        calibration: EmbeddingCalibration::default(),
    }
}

#[tokio::test]
async fn sqlite_backend_migrations_cjk_fts5_dedup_edges_and_forget_lifecycle() -> TestResult {
    let dir = tempdir()?;
    let db_path = dir.path().join("memory.db");
    let backend = SqliteBackend::open(&db_path).await?;

    let health = backend.health_check().await?;
    assert_eq!(health.backend, "sqlite");
    assert_eq!(health.schema_version, 1);
    assert_eq!(health.active_memories, 0);

    // 1. Insert bilingual CJK + English memory with explicit entity & dense vector.
    let mut w1 = make_write(
        "self/private",
        "用户喜欢用深色主题编写 Rust 异步代码",
        1_700_000_000_000,
    );
    w1.entities = vec!["Rust".to_owned()];
    w1.embedding = Some(vec![1.0, 0.0, 0.0, 0.0]);
    let res1 = backend.remember(w1).await?;
    assert!(res1.created);
    assert!(res1.memory.has_embedding);

    // 2. Exact-text dedup in same bank reinforces instead of cloning.
    let w_dup = make_write(
        "self/private",
        "  用户喜欢用深色主题编写   Rust   异步代码  ",
        1_700_000_010_000,
    );
    let res_dup = backend.remember(w_dup).await?;
    assert!(!res_dup.created);
    assert_eq!(res_dup.memory.id, res1.memory.id);
    assert_eq!(res_dup.memory.access_count, 1);

    // 3. Vector near-duplicate (>= 0.94 cosine in same bank) also reinforces instead of cloning.
    let mut w_vec_dup = make_write(
        "self/private",
        "Paraphrased duplicate claim",
        1_700_000_020_000,
    );
    w_vec_dup.embedding = Some(vec![0.995, 0.1, 0.0, 0.0]);
    let res_vec_dup = backend.remember(w_vec_dup).await?;
    assert!(!res_vec_dup.created);
    assert_eq!(res_vec_dup.memory.id, res1.memory.id);
    assert_eq!(res_vec_dup.memory.access_count, 2);

    // 4. Related memory sharing entity + temporal window + high semantic cosine (0.86) weaves all 3 edge types.
    let mut w2 = make_write(
        "self/private",
        "在 o-machine 项目里使用 Rust 和 SQLite WAL 构建扩展",
        1_700_000_060_000,
    );
    w2.entities = vec!["Rust".to_owned(), "o-machine".to_owned()];
    // Cosine with [1, 0, 0, 0] is 0.86 -> >= 0.84 semantic_edge_sim, < 0.94 near_dup_sim.
    w2.embedding = Some(vec![0.86, 0.5103, 0.0, 0.0]);
    let res2 = backend.remember(w2).await?;
    assert!(res2.created);
    assert!(res2.edges_created >= 3);

    let detail2 = backend
        .get_memory(&res2.memory.id)
        .await?
        .ok_or("detail missing")?;
    let edge_kinds: Vec<EdgeKind> = detail2.edges.iter().map(|e| e.edge_kind).collect();
    assert!(edge_kinds.contains(&EdgeKind::Entity));
    assert!(edge_kinds.contains(&EdgeKind::Temporal));
    assert!(edge_kinds.contains(&EdgeKind::Semantic));

    // 5. CJK FTS5 search matches Chinese bigrams cleanly.
    let fts_q = build_fts_match_query("深色主题").ok_or("fts query empty")?;
    let opts = CandidateQueryOpts {
        allowed_bank_patterns: vec!["self/*".to_owned()],
        requested_bank_pattern: None,
        kind: None,
        tags: Vec::new(),
        since_ms: None,
        until_ms: None,
        include_historical: false,
        limit: 10,
    };
    let hits = backend.bm25_search(&fts_q, &opts).await?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].memory_id, res1.memory.id);

    // 6. Forget soft-invalidates memory, hides from active search, preserves under include_historical.
    let forgot = backend
        .forget(ForgetMemoryInput {
            memory_id: res1.memory.id.clone(),
            now_ms: 1_700_000_100_000,
            superseded_by: None,
        })
        .await?;
    assert!(forgot.invalidated);

    let active_after = backend.bm25_search(&fts_q, &opts).await?;
    assert!(active_after.is_empty());

    let mut hist_opts = opts.clone();
    hist_opts.include_historical = true;
    let hist_after = backend.bm25_search(&fts_q, &hist_opts).await?;
    assert_eq!(hist_after.len(), 1);
    assert_eq!(hist_after[0].memory_id, res1.memory.id);

    // 7. Reopening database hydrates VectorCache and GraphCache cleanly from disk.
    backend.close().await?;
    let reopened = SqliteBackend::open(&db_path).await?;
    let stats = reopened.stats().await?;
    assert_eq!(stats.active_memories, 1);
    assert_eq!(stats.historical_memories, 1);
    assert_eq!(stats.embeddings_ready, 1);
    assert!(reopened.matches_any_entity("o-machine").await);

    let listed = reopened
        .list_memories(&MemoryListRequest {
            bank: Some("self/*".to_owned()),
            include_historical: true,
            ..MemoryListRequest::default()
        })
        .await?;
    assert_eq!(listed.total, 2);

    reopened.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_bot_acl_crud_is_atomic_and_persistent() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("acl.db")).await?;
    let bot_id = BotId::new("b_peer_alice")?;

    let rules = backend
        .set_bot_acl(
            &MemoryAclSetRequest {
                bot_id: bot_id.clone(),
                grant: vec![
                    BankAclGrantInput {
                        bank_pattern: "share/public".to_owned(),
                        permission: BankPermission::Read,
                    },
                    BankAclGrantInput {
                        bank_pattern: "peer/alice/*".to_owned(),
                        permission: BankPermission::ReadWrite,
                    },
                ],
                revoke: Vec::new(),
                replace_all: false,
                source: Some("ext:social".to_owned()),
            },
            "operator",
            1_700_000_000_000,
        )
        .await?;
    assert_eq!(rules.len(), 2);

    let updated = backend
        .set_bot_acl(
            &MemoryAclSetRequest {
                bot_id: bot_id.clone(),
                grant: Vec::new(),
                revoke: vec!["share/public".to_owned()],
                replace_all: false,
                source: None,
            },
            "operator",
            1_700_000_005_000,
        )
        .await?;
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].bank_pattern, "peer/alice/*");
    assert_eq!(updated[0].permission, BankPermission::ReadWrite);

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_embedding_meta_backfill_and_model_upgrade_reconcile() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("backfill.db")).await?;

    assert_eq!(backend.get_meta("embedding_model").await?, None);
    backend.set_meta("custom_key", "v1").await?;
    assert_eq!(backend.get_meta("custom_key").await?, Some("v1".to_owned()));

    let (m1, m2, m_dead) = seed_unembedded_trio(&backend).await?;
    let unembedded = backend.list_unembedded_memories(10).await?;
    assert_eq!(unembedded.len(), 2);
    assert_eq!(unembedded[0].id, m2.id);
    assert_eq!(unembedded[1].id, m1.id);

    // Reconcile initial model space records metadata cleanly with 0 cleared vectors.
    assert_eq!(backend.reconcile_embedding_space("model-v1", 4).await?, 0);
    assert_eq!(
        backend.get_meta("embedding_model").await?,
        Some("model-v1".to_owned())
    );
    assert_eq!(
        backend.get_meta("embedding_dim").await?,
        Some("4".to_owned())
    );

    // Backfill m1 + m2 (cosine 0.90 >= 0.84 weaves semantic edge) plus forgotten m_dead (ignored).
    let report = backend
        .store_memory_embeddings(
            vec![
                EmbeddingBackfillItem {
                    memory_id: m1.id.clone(),
                    bank: m1.bank.clone(),
                    embedding: vec![1.0, 0.0, 0.0, 0.0],
                    now_ms: 1_700_000_010_000,
                },
                EmbeddingBackfillItem {
                    memory_id: m2.id.clone(),
                    bank: m2.bank.clone(),
                    embedding: vec![0.90, 0.4359, 0.0, 0.0],
                    now_ms: 1_700_000_010_000,
                },
                EmbeddingBackfillItem {
                    memory_id: m_dead.id.clone(),
                    bank: m_dead.bank.clone(),
                    embedding: vec![0.0, 1.0, 0.0, 0.0],
                    now_ms: 1_700_000_010_000,
                },
            ],
            EmbeddingCalibration::default(),
        )
        .await?;
    assert_eq!(report.embeddings_stored, 2);
    assert_eq!(report.semantic_edges_created, 1);
    assert!(backend.list_unembedded_memories(10).await?.is_empty());

    let detail2 = backend
        .get_memory(&m2.id)
        .await?
        .ok_or("m2 detail missing")?;
    assert!(detail2.memory.has_embedding);
    assert!(
        detail2
            .edges
            .iter()
            .any(|e| e.edge_kind == EdgeKind::Semantic)
    );

    // Same model+dim reconcile is a no-op; upgrading model clears incompatible embeddings & edges.
    assert_eq!(backend.reconcile_embedding_space("model-v1", 4).await?, 0);
    assert_eq!(backend.stats().await?.embeddings_ready, 2);
    assert_eq!(backend.reconcile_embedding_space("model-v2", 8).await?, 2);

    let stats_after = backend.stats().await?;
    assert_eq!(stats_after.embeddings_ready, 0);
    assert_eq!(stats_after.embeddings_pending, 2);
    assert_eq!(backend.list_unembedded_memories(10).await?.len(), 2);

    let detail2_after = backend
        .get_memory(&m2.id)
        .await?
        .ok_or("m2 detail missing")?;
    assert!(
        !detail2_after
            .edges
            .iter()
            .any(|e| e.edge_kind == EdgeKind::Semantic)
    );

    backend.close().await?;
    Ok(())
}

async fn seed_unembedded_trio(
    backend: &SqliteBackend,
) -> Result<
    (
        om_ext_memory::MemoryRecord,
        om_ext_memory::MemoryRecord,
        om_ext_memory::MemoryRecord,
    ),
    Box<dyn std::error::Error>,
> {
    let m1 = backend
        .remember(make_write(
            "self/prefs",
            "User prefers dark mode editors",
            1_700_000_000_000,
        ))
        .await?
        .memory;
    let m2 = backend
        .remember(make_write(
            "self/prefs",
            "Night coding uses high contrast dark theme",
            1_700_000_005_000,
        ))
        .await?
        .memory;
    let m_dead = backend
        .remember(make_write(
            "self/prefs",
            "Temporary memory that gets forgotten before backfill",
            1_700_000_006_000,
        ))
        .await?
        .memory;
    backend
        .forget(ForgetMemoryInput {
            memory_id: m_dead.id.clone(),
            now_ms: 1_700_000_007_000,
            superseded_by: None,
        })
        .await?;
    Ok((m1, m2, m_dead))
}

#[tokio::test]
async fn sqlite_backend_warm_seams_episode_conflict_cursors_entities_and_causal_edge() -> TestResult
{
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("warm.db")).await?;
    let now_ms = 1_733_529_600_000_i64;

    // 1. upsert_episode preserves original canonical ID on UNIQUE(stream_key, start, end) conflict.
    let ep_first = backend
        .upsert_episode(&EpisodeRecord {
            id: "ep_first_001".to_owned(),
            stream_key: "foreground".to_owned(),
            bot_id: None,
            channel_id: None,
            start_event_id: 1,
            end_event_id: 5,
            started_at_ms: now_ms,
            ended_at_ms: now_ms + 1_000,
            summary: "Initial summary".to_owned(),
            tags: vec!["sqlite".to_owned()],
            status: "active".to_owned(),
        })
        .await?;
    assert_eq!(ep_first.id, "ep_first_001");

    let ep_conflict = backend
        .upsert_episode(&EpisodeRecord {
            id: "ep_second_should_not_replace_pk".to_owned(),
            stream_key: "foreground".to_owned(),
            bot_id: None,
            channel_id: None,
            start_event_id: 1,
            end_event_id: 5,
            started_at_ms: now_ms,
            ended_at_ms: now_ms + 2_000,
            summary: "Updated summary".to_owned(),
            tags: vec!["sqlite".to_owned(), "wal".to_owned()],
            status: "active".to_owned(),
        })
        .await?;
    assert_eq!(ep_conflict.id, "ep_first_001");
    assert_eq!(ep_conflict.summary, "Updated summary");

    // 2. stream_cursors enforces monotonic last_event_id progression.
    assert!(backend.get_stream_cursor("foreground").await?.is_none());
    backend
        .upsert_stream_cursor(&StreamCursor {
            stream_key: "foreground".to_owned(),
            last_event_id: 10,
            last_processed_ms: now_ms,
        })
        .await?;
    backend
        .upsert_stream_cursor(&StreamCursor {
            stream_key: "foreground".to_owned(),
            last_event_id: 6,
            last_processed_ms: now_ms + 100,
        })
        .await?;
    let cur = backend
        .get_stream_cursor("foreground")
        .await?
        .ok_or("missing cursor")?;
    assert_eq!(cur.last_event_id, 10);
    assert_eq!(backend.list_stream_cursors().await?.len(), 1);

    // 3. Link memories to canonical episode, weave Causal edge, and verify entity pre-blocking + stats.
    let mut w1 = make_write("work/o-machine", "SQLite readers blocked writers", now_ms);
    w1.episode_id = Some(ep_conflict.id.clone());
    w1.entities = vec!["SQLite".to_owned()];
    let m1 = backend.remember(w1).await?.memory;

    let mut w2 = make_write(
        "work/o-machine",
        "Switched SQLite to WAL mode to fix contention",
        now_ms + 1_000,
    );
    w2.episode_id = Some(ep_conflict.id.clone());
    w2.entities = vec!["WAL".to_owned()];
    let m2 = backend.remember(w2).await?.memory;

    assert!(
        backend
            .add_memory_edge(&m2.id, &m1.id, EdgeKind::Causal, 0.90, now_ms + 2_000)
            .await?
    );
    let detail2 = backend
        .get_memory(&m2.id)
        .await?
        .ok_or("m2 detail missing")?;
    assert!(
        detail2
            .edges
            .iter()
            .any(|e| e.edge_kind == EdgeKind::Causal)
    );
    assert_eq!(detail2.evidence.len(), 1);

    let relevant = backend
        .find_relevant_entities("Discussing SQLite performance", None, 1)
        .await?;
    assert_eq!(relevant.len(), 1);
    assert_eq!(relevant[0].canonical_name, "SQLite");

    let stats = backend.stats().await?;
    assert_eq!(stats.episodes, 1);
    assert_eq!(stats.cursors_tracked, 1);

    backend.close().await?;
    Ok(())
}
