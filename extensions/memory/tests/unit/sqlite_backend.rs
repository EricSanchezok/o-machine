// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_memory::backend::tokenize::build_fts_match_query;
use om_ext_memory::{
    BankAclGrantInput, BankPermission, CandidateQueryOpts, EdgeKind, EmbeddingBackfillItem,
    EmbeddingCalibration, EpisodeRecord, ForgetMemoryInput, MAX_ITEMS_PER_CLUSTER,
    MAX_PEER_PROFILES_SLOT_BYTES, MAX_SELF_PREFS_SLOT_BYTES, MAX_SELF_PRIVATE_SLOT_BYTES,
    MemoryAclSetRequest, MemoryBackend as _, MemoryEntityListRequest, MemoryEpisodeListRequest,
    MemoryError, MemoryGraphRequest, MemoryKind, MemoryListRequest, MemoryOrigin,
    MentalModelRecord, SLOT_PEER_PROFILES, SLOT_SELF_PREFS, SLOT_SELF_PRIVATE, SqliteBackend,
    StreamCursor, WriteMemoryInput, validate_mental_model_slug,
};
use proto::{AgentExposure, BotId};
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
    assert_eq!(health.schema_version, 2);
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
    assert_eq!(backend.list_unembedded_memories(10).await?, Vec::new());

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
        .find_relevant_entities("Discussing SQLite performance", 1)
        .await?;
    assert_eq!(relevant.len(), 1);
    assert_eq!(relevant[0].canonical_name, "SQLite");

    let stats = backend.stats().await?;
    assert_eq!(stats.episodes, 1);
    assert_eq!(stats.cursors_tracked, 1);

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_cold_seams_models_conflicts_alias_merge_and_clusters() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("cold.db")).await?;
    let now_ms = 1_733_529_600_000_i64;

    // 1. Standing mental_models seeded via v2 migration and marked dirty on bank writes.
    let models = backend.list_mental_models().await?;
    assert_eq!(models.len(), 3);
    assert_eq!(models[0].slug, SLOT_PEER_PROFILES);
    assert_eq!(models[0].max_bytes, MAX_PEER_PROFILES_SLOT_BYTES);
    assert_eq!(models[1].slug, SLOT_SELF_PREFS);
    assert_eq!(models[1].max_bytes, MAX_SELF_PREFS_SLOT_BYTES);
    assert_eq!(models[2].slug, SLOT_SELF_PRIVATE);
    assert_eq!(models[2].max_bytes, MAX_SELF_PRIVATE_SLOT_BYTES);
    assert!(models.iter().all(|m| m.updated_at_ms == 0));

    let mut clean_prefs = models[1].clone();
    clean_prefs.dirty = false;
    clean_prefs.compiled_md = "- Prefers espresso".to_owned();
    backend.save_mental_model(&clean_prefs).await?;
    assert_eq!(backend.stats().await?.mental_models_dirty, 2);

    let mut explicit_pref = make_write("self/prefs", "User strictly prefers espresso", now_ms);
    explicit_pref.origin = MemoryOrigin::Explicit;
    explicit_pref.entities = vec!["Espresso".to_owned()];
    let m_explicit = backend.remember(explicit_pref).await?.memory;
    assert_eq!(backend.stats().await?.mental_models_dirty, 3);

    // 2. Extracted memory must NOT get `origin = explicit` as a conflict supersession candidate.
    let mut extracted_pref = make_write(
        "self/prefs",
        "User switched from espresso to tea",
        now_ms + 1_000,
    );
    extracted_pref.origin = MemoryOrigin::Extracted;
    extracted_pref.entities = vec!["Espresso".to_owned()];
    let m_extracted = backend.remember(extracted_pref).await?.memory;
    let cands_for_extracted = backend.find_conflict_candidates(&m_extracted, 5).await?;
    assert!(cands_for_extracted.iter().all(|c| c.id != m_explicit.id));

    let mut explicit_update = make_write(
        "self/prefs",
        "User explicitly switched from espresso to pour-over coffee",
        now_ms + 2_000,
    );
    explicit_update.origin = MemoryOrigin::Explicit;
    explicit_update.entities = vec!["Espresso".to_owned()];
    let m_explicit_new = backend.remember(explicit_update).await?.memory;
    let cands_for_explicit = backend.find_conflict_candidates(&m_explicit_new, 5).await?;
    assert!(cands_for_explicit.iter().any(|c| c.id == m_explicit.id));

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_cold_entity_merge_and_observation_clusters() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("cold_clusters.db")).await?;
    let now_ms = 1_733_529_600_000_i64;

    // Reversible same-kind entity alias consolidation keeps GraphCache synchronized.
    let mut e1 = make_write("work/o-machine", "O-Machine kernel uses SQLite", now_ms);
    e1.entities = vec!["O-Machine".to_owned()];
    backend.remember(e1).await?;
    let mut e2 = make_write(
        "work/o-machine",
        "O-Machine core runs headless",
        now_ms + 1_000,
    );
    e2.entities = vec!["O-Machine core".to_owned()];
    backend.remember(e2).await?;

    let alias_pairs = backend.list_entity_alias_candidates(10).await?;
    let pair = alias_pairs
        .iter()
        .find(|(a, b)| {
            (a.canonical_name == "O-Machine" && b.canonical_name == "O-Machine core")
                || (b.canonical_name == "O-Machine" && a.canonical_name == "O-Machine core")
        })
        .ok_or("expected O-Machine alias candidate pair")?;
    assert!(backend.merge_entity_into(&pair.0.id, &pair.1.id).await?);
    assert!(backend.matches_any_entity("O-Machine core").await);

    // Observation clustering + evidence propagation + anti-recluster exclusion.
    let ep = backend
        .upsert_episode(&EpisodeRecord {
            id: "ep_cluster_1".to_owned(),
            stream_key: "foreground".to_owned(),
            bot_id: None,
            channel_id: None,
            start_event_id: 1,
            end_event_id: 3,
            started_at_ms: now_ms,
            ended_at_ms: now_ms + 500,
            summary: "Cluster episode".to_owned(),
            tags: vec![],
            status: "active".to_owned(),
        })
        .await?;
    let mut src_ids = Vec::new();
    for i in 0..3_i64 {
        let mut w = make_write(
            "work/rust",
            &format!("Rust workspace rule #{i}: zero unwrap in production"),
            now_ms + 10_000 + i * 1_000,
        );
        w.tags = vec!["rust-style".to_owned()];
        w.episode_id = Some(ep.id.clone());
        src_ids.push(backend.remember(w).await?.memory.id);
    }
    let clusters = backend.find_observation_clusters(3, 4).await?;
    let rust_cluster = clusters
        .iter()
        .find(|c| c.bank == "work/rust")
        .ok_or("expected work/rust observation cluster")?;
    assert_eq!(rust_cluster.memories.len(), 3);

    let mut obs = make_write(
        "work/rust",
        "Observation: Rust workspace enforces strict unwrap-free hygiene.",
        now_ms + 20_000,
    );
    obs.kind = MemoryKind::Observation;
    let obs_mem = backend.remember(obs).await?.memory;
    assert_eq!(
        backend
            .propagate_observation_provenance(&obs_mem.id, &src_ids, now_ms + 20_000)
            .await?,
        3
    );
    let obs_detail = backend
        .get_memory(&obs_mem.id)
        .await?
        .ok_or("missing observation detail")?;
    assert_eq!(obs_detail.evidence.len(), 1);
    assert!(
        backend
            .find_observation_clusters(3, 4)
            .await?
            .iter()
            .all(|c| c.bank != "work/rust")
    );

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_state_change_bypasses_semantic_near_dup_reinforcement() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("state_change.db")).await?;
    let now_ms = 1_733_529_600_000_i64;
    let shared_vec = vec![1.0, 0.0, 0.0, 0.0];

    let mut original = make_write(
        "self/prefs",
        "Afternoon beverage preference: Japanese sencha green tea around 3pm.",
        now_ms,
    );
    original.embedding = Some(shared_vec.clone());
    let orig_res = backend.remember(original).await?;
    assert!(orig_res.created);

    // An identical semantic vector WITHOUT state-change phrasing still reinforces cleanly.
    let mut repeat = make_write(
        "self/prefs",
        "Afternoon beverage: Japanese sencha green tea at 3pm.",
        now_ms + 1_000,
    );
    repeat.embedding = Some(shared_vec.clone());
    let repeat_res = backend.remember(repeat).await?;
    assert!(!repeat_res.created);
    assert_eq!(repeat_res.memory.id, orig_res.memory.id);

    // An update expressing a state reversal must NOT collapse onto the old record even at cosine 1.0,
    // so Cold Path conflict resolution can properly supersede the older memory.
    let mut update = make_write(
        "self/prefs",
        "Switched afternoon drink from green tea to Taiwanese roasted oolong tea.",
        now_ms + 2_000,
    );
    update.embedding = Some(shared_vec);
    let update_res = backend.remember(update).await?;
    assert!(update_res.created);
    assert_ne!(update_res.memory.id, orig_res.memory.id);

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_pushdown_avoids_bm25_and_vector_limit_starvation() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("starvation.db")).await?;
    let t0 = 1_733_529_600_000_i64;

    // Seed 60 distracting high-scoring memories in `self/private` with distinct wording.
    for i in 0..60_i64 {
        let mut w = make_write(
            "self/private",
            &format!("Architecture design note #{i} discussing kernel telemetry bus"),
            t0 + i,
        );
        w.embedding = Some(vec![1.0, 0.0, 0.0, 0.0]);
        backend.remember(w).await?;
    }

    // Seed 1 target Observation in `work/atlas` with a later timestamp and slightly lower cosine.
    let mut target = make_write(
        "work/atlas",
        "Atlas architecture summary for distributed consensus",
        t0 + 100_000,
    );
    target.kind = MemoryKind::Observation;
    target.embedding = Some(vec![0.95, 0.3122, 0.0, 0.0]);
    let target_mem = backend.remember(target).await?.memory;

    // BM25 pushed down by bank + kind + temporal bounds must NEVER starve behind 60 distracting rows.
    let fts_q = build_fts_match_query("architecture").ok_or("fts query")?;
    let bm25_hits = backend
        .bm25_search(
            &fts_q,
            &CandidateQueryOpts {
                allowed_bank_patterns: vec!["work/*".to_owned()],
                requested_bank_pattern: None,
                kind: Some(MemoryKind::Observation),
                tags: Vec::new(),
                since_ms: Some(t0 + 50_000),
                until_ms: None,
                include_historical: false,
                limit: 3,
            },
        )
        .await?;
    assert_eq!(bm25_hits.len(), 1);
    assert_eq!(bm25_hits[0].memory_id, target_mem.id);

    // Vector search across `*` filtered by `kind = Observation` & `since_ms` must also avoid starvation.
    let vec_hits = backend
        .vector_search(
            &[1.0, 0.0, 0.0, 0.0],
            &CandidateQueryOpts {
                allowed_bank_patterns: vec!["*".to_owned()],
                requested_bank_pattern: None,
                kind: Some(MemoryKind::Observation),
                tags: Vec::new(),
                since_ms: Some(t0 + 50_000),
                until_ms: None,
                include_historical: false,
                limit: 2,
            },
            0.80,
        )
        .await?;
    assert_eq!(vec_hits.len(), 1);
    assert_eq!(vec_hits[0].0, target_mem.id);

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_dedup_kind_origin_upgrade_and_derived_edge_persistence() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("dedup_derived.db")).await?;
    let t0 = 1_733_529_600_000_i64;
    let vec_a = vec![1.0, 0.0, 0.0, 0.0];

    let mut extracted_world = make_write("work/rust", "Workspace forbids unsafe Rust code", t0);
    extracted_world.origin = MemoryOrigin::Extracted;
    extracted_world.embedding = Some(vec_a.clone());
    let world_mem = backend.remember(extracted_world).await?.memory;
    assert_eq!(world_mem.origin, MemoryOrigin::Extracted);

    // Same bank & identical vector, but `kind = Observation` must NOT collapse onto `World`.
    let mut obs_write = make_write(
        "work/rust",
        "Observation: Workspace consistently enforces unsafe-free Rust hygiene.",
        t0 + 1_000,
    );
    obs_write.kind = MemoryKind::Observation;
    obs_write.embedding = Some(vec_a);
    let obs_res = backend.remember(obs_write).await?;
    assert!(obs_res.created);
    assert_ne!(obs_res.memory.id, world_mem.id);

    // Explicit write matching an existing Extracted memory reinforces AND upgrades origin to Explicit.
    let mut explicit_reinforce = make_write(
        "work/rust",
        "Workspace forbids unsafe Rust code",
        t0 + 2_000,
    );
    explicit_reinforce.origin = MemoryOrigin::Explicit;
    let reinforced = backend.remember(explicit_reinforce).await?;
    assert!(!reinforced.created);
    assert_eq!(reinforced.memory.id, world_mem.id);
    assert_eq!(reinforced.memory.origin, MemoryOrigin::Explicit);

    // Provenance edge uses `EdgeKind::Derived` and survives `reconcile_embedding_space`.
    assert_eq!(
        backend
            .propagate_observation_provenance(
                &obs_res.memory.id,
                std::slice::from_ref(&world_mem.id),
                t0 + 3_000,
            )
            .await?,
        1
    );
    backend.reconcile_embedding_space("model-v2", 8).await?;
    let obs_detail = backend
        .get_memory(&obs_res.memory.id)
        .await?
        .ok_or("missing obs detail")?;
    assert!(
        obs_detail
            .edges
            .iter()
            .any(|e| e.edge_kind == EdgeKind::Derived)
    );

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_conflict_cursor_same_ms_ordering_and_rejected_entity_pairs() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("cursor_reject.db")).await?;
    let t0 = 1_733_529_600_000_i64;

    // Three memories ingested at the exact same millisecond sharing entity "Rust".
    let mut mems = Vec::new();
    for label in ["alpha", "beta", "gamma"] {
        let mut w = make_write("work/rust", &format!("Rust note {label}"), t0);
        w.entities = vec!["Rust".to_owned()];
        mems.push(backend.remember(w).await?.memory);
    }
    mems.sort_by(|a, b| a.id.cmp(&b.id));

    // Composite cursor paginates same-ms rows without skipping any record.
    let page1 = backend.list_recent_memories_since(0, "", 1).await?;
    assert_eq!(page1.len(), 1);
    assert_eq!(page1[0].id, mems[0].id);
    let page2 = backend
        .list_recent_memories_since(page1[0].ingested_at_ms, &page1[0].id, 2)
        .await?;
    assert_eq!(page2.len(), 2);
    assert_eq!(page2[0].id, mems[1].id);
    assert_eq!(page2[1].id, mems[2].id);

    // Strict total-order `<` prevents mutual same-ms conflict cycles.
    assert_eq!(
        backend.find_conflict_candidates(&mems[0], 5).await?,
        Vec::new()
    );
    let cands_last = backend.find_conflict_candidates(&mems[2], 5).await?;
    assert_eq!(cands_last.len(), 2);
    assert!(cands_last.iter().all(|c| c.id < mems[2].id));

    // Rejected entity-merge pairs persist and are skipped on subsequent candidate scans.
    let mut e1 = make_write("work/atlas", "Atlas Router handles TCP", t0 + 1_000);
    e1.entities = vec!["Atlas Router".to_owned()];
    backend.remember(e1).await?;
    let mut e2 = make_write("work/atlas", "Atlas Router Core handles QUIC", t0 + 2_000);
    e2.entities = vec!["Atlas Router Core".to_owned()];
    backend.remember(e2).await?;

    let pairs_before = backend.list_entity_alias_candidates(10).await?;
    let pair = pairs_before
        .iter()
        .find(|(a, b)| {
            (a.canonical_name == "Atlas Router" && b.canonical_name == "Atlas Router Core")
                || (b.canonical_name == "Atlas Router" && a.canonical_name == "Atlas Router Core")
        })
        .ok_or("expected Atlas Router pair")?;
    backend
        .record_rejected_entity_pairs(&[(pair.0.id.clone(), pair.1.id.clone())])
        .await?;
    let pairs_after = backend.list_entity_alias_candidates(10).await?;
    assert!(pairs_after.iter().all(|(a, b)| {
        !((a.id == pair.0.id && b.id == pair.1.id) || (a.id == pair.1.id && b.id == pair.0.id))
    }));

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_backend_visualization_queries_graph_entities_and_episodes() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("viz.db")).await?;
    let t0 = 1_733_529_600_000_i64;

    // 1. Seed active + historical memories across banks with entities, alias merge, and edges.
    let mut w1 = make_write("work/o-machine", "SQLite WAL eliminates read stalls", t0);
    w1.entities = vec!["O-Machine".to_owned(), "SQLite".to_owned()];
    let m1 = backend.remember(w1).await?.memory;

    let mut w2 = make_write(
        "work/o-machine",
        "Switched storage pool to deadpool readers",
        t0 + 1_000,
    );
    w2.entities = vec!["O-Machine core".to_owned(), "SQLite".to_owned()];
    let m2 = backend.remember(w2).await?.memory;

    let mut w3 = make_write("self/prefs", "Prefers dark terminal themes", t0 + 2_000);
    w3.entities = vec!["Terminal".to_owned()];
    let m3 = backend.remember(w3).await?.memory;

    let mut w_hist = make_write(
        "work/o-machine",
        "Legacy single connection lock note",
        t0 - 1_000,
    );
    w_hist.entities = vec!["LegacyLock".to_owned()];
    let m_hist = backend.remember(w_hist).await?.memory;

    // Cross-bank edge (m2 -> m3) and causal edge (m2 -> m1); forget m_hist with supersedes edge.
    assert!(
        backend
            .add_memory_edge(&m2.id, &m1.id, EdgeKind::Causal, 0.88, t0 + 3_000)
            .await?
    );
    assert!(
        backend
            .add_memory_edge(&m2.id, &m3.id, EdgeKind::Causal, 0.70, t0 + 3_100)
            .await?
    );
    backend
        .forget(ForgetMemoryInput {
            memory_id: m_hist.id.clone(),
            now_ms: t0 + 3_500,
            superseded_by: Some(m1.id.clone()),
        })
        .await?;

    // Merge "O-Machine core" into "O-Machine" so alias search is exercised.
    let pairs = backend.list_entity_alias_candidates(10).await?;
    let pair = pairs
        .iter()
        .find(|(a, b)| {
            (a.canonical_name == "O-Machine" && b.canonical_name == "O-Machine core")
                || (b.canonical_name == "O-Machine" && a.canonical_name == "O-Machine core")
        })
        .ok_or("expected O-Machine alias candidate pair")?;
    assert!(backend.merge_entity_into(&pair.0.id, &pair.1.id).await?);

    // 2. Verify memory.graph scoping, zero dangling edges, edge_kinds, truncation, and history.
    verify_graph_queries(&backend, &m1.id, &m2.id, &m_hist.id).await?;

    // 3. Verify memory.entity.list active_only, bank filter, alias query, literal `%`, pagination.
    verify_entity_list_queries(&backend).await?;

    // 4. Verify memory.episode.list stream/bot resolution, conflict error, temporal bounds, paging.
    verify_episode_list_queries(&backend, t0).await?;

    backend.close().await?;
    Ok(())
}

async fn verify_graph_queries(
    backend: &SqliteBackend,
    m1_id: &str,
    m2_id: &str,
    m_hist_id: &str,
) -> TestResult {
    // Bank-scoped graph excludes m3 (`self/prefs`) and m_hist (historical) with ZERO dangling edges.
    let work_graph = backend
        .query_graph(&MemoryGraphRequest {
            bank: Some("work/*".to_owned()),
            edge_kinds: vec![EdgeKind::Causal],
            ..MemoryGraphRequest::default()
        })
        .await?;
    assert_eq!(work_graph.total_nodes, 2);
    assert!(!work_graph.truncated);
    assert_eq!(work_graph.nodes.len(), 2);
    assert_eq!(work_graph.edges.len(), 1);
    assert_eq!(work_graph.edges[0].src_id, m2_id);
    assert_eq!(work_graph.edges[0].dst_id, m1_id);
    assert_eq!(work_graph.edges[0].edge_kind, EdgeKind::Causal);
    let node_ids: Vec<&str> = work_graph.nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(
        work_graph
            .edges
            .iter()
            .all(|e| node_ids.contains(&e.src_id.as_str()) && node_ids.contains(&e.dst_id.as_str()))
    );
    assert!(
        work_graph
            .entities
            .iter()
            .any(|e| e.canonical_name == "SQLite")
    );
    assert_ne!(work_graph.memory_entities, Vec::new());

    // Truncated graph (`max_nodes = 1`) reports `truncated = true`, `total_nodes = 3`, and 0 dangling edges.
    let capped = backend
        .query_graph(&MemoryGraphRequest {
            max_nodes: Some(1),
            ..MemoryGraphRequest::default()
        })
        .await?;
    assert_eq!(capped.nodes.len(), 1);
    assert_eq!(capped.total_nodes, 3);
    assert!(capped.truncated);
    assert_eq!(capped.edges, Vec::new());

    // Including historical nodes surfaces the `supersedes` edge pointing to m_hist.
    let hist_graph = backend
        .query_graph(&MemoryGraphRequest {
            bank: Some("work/*".to_owned()),
            include_historical: true,
            edge_kinds: vec![EdgeKind::Supersedes],
            ..MemoryGraphRequest::default()
        })
        .await?;
    assert_eq!(hist_graph.total_nodes, 3);
    assert_eq!(hist_graph.edges.len(), 1);
    assert_eq!(hist_graph.edges[0].src_id, m1_id);
    assert_eq!(hist_graph.edges[0].dst_id, m_hist_id);
    Ok(())
}

async fn verify_entity_list_queries(backend: &SqliteBackend) -> TestResult {
    // Active-only excludes "LegacyLock" (only linked to forgotten m_hist).
    let active = backend
        .list_entities(&MemoryEntityListRequest::default())
        .await?;
    assert!(
        active
            .entities
            .iter()
            .all(|e| e.canonical_name != "LegacyLock")
    );
    assert_eq!(active.total, 3);

    // `active_only = false` surfaces "LegacyLock".
    let all = backend
        .list_entities(&MemoryEntityListRequest {
            active_only: false,
            ..MemoryEntityListRequest::default()
        })
        .await?;
    assert!(
        all.entities
            .iter()
            .any(|e| e.canonical_name == "LegacyLock")
    );
    assert_eq!(all.total, 4);

    // Bank scoping narrows to `work/*` entities only.
    let work_ents = backend
        .list_entities(&MemoryEntityListRequest {
            bank: Some("work/*".to_owned()),
            ..MemoryEntityListRequest::default()
        })
        .await?;
    assert_eq!(work_ents.total, 2);
    assert!(
        work_ents
            .entities
            .iter()
            .all(|e| e.canonical_name != "Terminal")
    );

    // Case-insensitive alias query finds merged "O-Machine" via its alias "O-Machine core".
    let alias_hit = backend
        .list_entities(&MemoryEntityListRequest {
            query: Some("MACHINE CORE".to_owned()),
            ..MemoryEntityListRequest::default()
        })
        .await?;
    assert_eq!(alias_hit.total, 1);
    assert!(
        alias_hit.entities[0]
            .aliases
            .iter()
            .any(|a| a.eq_ignore_ascii_case("o-machine core"))
    );

    // Literal SQL wildcard `%` must NOT match unrelated entities.
    let wildcard = backend
        .list_entities(&MemoryEntityListRequest {
            query: Some("%".to_owned()),
            ..MemoryEntityListRequest::default()
        })
        .await?;
    assert_eq!(wildcard.entities, Vec::new());

    // Pagination over active entities (`limit = 2`, `offset = 0` -> `has_more = true`).
    let page1 = backend
        .list_entities(&MemoryEntityListRequest {
            limit: Some(2),
            offset: 0,
            ..MemoryEntityListRequest::default()
        })
        .await?;
    assert_eq!(page1.entities.len(), 2);
    assert!(page1.has_more);
    assert_eq!(page1.total, 3);
    let page2 = backend
        .list_entities(&MemoryEntityListRequest {
            limit: Some(2),
            offset: 2,
            ..MemoryEntityListRequest::default()
        })
        .await?;
    assert_eq!(page2.entities.len(), 1);
    assert!(!page2.has_more);
    Ok(())
}

async fn verify_episode_list_queries(backend: &SqliteBackend, t0: i64) -> TestResult {
    let bot_id = BotId::new("b_viz_bot")?;
    for (id, stream, bot, start_ev, end_ev, started, ended, status) in [
        (
            "ep_fg_1",
            "foreground",
            None,
            1_u64,
            4_u64,
            t0,
            t0 + 500,
            "active",
        ),
        (
            "ep_fg_2",
            "foreground",
            None,
            5_u64,
            9_u64,
            t0 + 2_000,
            t0 + 2_500,
            "archived",
        ),
        (
            "ep_bot_1",
            "bot:b_viz_bot",
            Some(bot_id.clone()),
            1_u64,
            3_u64,
            t0 + 4_000,
            t0 + 4_500,
            "active",
        ),
    ] {
        backend
            .upsert_episode(&EpisodeRecord {
                id: id.to_owned(),
                stream_key: stream.to_owned(),
                bot_id: bot,
                channel_id: None,
                start_event_id: start_ev,
                end_event_id: end_ev,
                started_at_ms: started,
                ended_at_ms: ended,
                summary: format!("Summary for {id}"),
                tags: vec!["viz".to_owned()],
                status: status.to_owned(),
            })
            .await?;
    }

    // Newest-first ordering & pagination across all streams.
    let page1 = backend
        .list_episodes(&MemoryEpisodeListRequest {
            limit: Some(2),
            offset: 0,
            ..MemoryEpisodeListRequest::default()
        })
        .await?;
    assert_eq!(page1.total, 3);
    assert!(page1.has_more);
    assert_eq!(page1.episodes[0].id, "ep_bot_1");
    assert_eq!(page1.episodes[1].id, "ep_fg_2");

    // `bot_id` shorthand resolves `bot:b_viz_bot`.
    let by_bot = backend
        .list_episodes(&MemoryEpisodeListRequest {
            bot_id: Some(bot_id.clone()),
            ..MemoryEpisodeListRequest::default()
        })
        .await?;
    assert_eq!(by_bot.total, 1);
    assert_eq!(by_bot.episodes[0].id, "ep_bot_1");

    // Conflicting `stream_key` + `bot_id` returns `InvalidArgument`.
    let conflict_err = backend
        .list_episodes(&MemoryEpisodeListRequest {
            stream_key: Some("foreground".to_owned()),
            bot_id: Some(bot_id),
            ..MemoryEpisodeListRequest::default()
        })
        .await;
    assert!(matches!(conflict_err, Err(MemoryError::InvalidArgument(_))));

    // Status + temporal bounds filter accurately.
    let archived = backend
        .list_episodes(&MemoryEpisodeListRequest {
            status: Some("ARCHIVED".to_owned()),
            since_ms: Some(t0 + 1_000),
            until_ms: Some(t0 + 3_000),
            ..MemoryEpisodeListRequest::default()
        })
        .await?;
    assert_eq!(archived.total, 1);
    assert_eq!(archived.episodes[0].id, "ep_fg_2");
    Ok(())
}

#[tokio::test]
async fn health_check_succeeds_after_fts5_automerge_on_warmed_reader_pool() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("fts5_health.db")).await?;
    let t0 = 1_733_529_600_000_i64;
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

    // 1. Seed initial memories and warm pooled read-only connections via repeated FTS5 queries.
    for i in 0..20_i64 {
        backend
            .remember(make_write(
                "work/fts",
                &format!("Initial FTS5 warmup record #{i} discussing distributed WAL storage"),
                t0 + i * 100,
            ))
            .await?;
    }
    let fts_q = build_fts_match_query("distributed storage").ok_or("fts query")?;
    for _ in 0..8 {
        assert!(!backend.bm25_search(&fts_q, &opts).await?.is_empty());
    }

    // 2. Insert 320+ additional rows to force multiple FTS5 automerges on the writer connection.
    for i in 20..340_i64 {
        backend
            .remember(make_write(
                "work/fts",
                &format!(
                    "Automerge stress memory #{i} covering telemetry hook latency and compaction #{i}"
                ),
                t0 + i * 100,
            ))
            .await?;
    }

    // 3. Repeated `health_check()` calls must NEVER hit stale pooled FTS5 `pStruct` false corruption.
    for _ in 0..10 {
        let health = backend.health_check().await?;
        assert_eq!(health.backend, "sqlite");
        assert_eq!(health.active_memories, 340);
    }

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn hub_entity_pruning_skips_ubiquitous_edges_graph_flood_and_cross_bank_cooccurrence()
-> TestResult {
    use om_ext_memory::backend::graph::MAX_GRAPH_ACTIVATION;

    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("hub_prune.db")).await?;
    let t0 = 1_733_529_600_000_i64;
    let step_ms = 24 * 3_600 * 1_000_i64; // > 6h apart so ZERO Temporal edges are woven.

    // 1. Seed 24 active memories linked to ubiquitous hub entity "Eric" (> 25% of >= 20 active).
    for i in 0..24_i64 {
        let mut w = make_write(
            "self/private",
            &format!("Eric daily journal entry #{i} on distinct topic {i}"),
            t0 + i * step_ms,
        );
        w.entities = vec!["Eric".to_owned()];
        backend.remember(w).await?;
    }

    // 2. Insert two memories sharing both hub "Eric" AND rare entity "Kestrel".
    let mut k1 = make_write(
        "self/private",
        "Eric prototyped Kestrel router benchmark",
        t0 + 30 * step_ms,
    );
    k1.entities = vec!["Eric".to_owned(), "Kestrel".to_owned()];
    let m_k1 = backend.remember(k1).await?.memory;

    let mut k2 = make_write(
        "self/private",
        "Eric tuned Kestrel zero-copy buffer pool",
        t0 + 31 * step_ms,
    );
    k2.entities = vec!["Eric".to_owned(), "Kestrel".to_owned()];
    let m_k2 = backend.remember(k2).await?.memory;

    // `m_k2` should weave an Entity edge ONLY to `m_k1` (via "Kestrel"), NOT to hub "Eric" peers!
    let detail_k2 = backend
        .get_memory(&m_k2.id)
        .await?
        .ok_or("missing m_k2 detail")?;
    let entity_neighbors: Vec<&str> = detail_k2
        .edges
        .iter()
        .filter(|e| e.edge_kind == EdgeKind::Entity)
        .map(|e| {
            if e.src_id == m_k2.id {
                e.dst_id.as_str()
            } else {
                e.src_id.as_str()
            }
        })
        .collect();
    assert_eq!(entity_neighbors, vec![m_k1.id.as_str()]);

    // 3. Direct entity seeding skips hub "Eric" (zero flood), while rare "Kestrel" spreads cleanly.
    let opts = CandidateQueryOpts {
        allowed_bank_patterns: vec!["*".to_owned()],
        requested_bank_pattern: None,
        kind: None,
        tags: Vec::new(),
        since_ms: None,
        until_ms: None,
        include_historical: false,
        limit: 50,
    };
    assert!(backend.graph_search("Eric", &[], &opts).await?.is_empty());
    let kestrel_hits = backend.graph_search("Kestrel", &[], &opts).await?;
    assert_eq!(kestrel_hits.len(), 2);
    assert!(
        kestrel_hits
            .iter()
            .all(|h| h.activation <= MAX_GRAPH_ACTIVATION)
    );

    // 4. Cross-bank entity co-occurrence must NEVER weave Entity edges across distinct banks.
    let mut b_alpha = make_write(
        "work/alpha",
        "Photon engine alpha module",
        t0 + 40 * step_ms,
    );
    b_alpha.entities = vec!["Photon".to_owned()];
    backend.remember(b_alpha).await?;

    let mut b_beta = make_write("work/beta", "Photon engine beta module", t0 + 41 * step_ms);
    b_beta.entities = vec!["Photon".to_owned()];
    let m_beta = backend.remember(b_beta).await?.memory;
    let detail_beta = backend
        .get_memory(&m_beta.id)
        .await?
        .ok_or("missing m_beta")?;
    assert!(
        detail_beta
            .edges
            .iter()
            .all(|e| e.edge_kind != EdgeKind::Entity)
    );

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn conflict_candidates_reject_unrelated_memories_sharing_hub_entities() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("conflict_hub.db")).await?;
    let t0 = 1_733_529_600_000_i64;

    // 25 embedded memories sharing hub entity "Eric", with E5-like baseline cosine (~0.7225 < 0.84)
    // relative to the target vector [0.85, 0.5268, 0.0, 0.0].
    for i in 0..25_i64 {
        let mut w = make_write(
            "self/private",
            &format!("Eric unrelated life log #{i} about travel itinerary #{i}"),
            t0 + i * 1_000,
        );
        w.entities = vec!["Eric".to_owned()];
        w.embedding = Some(vec![0.85, 0.0, 0.5268, 0.0]);
        backend.remember(w).await?;
    }

    // One genuinely related memory with cosine 0.90 (>= 0.84, < 0.94 near-dup).
    let mut related = make_write(
        "self/private",
        "Eric prefers dark roast pour-over coffee in the morning",
        t0 + 50_000,
    );
    related.entities = vec!["Eric".to_owned()];
    related.embedding = Some(vec![0.90, 0.4359, 0.0, 0.0]);
    let m_related = backend.remember(related).await?.memory;

    // Target memory with state-change update (`cos` with `m_related` = 0.85*0.90 + 0.5268*0.4359 ≈ 0.995,
    // `cos` with unrelated 25 memories = 0.7225).
    let mut target = make_write(
        "self/private",
        "Switched from dark roast pour-over coffee to matcha green tea",
        t0 + 60_000,
    );
    target.entities = vec!["Eric".to_owned()];
    target.embedding = Some(vec![0.85, 0.5268, 0.0, 0.0]);
    let m_target = backend.remember(target).await?.memory;

    let cands = backend.find_conflict_candidates(&m_target, 5).await?;
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].id, m_related.id);

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn list_bank_names_stays_synchronized_across_writes_and_reopen() -> TestResult {
    let dir = tempdir()?;
    let db_path = dir.path().join("bank_names.db");
    let backend = SqliteBackend::open(&db_path).await?;
    assert_eq!(backend.list_bank_names().await?, Vec::<String>::new());

    let t0 = 1_733_529_600_000_i64;
    for (idx, bank) in [
        "work/o-machine",
        "self/prefs",
        "work/o-machine",
        "peer/alice",
    ]
    .into_iter()
    .enumerate()
    {
        backend
            .remember(make_write(
                bank,
                &format!("Bank sync test record #{idx}"),
                t0 + i64::try_from(idx).unwrap_or(0) * 1_000,
            ))
            .await?;
    }
    let expected = vec![
        "peer/alice".to_owned(),
        "self/prefs".to_owned(),
        "work/o-machine".to_owned(),
    ];
    assert_eq!(backend.list_bank_names().await?, expected);

    backend.close().await?;
    let reopened = SqliteBackend::open(&db_path).await?;
    assert_eq!(reopened.list_bank_names().await?, expected);
    reopened.close().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn health_check_opens_read_only_and_never_recreates_unlinked_db_file() -> TestResult {
    let dir = tempdir()?;
    let db_path = dir.path().join("unlinked_health.db");
    let backend = SqliteBackend::open(&db_path).await?;
    assert_eq!(backend.health_check().await?.active_memories, 0);

    std::fs::remove_file(&db_path)?;
    assert!(!db_path.exists());
    let err = backend
        .health_check()
        .await
        .err()
        .ok_or("expected health_check to fail when DB file is removed")?;
    assert!(err.to_string().contains("open sqlite health_check"));
    assert!(
        !db_path.exists(),
        "read-only health_check must never silently recreate a missing DB file"
    );

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn observation_clusters_cap_at_20_items_and_exclude_hub_entities() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("bounded_clusters.db")).await?;
    let t0 = 1_733_529_600_000_i64;

    // 25 active memories sharing ubiquitous hub entity "Eric" (> 25% of 30 active) AND tag "ops".
    for i in 0..25_i64 {
        let mut w = make_write(
            "work/bounded",
            &format!("Eric ops log entry #{i} for service deployment #{i}"),
            t0 + i * 1_000,
        );
        w.entities = vec!["Eric".to_owned()];
        w.tags = vec!["ops".to_owned()];
        backend.remember(w).await?;
    }

    // 5 active memories sharing non-hub entity "Kestrel" (5/30 <= 25%).
    for i in 0..5_i64 {
        let mut w = make_write(
            "work/kestrel",
            &format!("Kestrel kernel tuning note #{i} covering zero-copy ring #{i}"),
            t0 + 100_000 + i * 1_000,
        );
        w.entities = vec!["Kestrel".to_owned()];
        w.tags = Vec::new();
        backend.remember(w).await?;
    }

    let clusters = backend.find_observation_clusters(5, 10).await?;
    assert!(
        !clusters
            .iter()
            .any(|c| c.cluster_kind == "entity" && c.cluster_key == "Eric"),
        "hub entity 'Eric' must be excluded from observation clustering"
    );

    let ops_cluster = clusters
        .iter()
        .find(|c| c.bank == "work/bounded" && c.cluster_kind == "tag" && c.cluster_key == "ops")
        .ok_or("expected bounded 'ops' tag cluster")?;
    assert_eq!(ops_cluster.memories.len(), MAX_ITEMS_PER_CLUSTER);
    assert_eq!(ops_cluster.memories[0].ingested_at_ms, t0 + 24_000);
    assert_eq!(
        ops_cluster.memories[MAX_ITEMS_PER_CLUSTER - 1].ingested_at_ms,
        t0 + 5_000
    );

    let kestrel_cluster = clusters
        .iter()
        .find(|c| {
            c.bank == "work/kestrel" && c.cluster_kind == "entity" && c.cluster_key == "Kestrel"
        })
        .ok_or("expected non-hub 'Kestrel' entity cluster")?;
    assert_eq!(kestrel_cluster.memories.len(), 5);

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_v1_to_v2_migration_creates_backup_preserves_models_and_seeds_peer_profiles()
-> TestResult {
    let dir = tempdir()?;
    let db_path = dir.path().join("legacy_v1.db");

    // Create an authentic v1 database with pre-compiled `self_private` & `self_prefs` (no `max_bytes`).
    {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE memory_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE stream_cursors (stream_key TEXT PRIMARY KEY, last_event_id INTEGER NOT NULL, last_processed_ms INTEGER NOT NULL);
             CREATE TABLE episodes (id TEXT PRIMARY KEY, stream_key TEXT NOT NULL, bot_id TEXT, channel_id TEXT, start_event_id INTEGER NOT NULL, end_event_id INTEGER NOT NULL, started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER NOT NULL, summary TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]', status TEXT NOT NULL DEFAULT 'active', UNIQUE(stream_key, start_event_id, end_event_id));
             CREATE TABLE entities (id TEXT PRIMARY KEY, canonical_name TEXT NOT NULL, kind TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', name_embedding BLOB, first_seen_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL, mention_count INTEGER NOT NULL DEFAULT 1);
             CREATE TABLE entity_aliases (alias_norm TEXT PRIMARY KEY, entity_id TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE, raw_alias TEXT NOT NULL);
             CREATE TABLE memories (id TEXT PRIMARY KEY, bank TEXT NOT NULL, kind TEXT NOT NULL, content TEXT NOT NULL, content_norm TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]', origin TEXT NOT NULL, source_actor TEXT NOT NULL, confidence REAL NOT NULL DEFAULT 1.0, access_count INTEGER NOT NULL DEFAULT 0, last_accessed_ms INTEGER, valid_from_ms INTEGER, valid_to_ms INTEGER, superseded_by TEXT, ingested_at_ms INTEGER NOT NULL, episode_id TEXT REFERENCES episodes(id) ON DELETE SET NULL, stream_key TEXT, start_event_id INTEGER, end_event_id INTEGER, embedding BLOB);
             CREATE VIRTUAL TABLE memories_fts USING fts5(memory_id UNINDEXED, bank UNINDEXED, content_tokens, tokenize = 'unicode61 remove_diacritics 2');
             CREATE TABLE memory_entities (memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, entity_id TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE, PRIMARY KEY (memory_id, entity_id));
             CREATE TABLE memory_evidence (memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE, PRIMARY KEY (memory_id, episode_id));
             CREATE TABLE memory_edges (src_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, dst_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, edge_kind TEXT NOT NULL, weight REAL NOT NULL DEFAULT 1.0, created_at_ms INTEGER NOT NULL, PRIMARY KEY (src_id, dst_id, edge_kind));
             CREATE TABLE bot_bank_acl (bot_id TEXT NOT NULL, bank_pattern TEXT NOT NULL, permission TEXT NOT NULL, source TEXT NOT NULL DEFAULT 'operator', updated_at_ms INTEGER NOT NULL, PRIMARY KEY (bot_id, bank_pattern));
             CREATE TABLE mental_models (slug TEXT PRIMARY KEY, bank_pattern TEXT NOT NULL, exposure TEXT NOT NULL, query_prompt TEXT NOT NULL, compiled_md TEXT NOT NULL DEFAULT '', content_sha256 TEXT NOT NULL DEFAULT '', source_ids_json TEXT NOT NULL DEFAULT '[]', dirty INTEGER NOT NULL DEFAULT 1, updated_at_ms INTEGER NOT NULL);
             INSERT INTO mental_models VALUES ('self_private', 'self/private', 'foreground', 'custom private prompt', '## Existing Private', 'sha_priv', '[\"m1\"]', 0, 1700000000000);
             INSERT INTO mental_models VALUES ('self_prefs', 'self/prefs', 'both', 'custom prefs prompt', '## Existing Prefs', 'sha_prefs', '[\"m2\"]', 0, 1700000000000);",
        )?;
    }

    let backend = SqliteBackend::open(&db_path).await?;
    assert_eq!(backend.health_check().await?.schema_version, 2);

    // Pre-migration backup file MUST exist with `0600` permissions on Unix.
    let backups: Vec<_> = std::fs::read_dir(dir.path())?
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("legacy_v1.db.pre-migrate-v1-to-v2-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = backups[0].metadata()?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let models = backend.list_mental_models().await?;
    assert_eq!(models.len(), 3);
    let priv_m = models
        .iter()
        .find(|m| m.slug == SLOT_SELF_PRIVATE)
        .ok_or("missing self_private")?;
    assert_eq!(priv_m.compiled_md, "## Existing Private");
    assert_eq!(priv_m.max_bytes, MAX_SELF_PRIVATE_SLOT_BYTES);
    assert!(!priv_m.dirty);

    let peer_m = models
        .iter()
        .find(|m| m.slug == SLOT_PEER_PROFILES)
        .ok_or("missing peer_profiles")?;
    assert_eq!(peer_m.bank_pattern, "peer/*");
    assert_eq!(peer_m.exposure, AgentExposure::Foreground);
    assert_eq!(peer_m.max_bytes, MAX_PEER_PROFILES_SLOT_BYTES);
    assert!(
        !peer_m
            .query_prompt
            .to_ascii_lowercase()
            .contains("primary user"),
        "peer_profiles prompt must not overlap self_private's primary user/owner boundary"
    );
    assert!(peer_m.dirty);
    assert_eq!(peer_m.updated_at_ms, 0);

    // Deleting a seeded default model MUST survive reopen without zombie resurrection.
    assert!(backend.delete_mental_model(SLOT_PEER_PROFILES).await?);
    // `save_mental_model` must NEVER resurrect a deleted row.
    backend.save_mental_model(peer_m).await?;
    assert!(
        backend
            .get_mental_model(SLOT_PEER_PROFILES)
            .await?
            .is_none()
    );
    backend.close().await?;

    let reopened = SqliteBackend::open(&db_path).await?;
    assert!(
        reopened
            .get_mental_model(SLOT_PEER_PROFILES)
            .await?
            .is_none()
    );
    assert_eq!(reopened.list_mental_models().await?.len(), 2);
    reopened.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_v1_to_v2_migration_skips_peer_seed_when_over_budget_and_hardens_backup()
-> TestResult {
    let dir = tempdir()?;
    let db_path = dir.path().join("over_budget_v1.db");

    // Pre-populate a v1 database with 7 custom models + 2 defaults (6k + 2k + 7*2k? Wait: 6k + 2k + 3*2k = 14k -> adding 6k peer_profiles would exceed 16_384 B).
    {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE memory_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE stream_cursors (stream_key TEXT PRIMARY KEY, last_event_id INTEGER NOT NULL, last_processed_ms INTEGER NOT NULL);
             CREATE TABLE episodes (id TEXT PRIMARY KEY, stream_key TEXT NOT NULL, bot_id TEXT, channel_id TEXT, start_event_id INTEGER NOT NULL, end_event_id INTEGER NOT NULL, started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER NOT NULL, summary TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]', status TEXT NOT NULL DEFAULT 'active', UNIQUE(stream_key, start_event_id, end_event_id));
             CREATE TABLE entities (id TEXT PRIMARY KEY, canonical_name TEXT NOT NULL, kind TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', name_embedding BLOB, first_seen_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL, mention_count INTEGER NOT NULL DEFAULT 1);
             CREATE TABLE entity_aliases (alias_norm TEXT PRIMARY KEY, entity_id TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE, raw_alias TEXT NOT NULL);
             CREATE TABLE memories (id TEXT PRIMARY KEY, bank TEXT NOT NULL, kind TEXT NOT NULL, content TEXT NOT NULL, content_norm TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]', origin TEXT NOT NULL, source_actor TEXT NOT NULL, confidence REAL NOT NULL DEFAULT 1.0, access_count INTEGER NOT NULL DEFAULT 0, last_accessed_ms INTEGER, valid_from_ms INTEGER, valid_to_ms INTEGER, superseded_by TEXT, ingested_at_ms INTEGER NOT NULL, episode_id TEXT REFERENCES episodes(id) ON DELETE SET NULL, stream_key TEXT, start_event_id INTEGER, end_event_id INTEGER, embedding BLOB);
             CREATE VIRTUAL TABLE memories_fts USING fts5(memory_id UNINDEXED, bank UNINDEXED, content_tokens, tokenize = 'unicode61 remove_diacritics 2');
             CREATE TABLE memory_entities (memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, entity_id TEXT NOT NULL REFERENCES entities(id) ON DELETE CASCADE, PRIMARY KEY (memory_id, entity_id));
             CREATE TABLE memory_evidence (memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE, PRIMARY KEY (memory_id, episode_id));
             CREATE TABLE memory_edges (src_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, dst_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, edge_kind TEXT NOT NULL, weight REAL NOT NULL DEFAULT 1.0, created_at_ms INTEGER NOT NULL, PRIMARY KEY (src_id, dst_id, edge_kind));
             CREATE TABLE bot_bank_acl (bot_id TEXT NOT NULL, bank_pattern TEXT NOT NULL, permission TEXT NOT NULL, source TEXT NOT NULL DEFAULT 'operator', updated_at_ms INTEGER NOT NULL, PRIMARY KEY (bot_id, bank_pattern));
             CREATE TABLE mental_models (slug TEXT PRIMARY KEY, bank_pattern TEXT NOT NULL, exposure TEXT NOT NULL, query_prompt TEXT NOT NULL, compiled_md TEXT NOT NULL DEFAULT '', content_sha256 TEXT NOT NULL DEFAULT '', source_ids_json TEXT NOT NULL DEFAULT '[]', dirty INTEGER NOT NULL DEFAULT 1, updated_at_ms INTEGER NOT NULL);
             INSERT INTO mental_models VALUES ('self_private', 'self/private', 'foreground', 'p', '', '', '[]', 0, 0);
             INSERT INTO mental_models VALUES ('self_prefs', 'self/prefs', 'both', 'p', '', '', '[]', 0, 0);
             INSERT INTO mental_models VALUES ('custom_a', 'work/a', 'both', 'p', '', '', '[]', 0, 0);
             INSERT INTO mental_models VALUES ('custom_b', 'work/b', 'both', 'p', '', '', '[]', 0, 0);",
        )?;
    }

    let backend = SqliteBackend::open(&db_path).await?;
    let models = backend.list_mental_models().await?;
    // 6144 + 2048 + 2048 + 2048 = 12288; adding 6144 peer_profiles (18432 > 16384) must be skipped.
    assert!(models.iter().all(|m| m.slug != SLOT_PEER_PROFILES));
    let total_reserved: usize = models.iter().map(|m| m.max_bytes).sum();
    assert_eq!(total_reserved, 12_288);
    backend.close().await?;

    // Back-to-back same-ms upgrades on two v1 DBs in the same directory produce unique backup files.
    for idx in 0..2 {
        let p = dir.path().join(format!("same_ms_{idx}.db"));
        let conn = rusqlite::Connection::open(&p)?;
        conn.execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE mental_models (slug TEXT PRIMARY KEY, bank_pattern TEXT NOT NULL, exposure TEXT NOT NULL, query_prompt TEXT NOT NULL, compiled_md TEXT NOT NULL DEFAULT '', content_sha256 TEXT NOT NULL DEFAULT '', source_ids_json TEXT NOT NULL DEFAULT '[]', dirty INTEGER NOT NULL DEFAULT 1, updated_at_ms INTEGER NOT NULL);",
        )?;
        drop(conn);
        let mut conn = rusqlite::Connection::open(&p)?;
        let applied = om_ext_memory::backend::migrations::apply_migrations(&mut conn, &p)?;
        assert_eq!(applied, 2);
    }
    let unique_backups: Vec<_> = std::fs::read_dir(dir.path())?
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .contains(".pre-migrate-v1-to-v2-")
        })
        .collect();
    assert_eq!(unique_backups.len(), 3);

    // Failed migration after backup MUST include the preserved backup path in its error message.
    let broken_path = dir.path().join("broken_v1.db");
    {
        let mut conn = rusqlite::Connection::open(&broken_path)?;
        conn.execute_batch("PRAGMA user_version = 1;")?;
        let Err(err) =
            om_ext_memory::backend::migrations::apply_migrations(&mut conn, &broken_path)
        else {
            return Err("v1 DB missing mental_models table must fail v2 migration".into());
        };
        assert!(
            err.to_string()
                .contains("pre-migration backup preserved at"),
            "migration failure must surface backup path: {err}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn sqlite_set_mental_model_edge_cases_and_export_history_order() -> TestResult {
    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("set_edge_cases.db")).await?;

    // 1. Exposure change on a clean empty model must NOT mark it dirty.
    let prefs = backend
        .get_mental_model(SLOT_SELF_PREFS)
        .await?
        .ok_or("missing self_prefs")?;
    backend
        .save_mental_model(&MentalModelRecord {
            dirty: false,
            ..prefs
        })
        .await?;
    let exposure_only = backend
        .set_mental_model(
            &om_ext_memory::MemoryModelSetRequest {
                slug: SLOT_SELF_PREFS.to_owned(),
                bank_pattern: None,
                exposure: Some(AgentExposure::Foreground),
                query_prompt: None,
                max_bytes: None,
            },
            proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION,
        )
        .await?;
    assert!(
        !exposure_only.model.dirty,
        "changing exposure on an empty clean model must keep dirty == false"
    );
    assert_eq!(
        exposure_only.slot_action,
        om_ext_memory::MentalModelSlotAction::None
    );

    // 2. Clamping a fence/whitespace-only compiled_md to empty clears `source_ids` & `updated_at_ms`.
    backend
        .save_mental_model(&MentalModelRecord {
            compiled_md: "```markdown\n   \n```".to_owned(),
            content_sha256: "fence_only_sha".to_owned(),
            source_ids: vec!["mem_phantom".to_owned()],
            dirty: false,
            updated_at_ms: 1_700_000_000_000,
            ..exposure_only.model
        })
        .await?;
    let cleared = backend
        .set_mental_model(
            &om_ext_memory::MemoryModelSetRequest {
                slug: SLOT_SELF_PREFS.to_owned(),
                bank_pattern: None,
                exposure: Some(AgentExposure::Both),
                query_prompt: None,
                max_bytes: None,
            },
            proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION,
        )
        .await?;
    assert!(cleared.model.compiled_md.is_empty());
    assert!(cleared.model.source_ids.is_empty());
    assert_eq!(cleared.model.updated_at_ms, 0);
    assert_eq!(
        cleared.slot_action,
        om_ext_memory::MentalModelSlotAction::Delete
    );

    // 3. `list_memories_for_bank_pattern` with `fair_per_bank = false` & `include_historical = true`
    //    orders active rows strictly ahead of historical rows (for `export.rs`).
    let t0 = 1_733_529_600_000_i64;
    let hist = backend
        .remember(make_write("work/alpha", "Old superseded fact", t0))
        .await?
        .memory;
    backend
        .forget(om_ext_memory::ForgetMemoryInput {
            memory_id: hist.id.clone(),
            now_ms: t0 + 1_000,
            superseded_by: None,
        })
        .await?;
    let active = backend
        .remember(make_write("work/beta", "Current active fact", t0 + 2_000))
        .await?
        .memory;
    let export_rows = backend
        .list_memories_for_bank_pattern("*", true, false, 1)
        .await?;
    assert_eq!(export_rows.len(), 1);
    assert_eq!(
        export_rows[0].id, active.id,
        "non-fair export query must prioritize active rows ahead of historical rows"
    );

    backend.close().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_mental_model_upsert_quota_and_wildcard_per_bank_fairness() -> TestResult {
    assert!(validate_mental_model_slug("peer_profiles").is_ok());
    assert!(validate_mental_model_slug("work-2").is_ok());
    assert!(validate_mental_model_slug("").is_err());
    assert!(validate_mental_model_slug("_leading").is_err());
    assert!(validate_mental_model_slug("bad:slug").is_err());
    assert!(validate_mental_model_slug("BadCase").is_err());

    let dir = tempdir()?;
    let backend = SqliteBackend::open(dir.path().join("quota_fair.db")).await?;

    // Defaults reserve 14_336 B -> adding 2_048 B reaches exact 16_384 B cap; adding more fails.
    let ok_custom = om_ext_memory::MemoryModelSetRequest {
        slug: "work_core".to_owned(),
        bank_pattern: Some("work/*".to_owned()),
        exposure: Some(AgentExposure::Both),
        query_prompt: Some("Summarize work projects.".to_owned()),
        max_bytes: Some(2_048),
    };
    let out = backend
        .set_mental_model(&ok_custom, proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION)
        .await?;
    assert!(out.created);
    assert_eq!(out.reserved_slot_bytes, 16_384);

    let overflow = om_ext_memory::MemoryModelSetRequest {
        slug: "work_extra".to_owned(),
        max_bytes: Some(512),
        ..ok_custom.clone()
    };
    assert!(matches!(
        backend
            .set_mental_model(&overflow, proto::runtime::MAX_SLOT_BYTES_PER_EXTENSION)
            .await,
        Err(MemoryError::InvalidArgument(_))
    ));

    // Wildcard `peer/*` query interleaves fairly across banks so a large bank never crowds out smaller peers.
    let t0 = 1_733_529_600_000_i64;
    for i in 0..10_i64 {
        backend
            .remember(make_write(
                "peer/eric",
                &format!("Eric detailed fact #{i} about travel and papers"),
                t0 + i * 1_000,
            ))
            .await?;
    }
    for i in 0..2_i64 {
        backend
            .remember(make_write(
                "peer/alice",
                &format!("Alice key fact #{i} about collaboration"),
                t0 + i * 1_000,
            ))
            .await?;
    }
    let fair_window = backend
        .list_memories_for_bank_pattern("peer/*", false, true, 6)
        .await?;
    assert_eq!(fair_window.len(), 6);
    assert_eq!(
        fair_window
            .iter()
            .filter(|m| m.bank == "peer/alice")
            .count(),
        2,
        "smaller peer/alice bank must receive fair representation alongside peer/eric"
    );
    assert_eq!(
        fair_window.iter().filter(|m| m.bank == "peer/eric").count(),
        4
    );

    backend.close().await?;
    Ok(())
}
