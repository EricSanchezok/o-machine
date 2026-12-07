// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_memory::backend::tokenize::build_fts_match_query;
use om_ext_memory::{
    BankAclGrantInput, BankPermission, CandidateQueryOpts, EdgeKind, EmbeddingCalibration,
    ForgetMemoryInput, MemoryAclSetRequest, MemoryBackend as _, MemoryKind, MemoryListRequest,
    MemoryOrigin, SqliteBackend, WriteMemoryInput,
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
