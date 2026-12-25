// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-Writer / Multiple-Reader (SWMR) WAL SQLite implementation of [`MemoryBackend`],
//! mirroring `crates/storage/src/sqlite/db.rs`:
//! - `tokio-rusqlite` dedicated writer executing `BEGIN IMMEDIATE` transactions
//! - `deadpool-sqlite` concurrent `PRAGMA query_only = ON` WAL reader pool
//! - `rusqlite_migration` transactional `PRAGMA user_version` upgrades
//! - Pure safe-Rust [`VectorCache`] and [`GraphCache`] hydrated at open and kept synchronized on writes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use deadpool_sqlite::{Config as PoolConfig, Hook, HookError, Pool, Runtime};
use proto::{BotId, SourceId};
use rand::RngExt as _;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior, params};
use tokio_rusqlite::Connection as AsyncWriterConnection;

use crate::backend::cache::VectorCache;
use crate::backend::graph::{DEFAULT_SPREAD_HOPS, GraphCache};
use crate::backend::migrations::apply_migrations;
use crate::backend::sqlite_cold::{
    clear_mental_model_dirty_if_revision_tx, commit_mental_model_compilation_tx,
    delete_mental_model_tx, find_conflict_candidates_sync, find_observation_clusters_sync,
    get_mental_model_sync, get_mental_model_with_revision_sync, list_entity_alias_candidates_sync,
    list_memories_for_bank_pattern_sync, list_mental_models_sync,
    list_mental_models_with_revision_sync, list_recent_memories_since_sync,
    mark_mental_model_dirty_if_revision_tx, merge_entity_into_tx,
    propagate_observation_provenance_tx, record_rejected_entity_pairs_tx, save_mental_model_tx,
    set_mental_model_tx, upsert_mental_model_tx,
};
use crate::backend::sqlite_viz::{list_entities_sync, list_episodes_sync, query_graph_sync};
use crate::backend::tokenize::{normalize_alias, normalize_content, tokenize_for_fts};
use crate::backend::{
    BackendHealth, BackendStats, Bm25Hit, CandidateQueryOpts, CommitMentalModelOutcome,
    EmbeddingBackfillItem, EmbeddingBackfillReport, ForgetMemoryInput, ForgetMemoryOutcome,
    GraphHit, MemoryBackend, ObservationCluster, SetMentalModelOutcome, StreamCursor,
    UnembeddedMemory, UpsertMentalModelOutcome, VersionedMentalModel, WriteMemoryInput,
    WriteMemoryOutcome, is_hub_entity,
};
use crate::bank::{bank_pattern_matches, validate_bank_path, validate_bank_pattern};
use crate::contract::{
    BankAclRule, BankPermission, BankSummary, EdgeKind, EntitySummary, EpisodeRecord,
    MAX_MEMORY_CONTENT_BYTES, MemoryAclSetRequest, MemoryDetail, MemoryEdgeRecord,
    MemoryEntityListRequest, MemoryEntityListResponse, MemoryEpisodeListRequest,
    MemoryEpisodeListResponse, MemoryError, MemoryGraphRequest, MemoryGraphResponse, MemoryKind,
    MemoryListRequest, MemoryListResponse, MemoryModelSetRequest, MemoryOrigin, MemoryRecord,
    MentalModelRecord, Result,
};
use crate::embed::{EmbeddingCalibration, decode_f32_le, dot_product, encode_f32_le, l2_normalize};
use crate::util::{enforce_file_0600, ensure_dir_0700};

const DEFAULT_READ_POOL_SIZE: usize = 4;
const DEFAULT_BUSY_TIMEOUT_MS: u32 = 5_000;
const WRITER_CACHE_KB: i64 = -16_000;
const READER_CACHE_KB: i64 = -8_000;
const TEMPORAL_PROXIMITY_MS: i64 = 10 * 60 * 1_000;
const MAX_ENTITY_COOCCURRENCE_EDGES: usize = 3;
const MAX_SEMANTIC_EDGES_PER_WRITE: usize = 3;
const META_KEY_EMBEDDING_MODEL: &str = "embedding_model";
const META_KEY_EMBEDDING_DIM: &str = "embedding_dim";
const META_KEY_LAST_DREAM_MS: &str = "dream_last_run_ms";

/// SWMR WAL SQLite backend with synchronized pure safe-Rust [`VectorCache`] and [`GraphCache`].
#[derive(Clone)]
pub struct SqliteBackend {
    db_path: PathBuf,
    writer: AsyncWriterConnection,
    readers: Pool,
    schema_version: u32,
    vector_cache: Arc<RwLock<VectorCache>>,
    graph_cache: Arc<RwLock<GraphCache>>,
    known_banks: Arc<RwLock<BTreeSet<String>>>,
}

impl std::fmt::Debug for SqliteBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteBackend")
            .field("db_path", &self.db_path)
            .field("schema_version", &self.schema_version)
            .finish_non_exhaustive()
    }
}

impl SqliteBackend {
    /// Opens or creates the SQLite database at `db_path`, applies V1 schema migrations, enforces
    /// `0700`/`0600` Unix permissions, builds the concurrent reader pool, and hydrates active
    /// in-memory vector and graph caches.
    pub async fn open(db_path: impl Into<PathBuf>) -> Result<Self> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent)?;
        }

        let writer = AsyncWriterConnection::open(&db_path).await.map_err(|err| {
            MemoryError::Storage(format!("open sqlite writer '{}': {err}", db_path.display()))
        })?;

        let db_path_for_migrate = db_path.clone();
        let (schema_version, vector_cache, graph_cache, known_banks) = writer
            .call(
                move |conn| -> Result<(u32, VectorCache, GraphCache, BTreeSet<String>)> {
                    configure_writer_connection(conn)?;
                    let version = apply_migrations(conn, &db_path_for_migrate)?;
                    let (vcache, gcache, banks) = hydrate_caches(conn)?;
                    Ok((version, vcache, gcache, banks))
                },
            )
            .await
            .map_err(map_writer_err)?;

        enforce_file_0600(&db_path);

        let readers = PoolConfig::new(db_path.clone())
            .builder(Runtime::Tokio1)
            .map_err(|err| MemoryError::Storage(format!("configure sqlite reader pool: {err}")))?
            .max_size(DEFAULT_READ_POOL_SIZE)
            .post_create(Hook::async_fn(|conn, _| {
                Box::pin(async move {
                    conn.interact(configure_reader_connection)
                        .await
                        .map_err(|err| HookError::message(format!("reader hook interact: {err}")))?
                        .map_err(|err| HookError::message(format!("reader pragma setup: {err}")))
                })
            }))
            .build()
            .map_err(|err| MemoryError::Storage(format!("build sqlite reader pool: {err}")))?;

        Ok(Self {
            db_path,
            writer,
            readers,
            schema_version,
            vector_cache: Arc::new(RwLock::new(vector_cache)),
            graph_cache: Arc::new(RwLock::new(graph_cache)),
            known_banks: Arc::new(RwLock::new(known_banks)),
        })
    }

    /// Gracefully closes the dedicated SQLite writer connection.
    pub async fn close(self) -> Result<()> {
        self.writer
            .close()
            .await
            .map_err(|err| MemoryError::Storage(format!("close sqlite writer: {err}")))
    }

    async fn read_with<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let conn = self
            .readers
            .get()
            .await
            .map_err(|err| MemoryError::Storage(format!("acquire sqlite reader: {err}")))?;
        conn.interact(f)
            .await
            .map_err(|err| MemoryError::Storage(format!("sqlite reader task failed: {err}")))?
    }
}

#[async_trait]
impl MemoryBackend for SqliteBackend {
    async fn health_check(&self) -> Result<BackendHealth> {
        // Use a fresh transient read-only connection rather than a long-lived pooled reader:
        // SQLite 3.54.1's `fts5IntegrityMethod` invoked by `PRAGMA quick_check` omits
        // `sqlite3Fts5IndexReset`, so pooled readers carrying a cached `pStruct` from prior
        // `MATCH` queries falsely report FTS5 blob corruption after writer segment automerges.
        let db_path = self.db_path.clone();
        let schema_version = self.schema_version;
        let active_memories = tokio::task::spawn_blocking(move || -> Result<u64> {
            let mut conn = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|err| {
                MemoryError::Storage(format!(
                    "open sqlite health_check '{}': {err}",
                    db_path.display()
                ))
            })?;
            configure_reader_connection(&mut conn)?;
            let quick: String = conn
                .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
                .map_err(|err| MemoryError::Storage(format!("PRAGMA quick_check: {err}")))?;
            if quick != "ok" {
                return Err(MemoryError::Storage(format!(
                    "PRAGMA quick_check returned '{quick}'"
                )));
            }
            let active: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM memories WHERE valid_to_ms IS NULL",
                    [],
                    |row| row.get(0),
                )
                .map_err(|err| MemoryError::Storage(format!("count active memories: {err}")))?;
            Ok(u64::try_from(active).unwrap_or(0))
        })
        .await
        .map_err(|err| MemoryError::Storage(format!("sqlite health_check task failed: {err}")))??;

        Ok(BackendHealth {
            backend: "sqlite".to_owned(),
            schema_version,
            active_memories,
        })
    }

    async fn stats(&self) -> Result<BackendStats> {
        let db_path = self.db_path.clone();
        let schema_version = self.schema_version;
        let embeddings_ready = u64::try_from(
            self.vector_cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
        )
        .unwrap_or(0);

        let (
            db_bytes,
            active_memories,
            historical_memories,
            entities,
            edges,
            banks,
            episodes,
            cursors_tracked,
            mental_models,
            mental_models_dirty,
            last_dream_ms,
        ) = self
            .read_with(move |conn| {
                let db_bytes = db_file_size_bytes(&db_path);
                let active = query_count(
                    conn,
                    "SELECT COUNT(*) FROM memories WHERE valid_to_ms IS NULL",
                )?;
                let historical = query_count(
                    conn,
                    "SELECT COUNT(*) FROM memories WHERE valid_to_ms IS NOT NULL",
                )?;
                let entities = query_count(conn, "SELECT COUNT(*) FROM entities")?;
                let edges = query_count(conn, "SELECT COUNT(*) FROM memory_edges")?;
                let banks = query_count(conn, "SELECT COUNT(DISTINCT bank) FROM memories")?;
                let episodes = query_count(conn, "SELECT COUNT(*) FROM episodes")?;
                let cursors = query_count(conn, "SELECT COUNT(*) FROM stream_cursors")?;
                let models = query_count(conn, "SELECT COUNT(*) FROM mental_models")?;
                let models_dirty =
                    query_count(conn, "SELECT COUNT(*) FROM mental_models WHERE dirty != 0")?;
                let last_dream_ms: Option<i64> = conn
                    .query_row(
                        "SELECT value FROM memory_meta WHERE key = ?1",
                        params![META_KEY_LAST_DREAM_MS],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(|err| MemoryError::Storage(format!("query last_dream_ms: {err}")))?
                    .and_then(|s| s.parse::<i64>().ok());
                Ok((
                    db_bytes,
                    active,
                    historical,
                    entities,
                    edges,
                    banks,
                    episodes,
                    cursors,
                    models,
                    models_dirty,
                    last_dream_ms,
                ))
            })
            .await?;

        Ok(BackendStats {
            backend: "sqlite".to_owned(),
            db_bytes,
            schema_version,
            active_memories,
            historical_memories,
            entities,
            edges,
            banks,
            episodes,
            cursors_tracked,
            mental_models,
            mental_models_dirty,
            last_dream_ms,
            embeddings_ready,
            embeddings_pending: active_memories.saturating_sub(embeddings_ready),
        })
    }

    async fn remember(&self, mut input: WriteMemoryInput) -> Result<WriteMemoryOutcome> {
        validate_bank_path(&input.bank)?;
        let trimmed = input.content.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_MEMORY_CONTENT_BYTES {
            return Err(MemoryError::InvalidArgument(format!(
                "memory content must be 1..={MAX_MEMORY_CONTENT_BYTES} non-whitespace UTF-8 bytes"
            )));
        }
        input.content = trimmed.to_owned();
        if !input.confidence.is_finite() || !(0.0..=1.0).contains(&input.confidence) {
            return Err(MemoryError::InvalidArgument(format!(
                "confidence {} must be in 0.0..=1.0",
                input.confidence
            )));
        }

        // Normalize embedding if present.
        let normalized_embedding = input.embedding.take().and_then(normalize_optional_vec);
        let suppress_semantic_dup = looks_like_state_change(&input.content);
        let vcache = Arc::clone(&self.vector_cache);
        let gcache = Arc::clone(&self.graph_cache);
        let known_banks = Arc::clone(&self.known_banks);

        // Execute pre-query, SQLite IMMEDIATE commit, and RAM cache sync strictly serialized on
        // the dedicated writer thread so concurrent writers can never reorder cache state.
        self.writer
            .call(move |conn| -> Result<WriteMemoryOutcome> {
                let (vec_near_dups, semantic_neighbors) =
                    if let Some(vec) = normalized_embedding.as_deref() {
                        let guard = vcache
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let near_dups = if suppress_semantic_dup {
                            Vec::new()
                        } else {
                            guard
                                .search(vec, |b| b == input.bank, input.calibration.near_dup_sim, 8)
                                .into_iter()
                                .map(|(id, _)| id)
                                .collect()
                        };
                        let neighbors = guard.find_semantic_neighbors(
                            &input.bank,
                            "",
                            vec,
                            input.calibration.semantic_edge_sim,
                            MAX_SEMANTIC_EDGES_PER_WRITE,
                        );
                        (near_dups, neighbors)
                    } else {
                        (Vec::new(), Vec::new())
                    };

                let tx_res = execute_remember_tx(
                    conn,
                    &input,
                    normalized_embedding.as_deref(),
                    &vec_near_dups,
                    &semantic_neighbors,
                )?;
                apply_remember_caches(
                    &vcache,
                    &gcache,
                    &known_banks,
                    &tx_res,
                    normalized_embedding,
                );
                Ok(tx_res.outcome)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn forget(&self, input: ForgetMemoryInput) -> Result<ForgetMemoryOutcome> {
        let vcache = Arc::clone(&self.vector_cache);
        let gcache = Arc::clone(&self.graph_cache);
        self.writer
            .call(move |conn| -> Result<ForgetMemoryOutcome> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| MemoryError::Storage(format!("begin forget tx: {err}")))?;

                let row: Option<(String, Option<i64>)> = tx
                    .query_row(
                        "SELECT bank, valid_to_ms FROM memories WHERE id = ?1",
                        params![input.memory_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|err| MemoryError::Storage(format!("lookup memory for forget: {err}")))?;

                let Some((bank, existing_valid_to)) = row else {
                    return Err(MemoryError::NotFound(format!(
                        "memory '{}' not found",
                        input.memory_id
                    )));
                };

                if let Some(prev_ts) = existing_valid_to {
                    return Ok(ForgetMemoryOutcome {
                        memory_id: input.memory_id,
                        bank,
                        valid_to_ms: prev_ts,
                        invalidated: false,
                    });
                }

                tx.execute(
                    "UPDATE memories SET valid_to_ms = ?1, superseded_by = COALESCE(?2, superseded_by) WHERE id = ?3",
                    params![input.now_ms, input.superseded_by, input.memory_id],
                )
                .map_err(|err| MemoryError::Storage(format!("update valid_to_ms: {err}")))?;

                if let Some(ref sup_id) = input.superseded_by {
                    tx.execute(
                        "INSERT OR IGNORE INTO memory_edges(src_id, dst_id, edge_kind, weight, created_at_ms)
                         VALUES (?1, ?2, ?3, 1.0, ?4)",
                        params![sup_id, input.memory_id, EdgeKind::Supersedes.as_str(), input.now_ms],
                    )
                    .map_err(|err| MemoryError::Storage(format!("insert supersedes edge: {err}")))?;
                }

                mark_matching_mental_models_dirty_tx(&tx, &bank)?;

                tx.commit()
                    .map_err(|err| MemoryError::Storage(format!("commit forget tx: {err}")))?;

                vcache
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&input.memory_id);
                gcache
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .evict_memory(&input.memory_id);

                Ok(ForgetMemoryOutcome {
                    memory_id: input.memory_id,
                    bank,
                    valid_to_ms: input.now_ms,
                    invalidated: true,
                })
            })
            .await
            .map_err(map_writer_err)
    }

    async fn get_memory(&self, memory_id: &str) -> Result<Option<MemoryDetail>> {
        let id = memory_id.to_owned();
        self.read_with(move |conn| load_memory_detail(conn, &id))
            .await
    }

    async fn load_memories_by_ids(&self, ids: &[String]) -> Result<Vec<MemoryRecord>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids_owned = ids.to_vec();
        self.read_with(move |conn| load_memories_by_ids_sync(conn, &ids_owned))
            .await
    }

    async fn list_memories(&self, req: &MemoryListRequest) -> Result<MemoryListResponse> {
        if let Some(ref bank) = req.bank {
            validate_bank_pattern(bank)?;
        }
        let req_owned = req.clone();
        self.read_with(move |conn| list_memories_sync(conn, &req_owned))
            .await
    }

    async fn list_banks(&self) -> Result<Vec<BankSummary>> {
        self.read_with(list_banks_sync).await
    }

    async fn list_bank_names(&self) -> Result<Vec<String>> {
        Ok(self
            .known_banks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect())
    }

    async fn bm25_search(
        &self,
        fts_match_query: &str,
        opts: &CandidateQueryOpts,
    ) -> Result<Vec<Bm25Hit>> {
        if fts_match_query.trim().is_empty() || opts.limit == 0 {
            return Ok(Vec::new());
        }
        let query = fts_match_query.to_owned();
        let opts_owned = opts.clone();
        self.read_with(move |conn| bm25_search_sync(conn, &query, &opts_owned))
            .await
    }

    async fn vector_search(
        &self,
        query_vec: &[f32],
        opts: &CandidateQueryOpts,
        min_sim: f32,
    ) -> Result<Vec<(String, f32)>> {
        if opts.limit == 0 {
            return Ok(Vec::new());
        }
        let needs_meta_filter = opts.kind.is_some()
            || !opts.tags.is_empty()
            || opts.since_ms.is_some()
            || opts.until_ms.is_some();
        let scan_limit = if needs_meta_filter {
            opts.limit.saturating_mul(32).max(1_024)
        } else {
            opts.limit
        };

        // Scan active vectors inside VectorCache with ACL bank filter first.
        let raw_hits = {
            let guard = self
                .vector_cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.search(
                query_vec,
                |bank| opts.allows_bank(bank),
                min_sim,
                scan_limit,
            )
        };
        if raw_hits.is_empty() || !needs_meta_filter {
            return Ok(raw_hits);
        }

        let ids: Vec<String> = raw_hits.iter().map(|(id, _)| id.clone()).collect();
        let records = self.load_memories_by_ids(&ids).await?;
        let allowed_ids: BTreeSet<String> = records
            .into_iter()
            .filter(|rec| record_matches_meta_filters(rec, opts))
            .map(|rec| rec.id)
            .collect();

        let mut filtered: Vec<(String, f32)> = raw_hits
            .into_iter()
            .filter(|(id, _)| allowed_ids.contains(id))
            .collect();
        filtered.truncate(opts.limit);
        Ok(filtered)
    }

    async fn graph_search(
        &self,
        query_text: &str,
        seed_memories: &[(String, f32)],
        opts: &CandidateQueryOpts,
    ) -> Result<Vec<GraphHit>> {
        if opts.limit == 0 {
            return Ok(Vec::new());
        }
        let needs_meta_filter = opts.kind.is_some()
            || !opts.tags.is_empty()
            || opts.since_ms.is_some()
            || opts.until_ms.is_some();
        let spread_limit = if needs_meta_filter {
            opts.limit.saturating_mul(32).max(1_024)
        } else {
            opts.limit
        };

        let (raw_spread, entity_seed_ids) = {
            let guard = self
                .graph_cache
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entity_seeds = guard.entity_seed_memories(query_text, &|b| opts.allows_bank(b));
            let entity_seed_set: BTreeSet<String> =
                entity_seeds.iter().map(|(id, _)| id.clone()).collect();

            let mut combined: HashMap<String, f32> = HashMap::new();
            for (id, w) in entity_seeds {
                let entry = combined.entry(id).or_insert(0.0);
                *entry = entry.max(w);
            }
            for (id, w) in seed_memories {
                let entry = combined.entry(id.clone()).or_insert(0.0);
                *entry = entry.max(*w);
            }
            let seeds_vec: Vec<(String, f32)> = combined.into_iter().collect();
            let spread = guard.spread_activation(
                &seeds_vec,
                |bank| opts.allows_bank(bank),
                DEFAULT_SPREAD_HOPS,
                spread_limit,
            );
            (spread, entity_seed_set)
        };

        if raw_spread.is_empty() {
            return Ok(Vec::new());
        }

        let allowed_ids: Option<BTreeSet<String>> = if needs_meta_filter {
            let ids: Vec<String> = raw_spread.iter().map(|(id, _, _)| id.clone()).collect();
            let records = self.load_memories_by_ids(&ids).await?;
            Some(
                records
                    .into_iter()
                    .filter(|rec| record_matches_meta_filters(rec, opts))
                    .map(|rec| rec.id)
                    .collect(),
            )
        } else {
            None
        };

        let mut hits: Vec<GraphHit> = raw_spread
            .into_iter()
            .filter(|(id, _, _)| allowed_ids.as_ref().is_none_or(|set| set.contains(id)))
            .map(|(memory_id, activation, propagated)| GraphHit {
                entity_matched: entity_seed_ids.contains(&memory_id),
                propagated,
                memory_id,
                activation,
            })
            .collect();
        hits.truncate(opts.limit);
        Ok(hits)
    }

    async fn matches_any_entity(&self, query_text: &str) -> bool {
        self.graph_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .matches_any_entity(query_text)
    }

    async fn touch_accessed(&self, memory_ids: &[String], now_ms: i64) -> Result<()> {
        if memory_ids.is_empty() {
            return Ok(());
        }
        let ids = memory_ids.to_vec();
        self.writer
            .call(move |conn| -> Result<()> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| MemoryError::Storage(format!("begin touch_accessed tx: {err}")))?;
                {
                    let mut stmt = tx
                        .prepare(
                            "UPDATE memories SET access_count = access_count + 1, last_accessed_ms = ?1 WHERE id = ?2",
                        )
                        .map_err(|err| MemoryError::Storage(format!("prepare touch_accessed: {err}")))?;
                    for id in &ids {
                        stmt.execute(params![now_ms, id])
                            .map_err(|err| MemoryError::Storage(format!("touch memory '{id}': {err}")))?;
                    }
                }
                tx.commit()
                    .map_err(|err| MemoryError::Storage(format!("commit touch_accessed: {err}")))?;
                Ok(())
            })
            .await
            .map_err(map_writer_err)
    }

    async fn get_bot_acl(&self, bot_id: &BotId) -> Result<Vec<BankAclRule>> {
        let id = bot_id.clone();
        self.read_with(move |conn| load_bot_acl_sync(conn, &id))
            .await
    }

    async fn set_bot_acl(
        &self,
        req: &MemoryAclSetRequest,
        default_source: &str,
        now_ms: i64,
    ) -> Result<Vec<BankAclRule>> {
        for g in &req.grant {
            validate_bank_pattern(&g.bank_pattern)?;
        }
        for rev in &req.revoke {
            validate_bank_pattern(rev)?;
        }
        let req_owned = req.clone();
        let source = req
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_source)
            .to_owned();

        self.writer
            .call(move |conn| -> Result<Vec<BankAclRule>> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| MemoryError::Storage(format!("begin set_bot_acl tx: {err}")))?;

                if req_owned.replace_all {
                    tx.execute(
                        "DELETE FROM bot_bank_acl WHERE bot_id = ?1",
                        params![req_owned.bot_id.as_str()],
                    )
                    .map_err(|err| MemoryError::Storage(format!("clear bot_bank_acl: {err}")))?;
                }
                for pattern in &req_owned.revoke {
                    tx.execute(
                        "DELETE FROM bot_bank_acl WHERE bot_id = ?1 AND bank_pattern = ?2",
                        params![req_owned.bot_id.as_str(), pattern],
                    )
                    .map_err(|err| MemoryError::Storage(format!("revoke bot_bank_acl: {err}")))?;
                }
                for grant in &req_owned.grant {
                    tx.execute(
                        "INSERT INTO bot_bank_acl(bot_id, bank_pattern, permission, source, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(bot_id, bank_pattern) DO UPDATE SET
                             permission = excluded.permission,
                             source = excluded.source,
                             updated_at_ms = excluded.updated_at_ms",
                        params![
                            req_owned.bot_id.as_str(),
                            grant.bank_pattern,
                            grant.permission.as_str(),
                            source,
                            now_ms,
                        ],
                    )
                    .map_err(|err| MemoryError::Storage(format!("upsert bot_bank_acl: {err}")))?;
                }

                tx.commit()
                    .map_err(|err| MemoryError::Storage(format!("commit set_bot_acl tx: {err}")))?;

                load_bot_acl_sync(conn, &req_owned.bot_id)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn upsert_episode(&self, episode: &EpisodeRecord) -> Result<EpisodeRecord> {
        let ep = episode.clone();
        self.writer
            .call(move |conn| -> Result<EpisodeRecord> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| MemoryError::Storage(format!("begin upsert_episode tx: {err}")))?;
                let tags_json = serde_json::to_string(&ep.tags)
                    .map_err(|err| MemoryError::Storage(format!("encode episode tags: {err}")))?;
                let start_i64 = i64::try_from(ep.start_event_id).unwrap_or(i64::MAX);
                let end_i64 = i64::try_from(ep.end_event_id).unwrap_or(i64::MAX);
                tx.execute(
                    "INSERT INTO episodes(id, stream_key, bot_id, channel_id, start_event_id, end_event_id,
                                          started_at_ms, ended_at_ms, summary, tags_json, status)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(stream_key, start_event_id, end_event_id) DO UPDATE SET
                         summary = excluded.summary,
                         tags_json = excluded.tags_json,
                         ended_at_ms = excluded.ended_at_ms,
                         status = excluded.status",
                    params![
                        ep.id,
                        ep.stream_key,
                        ep.bot_id.as_ref().map(BotId::as_str),
                        ep.channel_id.as_ref().map(SourceId::as_str),
                        start_i64,
                        end_i64,
                        ep.started_at_ms,
                        ep.ended_at_ms,
                        ep.summary,
                        tags_json,
                        ep.status,
                    ],
                )
                .map_err(|err| MemoryError::Storage(format!("upsert episode: {err}")))?;

                let canonical = tx
                    .query_row(
                        "SELECT id, stream_key, bot_id, channel_id, start_event_id, end_event_id,
                                started_at_ms, ended_at_ms, summary, tags_json, status
                         FROM episodes
                         WHERE stream_key = ?1 AND start_event_id = ?2 AND end_event_id = ?3",
                        params![ep.stream_key, start_i64, end_i64],
                        decode_episode_row,
                    )
                    .map_err(|err| {
                        MemoryError::Storage(format!("load canonical upserted episode: {err}"))
                    })?;

                tx.commit()
                    .map_err(|err| MemoryError::Storage(format!("commit upsert_episode tx: {err}")))?;
                Ok(canonical)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn get_episode(&self, episode_id: &str) -> Result<Option<EpisodeRecord>> {
        let id = episode_id.to_owned();
        self.read_with(move |conn| load_episode_by_id_sync(conn, &id))
            .await
    }

    async fn get_stream_cursor(&self, stream_key: &str) -> Result<Option<StreamCursor>> {
        let key = stream_key.to_owned();
        self.read_with(move |conn| {
            conn.query_row(
                "SELECT stream_key, last_event_id, last_processed_ms
                 FROM stream_cursors WHERE stream_key = ?1",
                params![key],
                decode_stream_cursor_row,
            )
            .optional()
            .map_err(|err| MemoryError::Storage(format!("get stream_cursor '{key}': {err}")))
        })
        .await
    }

    async fn upsert_stream_cursor(&self, cursor: &StreamCursor) -> Result<()> {
        let c = cursor.clone();
        self.writer
            .call(move |conn| -> Result<()> {
                let last_id = i64::try_from(c.last_event_id).unwrap_or(i64::MAX);
                conn.execute(
                    "INSERT INTO stream_cursors(stream_key, last_event_id, last_processed_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(stream_key) DO UPDATE SET
                         last_event_id = MAX(stream_cursors.last_event_id, excluded.last_event_id),
                         last_processed_ms = excluded.last_processed_ms",
                    params![c.stream_key, last_id, c.last_processed_ms],
                )
                .map_err(|err| {
                    MemoryError::Storage(format!("upsert stream_cursor '{}': {err}", c.stream_key))
                })?;
                Ok(())
            })
            .await
            .map_err(map_writer_err)
    }

    async fn list_stream_cursors(&self) -> Result<Vec<StreamCursor>> {
        self.read_with(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT stream_key, last_event_id, last_processed_ms
                     FROM stream_cursors ORDER BY stream_key ASC",
                )
                .map_err(|err| {
                    MemoryError::Storage(format!("prepare list_stream_cursors: {err}"))
                })?;
            stmt.query_map([], decode_stream_cursor_row)
                .map_err(|err| MemoryError::Storage(format!("query list_stream_cursors: {err}")))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|err| MemoryError::Storage(format!("collect list_stream_cursors: {err}")))
        })
        .await
    }

    async fn find_relevant_entities(
        &self,
        transcript: &str,
        limit: usize,
    ) -> Result<Vec<EntitySummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let matched_ids: BTreeSet<String> = self
            .graph_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .find_matched_entities(transcript);
        self.read_with(move |conn| find_relevant_entities_sync(conn, &matched_ids, limit))
            .await
    }

    async fn add_memory_edge(
        &self,
        src_id: &str,
        dst_id: &str,
        edge_kind: EdgeKind,
        weight: f32,
        created_at_ms: i64,
    ) -> Result<bool> {
        if src_id == dst_id {
            return Ok(false);
        }
        let src = src_id.to_owned();
        let dst = dst_id.to_owned();
        let clamped = weight.clamp(0.05, 1.0);
        let gcache = Arc::clone(&self.graph_cache);
        self.writer
            .call(move |conn| -> Result<bool> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin add_memory_edge tx: {err}"))
                    })?;
                let active_count: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM memories WHERE id IN (?1, ?2) AND valid_to_ms IS NULL",
                        params![src, dst],
                        |r| r.get(0),
                    )
                    .map_err(|err| {
                        MemoryError::Storage(format!("verify edge endpoints active: {err}"))
                    })?;
                if active_count < 2 {
                    return Ok(false);
                }
                let ok = insert_edge_tx(&tx, &src, &dst, edge_kind, clamped, created_at_ms)?;
                tx.commit()
                    .map_err(|err| MemoryError::Storage(format!("commit add_memory_edge tx: {err}")))?;
                if ok {
                    gcache
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .add_edge(&src, &dst, edge_kind, clamped);
                }
                Ok(ok)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let key_owned = key.to_owned();
        self.read_with(move |conn| {
            conn.query_row(
                "SELECT value FROM memory_meta WHERE key = ?1",
                params![key_owned],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|err| MemoryError::Storage(format!("get memory_meta '{key_owned}': {err}")))
        })
        .await
    }

    async fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let key_owned = key.to_owned();
        let value_owned = value.to_owned();
        self.writer
            .call(move |conn| -> Result<()> { upsert_meta_conn(conn, &key_owned, &value_owned) })
            .await
            .map_err(map_writer_err)
    }

    async fn reconcile_embedding_space(&self, model_id: &str, dim: usize) -> Result<u64> {
        let model_trimmed = model_id.trim();
        if model_trimmed.is_empty() || dim == 0 {
            return Err(MemoryError::InvalidArgument(
                "reconcile_embedding_space requires non-empty model_id and dim > 0".to_owned(),
            ));
        }
        let model_owned = model_trimmed.to_owned();
        let dim_str = dim.to_string();
        let vcache = Arc::clone(&self.vector_cache);
        let gcache = Arc::clone(&self.graph_cache);

        self.writer
            .call(move |conn| -> Result<u64> {
                let (space_changed, cleared) =
                    reconcile_embedding_space_tx(conn, &model_owned, &dim_str)?;
                if space_changed {
                    vcache
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clear();
                    if cleared > 0 {
                        gcache
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove_edges_of_kind(EdgeKind::Semantic);
                    }
                }
                Ok(cleared)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn list_unembedded_memories(&self, limit: usize) -> Result<Vec<UnembeddedMemory>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let cap = i64::try_from(limit).unwrap_or(i64::MAX);
        self.read_with(move |conn| list_unembedded_memories_sync(conn, cap))
            .await
    }

    async fn store_memory_embeddings(
        &self,
        items: Vec<EmbeddingBackfillItem>,
        calibration: EmbeddingCalibration,
    ) -> Result<EmbeddingBackfillReport> {
        let vcache_stage = Arc::clone(&self.vector_cache);
        let staged = tokio::task::spawn_blocking(move || {
            stage_backfill_items(&vcache_stage, items, calibration)
        })
        .await
        .map_err(|err| MemoryError::Storage(format!("stage backfill task failed: {err}")))?;
        if staged.is_empty() {
            return Ok(EmbeddingBackfillReport {
                embeddings_stored: 0,
                semantic_edges_created: 0,
            });
        }

        let vcache = Arc::clone(&self.vector_cache);
        let gcache = Arc::clone(&self.graph_cache);
        self.writer
            .call(move |conn| -> Result<EmbeddingBackfillReport> {
                let commit = execute_backfill_embeddings_tx(conn, staged)?;
                if !commit.stored_vectors.is_empty() {
                    let mut vc = vcache
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (memory_id, bank, vec) in commit.stored_vectors {
                        vc.upsert(memory_id, bank, vec);
                    }
                }
                if !commit.woven_edges.is_empty() {
                    let mut gc = gcache
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for edge in &commit.woven_edges {
                        gc.add_edge(&edge.src_id, &edge.dst_id, edge.edge_kind, edge.weight);
                    }
                }
                Ok(EmbeddingBackfillReport {
                    embeddings_stored: commit.embeddings_stored,
                    semantic_edges_created: commit.woven_edges.len(),
                })
            })
            .await
            .map_err(map_writer_err)
    }

    async fn list_mental_models(&self) -> Result<Vec<MentalModelRecord>> {
        self.read_with(|conn| list_mental_models_sync(conn)).await
    }

    async fn list_mental_models_with_revision(&self) -> Result<Vec<VersionedMentalModel>> {
        self.read_with(|conn| list_mental_models_with_revision_sync(conn))
            .await
    }

    async fn get_mental_model(&self, slug: &str) -> Result<Option<MentalModelRecord>> {
        let slug = slug.to_owned();
        self.read_with(move |conn| get_mental_model_sync(conn, &slug))
            .await
    }

    async fn get_mental_model_with_revision(
        &self,
        slug: &str,
    ) -> Result<Option<VersionedMentalModel>> {
        let slug = slug.to_owned();
        self.read_with(move |conn| get_mental_model_with_revision_sync(conn, &slug))
            .await
    }

    async fn save_mental_model(&self, model: &MentalModelRecord) -> Result<()> {
        let model = model.clone();
        self.writer
            .call(move |conn| -> Result<()> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin save_mental_model tx: {err}"))
                    })?;
                save_mental_model_tx(&tx, &model)?;
                tx.commit()
                    .map_err(|err| MemoryError::Storage(format!("commit save_mental_model: {err}")))
            })
            .await
            .map_err(map_writer_err)
    }

    async fn commit_mental_model_compilation(
        &self,
        model: &MentalModelRecord,
        expected_revision: u64,
    ) -> Result<CommitMentalModelOutcome> {
        let model = model.clone();
        self.writer
            .call(move |conn| -> Result<CommitMentalModelOutcome> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!(
                            "begin commit_mental_model_compilation tx: {err}"
                        ))
                    })?;
                let outcome = commit_mental_model_compilation_tx(&tx, &model, expected_revision)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit mental_model compilation: {err}"))
                })?;
                Ok(outcome)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn clear_mental_model_dirty_if_revision(
        &self,
        slug: &str,
        expected_revision: u64,
    ) -> Result<bool> {
        let slug = slug.to_owned();
        self.writer
            .call(move |conn| -> Result<bool> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin clear_mental_model_dirty tx: {err}"))
                    })?;
                let updated =
                    clear_mental_model_dirty_if_revision_tx(&tx, &slug, expected_revision)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit clear_mental_model_dirty: {err}"))
                })?;
                Ok(updated)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn mark_mental_model_dirty_if_revision(
        &self,
        slug: &str,
        expected_revision: u64,
    ) -> Result<bool> {
        let slug = slug.to_owned();
        self.writer
            .call(move |conn| -> Result<bool> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin mark_mental_model_dirty tx: {err}"))
                    })?;
                let updated =
                    mark_mental_model_dirty_if_revision_tx(&tx, &slug, expected_revision)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit mark_mental_model_dirty: {err}"))
                })?;
                Ok(updated)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn set_mental_model(
        &self,
        req: &MemoryModelSetRequest,
        max_slot_bytes: usize,
    ) -> Result<SetMentalModelOutcome> {
        let req = req.clone();
        self.writer
            .call(move |conn| -> Result<SetMentalModelOutcome> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin set_mental_model tx: {err}"))
                    })?;
                let outcome = set_mental_model_tx(&tx, &req, max_slot_bytes)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit set_mental_model: {err}"))
                })?;
                Ok(outcome)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn upsert_mental_model(
        &self,
        model: &MentalModelRecord,
    ) -> Result<UpsertMentalModelOutcome> {
        let model = model.clone();
        self.writer
            .call(move |conn| -> Result<UpsertMentalModelOutcome> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin upsert_mental_model tx: {err}"))
                    })?;
                let outcome = upsert_mental_model_tx(&tx, &model)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit upsert_mental_model: {err}"))
                })?;
                Ok(outcome)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn delete_mental_model(&self, slug: &str) -> Result<bool> {
        let slug = slug.to_owned();
        self.writer
            .call(move |conn| -> Result<bool> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin delete_mental_model tx: {err}"))
                    })?;
                let deleted = delete_mental_model_tx(&tx, &slug)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit delete_mental_model: {err}"))
                })?;
                Ok(deleted)
            })
            .await
            .map_err(map_writer_err)
    }

    async fn list_recent_memories_since(
        &self,
        since_ingested_ms: i64,
        since_id: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        let since_id_owned = since_id.to_owned();
        self.read_with(move |conn| {
            list_recent_memories_since_sync(conn, since_ingested_ms, &since_id_owned, limit)
        })
        .await
    }

    async fn find_conflict_candidates(
        &self,
        target: &MemoryRecord,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        let target = target.clone();
        let vcache = Arc::clone(&self.vector_cache);
        self.read_with(move |conn| find_conflict_candidates_sync(conn, &vcache, &target, limit))
            .await
    }

    async fn list_entity_alias_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<(EntitySummary, EntitySummary)>> {
        self.read_with(move |conn| list_entity_alias_candidates_sync(conn, limit))
            .await
    }

    async fn record_rejected_entity_pairs(&self, pairs: &[(String, String)]) -> Result<()> {
        if pairs.is_empty() {
            return Ok(());
        }
        let pairs_owned = pairs.to_vec();
        self.writer
            .call(move |conn| -> Result<()> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!(
                            "begin record_rejected_entity_pairs tx: {err}"
                        ))
                    })?;
                record_rejected_entity_pairs_tx(&tx, &pairs_owned)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit record_rejected_entity_pairs tx: {err}"))
                })
            })
            .await
            .map_err(map_writer_err)
    }

    async fn merge_entity_into(&self, canonical_id: &str, duplicate_id: &str) -> Result<bool> {
        let canonical = canonical_id.to_owned();
        let duplicate = duplicate_id.to_owned();
        let gcache = Arc::clone(&self.graph_cache);
        self.writer
            .call(move |conn| -> Result<bool> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin merge_entity_into tx: {err}"))
                    })?;
                let merged_aliases = merge_entity_into_tx(&tx, &canonical, &duplicate)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit merge_entity_into tx: {err}"))
                })?;
                if let Some(ref aliases) = merged_aliases {
                    gcache
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .merge_entity(&canonical, &duplicate, aliases);
                }
                Ok(merged_aliases.is_some())
            })
            .await
            .map_err(map_writer_err)
    }

    async fn find_observation_clusters(
        &self,
        min_items: usize,
        max_clusters: usize,
    ) -> Result<Vec<ObservationCluster>> {
        self.read_with(move |conn| find_observation_clusters_sync(conn, min_items, max_clusters))
            .await
    }

    async fn propagate_observation_provenance(
        &self,
        obs_id: &str,
        source_memory_ids: &[String],
        now_ms: i64,
    ) -> Result<usize> {
        let obs = obs_id.to_owned();
        let sources = source_memory_ids.to_vec();
        let gcache = Arc::clone(&self.graph_cache);
        self.writer
            .call(move |conn| -> Result<usize> {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|err| {
                        MemoryError::Storage(format!("begin observation provenance tx: {err}"))
                    })?;
                let edges = propagate_observation_provenance_tx(&tx, &obs, &sources, now_ms)?;
                tx.commit().map_err(|err| {
                    MemoryError::Storage(format!("commit observation provenance tx: {err}"))
                })?;
                if !edges.is_empty() {
                    let mut gc = gcache
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (src, dst) in &edges {
                        gc.add_edge(src, dst, EdgeKind::Derived, 0.90);
                    }
                }
                Ok(edges.len())
            })
            .await
            .map_err(map_writer_err)
    }

    async fn list_memories_for_bank_pattern(
        &self,
        bank_pattern: &str,
        include_historical: bool,
        fair_per_bank: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        let pattern = bank_pattern.to_owned();
        self.read_with(move |conn| {
            list_memories_for_bank_pattern_sync(
                conn,
                &pattern,
                include_historical,
                fair_per_bank,
                limit,
            )
        })
        .await
    }

    async fn query_graph(&self, req: &MemoryGraphRequest) -> Result<MemoryGraphResponse> {
        if let Some(ref bank) = req.bank {
            validate_bank_pattern(bank)?;
        }
        let req_owned = req.clone();
        self.read_with(move |conn| query_graph_sync(conn, &req_owned))
            .await
    }

    async fn list_entities(
        &self,
        req: &MemoryEntityListRequest,
    ) -> Result<MemoryEntityListResponse> {
        if let Some(ref bank) = req.bank {
            validate_bank_pattern(bank)?;
        }
        let req_owned = req.clone();
        self.read_with(move |conn| list_entities_sync(conn, &req_owned))
            .await
    }

    async fn list_episodes(
        &self,
        req: &MemoryEpisodeListRequest,
    ) -> Result<MemoryEpisodeListResponse> {
        let req_owned = req.clone();
        self.read_with(move |conn| list_episodes_sync(conn, &req_owned))
            .await
    }
}

fn stage_backfill_items(
    vector_cache: &RwLock<VectorCache>,
    items: Vec<EmbeddingBackfillItem>,
    calibration: EmbeddingCalibration,
) -> Vec<StagedBackfillItem> {
    let mut normalized: Vec<(String, String, Vec<f32>, i64)> = Vec::with_capacity(items.len());
    for item in items {
        if let Some(unit_vec) = normalize_optional_vec(item.embedding) {
            normalized.push((item.memory_id, item.bank, unit_vec, item.now_ms));
        }
    }
    if normalized.is_empty() {
        return Vec::new();
    }

    let vcache = vector_cache
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut staged: Vec<StagedBackfillItem> = Vec::with_capacity(normalized.len());

    for (idx, (memory_id, bank, unit_vec, now_ms)) in normalized.iter().enumerate() {
        let mut candidates: HashMap<String, f32> = vcache
            .find_semantic_neighbors(
                bank,
                memory_id,
                unit_vec,
                calibration.semantic_edge_sim,
                MAX_SEMANTIC_EDGES_PER_WRITE,
            )
            .into_iter()
            .collect();

        // Also discover same-bank semantic bridges among earlier items in this backfill batch.
        for (prev_id, prev_bank, prev_vec, _) in &normalized[..idx] {
            if prev_bank != bank || prev_id == memory_id {
                continue;
            }
            let sim = dot_product(unit_vec, prev_vec);
            if sim >= calibration.semantic_edge_sim {
                let entry = candidates.entry(prev_id.clone()).or_insert(0.0);
                *entry = entry.max(sim);
            }
        }

        let mut neighbors: Vec<(String, f32)> = candidates.into_iter().collect();
        neighbors.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        neighbors.truncate(MAX_SEMANTIC_EDGES_PER_WRITE);

        staged.push(StagedBackfillItem {
            memory_id: memory_id.clone(),
            bank: bank.clone(),
            unit_vec: unit_vec.clone(),
            now_ms: *now_ms,
            semantic_neighbors: neighbors,
        });
    }
    staged
}

fn apply_remember_caches(
    vector_cache: &RwLock<VectorCache>,
    graph_cache: &RwLock<GraphCache>,
    known_banks: &RwLock<BTreeSet<String>>,
    tx_res: &WriteTxCommit,
    normalized_embedding: Option<Vec<f32>>,
) {
    if tx_res.stored_embedding
        && let Some(vec) = normalized_embedding
    {
        vector_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upsert(
                tx_res.outcome.memory.id.clone(),
                tx_res.outcome.memory.bank.clone(),
                vec,
            );
    }
    if tx_res.outcome.created {
        known_banks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(tx_res.outcome.memory.bank.clone());
        let mut gcache = graph_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        gcache.register_memory(
            tx_res.outcome.memory.id.clone(),
            tx_res.outcome.memory.bank.clone(),
        );
        for (entity_id, aliases) in &tx_res.linked_entities {
            gcache.link_entity(&tx_res.outcome.memory.id, entity_id, aliases);
        }
        for edge in &tx_res.woven_edges {
            gcache.add_edge(&edge.src_id, &edge.dst_id, edge.edge_kind, edge.weight);
        }
    }
}

struct StagedBackfillItem {
    memory_id: String,
    bank: String,
    unit_vec: Vec<f32>,
    now_ms: i64,
    semantic_neighbors: Vec<(String, f32)>,
}

struct BackfillTxCommit {
    embeddings_stored: usize,
    stored_vectors: Vec<(String, String, Vec<f32>)>,
    woven_edges: Vec<MemoryEdgeRecord>,
}

fn upsert_meta_conn(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO memory_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|err| MemoryError::Storage(format!("upsert memory_meta '{key}': {err}")))?;
    Ok(())
}

fn reconcile_embedding_space_tx(
    conn: &mut Connection,
    model_id: &str,
    dim_str: &str,
) -> Result<(bool, u64)> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| {
            MemoryError::Storage(format!("begin reconcile_embedding_space tx: {err}"))
        })?;

    let existing_model: Option<String> = tx
        .query_row(
            "SELECT value FROM memory_meta WHERE key = ?1",
            params![META_KEY_EMBEDDING_MODEL],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("read embedding_model meta: {err}")))?;
    let existing_dim: Option<String> = tx
        .query_row(
            "SELECT value FROM memory_meta WHERE key = ?1",
            params![META_KEY_EMBEDDING_DIM],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("read embedding_dim meta: {err}")))?;

    if existing_model.as_deref() == Some(model_id) && existing_dim.as_deref() == Some(dim_str) {
        return Ok((false, 0));
    }

    upsert_meta_conn(&tx, META_KEY_EMBEDDING_MODEL, model_id)?;
    upsert_meta_conn(&tx, META_KEY_EMBEDDING_DIM, dim_str)?;

    let cleared_rows = tx
        .execute(
            "UPDATE memories SET embedding = NULL WHERE embedding IS NOT NULL",
            [],
        )
        .map_err(|err| MemoryError::Storage(format!("clear incompatible embeddings: {err}")))?;
    let cleared = u64::try_from(cleared_rows).unwrap_or(0);
    if cleared > 0 {
        tx.execute(
            "DELETE FROM memory_edges WHERE edge_kind = ?1",
            params![EdgeKind::Semantic.as_str()],
        )
        .map_err(|err| MemoryError::Storage(format!("clear stale semantic edges: {err}")))?;
    }

    tx.commit().map_err(|err| {
        MemoryError::Storage(format!("commit reconcile_embedding_space tx: {err}"))
    })?;
    Ok((true, cleared))
}

fn list_unembedded_memories_sync(conn: &mut Connection, cap: i64) -> Result<Vec<UnembeddedMemory>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, bank, content, ingested_at_ms
             FROM memories
             WHERE valid_to_ms IS NULL AND embedding IS NULL
             ORDER BY ingested_at_ms DESC, id DESC
             LIMIT ?1",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare list_unembedded_memories: {err}")))?;
    let rows = stmt
        .query_map(params![cap], |r| {
            Ok(UnembeddedMemory {
                id: r.get(0)?,
                bank: r.get(1)?,
                content: r.get(2)?,
                ingested_at_ms: r.get(3)?,
            })
        })
        .map_err(|err| MemoryError::Storage(format!("query list_unembedded_memories: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect list_unembedded_memories: {err}")))?;
    Ok(rows)
}

fn execute_backfill_embeddings_tx(
    conn: &mut Connection,
    staged: Vec<StagedBackfillItem>,
) -> Result<BackfillTxCommit> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| MemoryError::Storage(format!("begin backfill_embeddings tx: {err}")))?;

    let mut stored_vectors = Vec::with_capacity(staged.len());
    let mut woven_edges = Vec::new();

    for item in staged {
        let blob = encode_f32_le(&item.unit_vec);
        let updated = tx
            .execute(
                "UPDATE memories SET embedding = ?1 WHERE id = ?2 AND valid_to_ms IS NULL",
                params![blob, item.memory_id],
            )
            .map_err(|err| {
                MemoryError::Storage(format!("update embedding '{}': {err}", item.memory_id))
            })?;
        if updated == 0 {
            continue;
        }
        weave_semantic_edges_tx(
            &tx,
            &item.memory_id,
            item.now_ms,
            &item.semantic_neighbors,
            &mut woven_edges,
        )?;
        stored_vectors.push((item.memory_id, item.bank, item.unit_vec));
    }

    tx.commit()
        .map_err(|err| MemoryError::Storage(format!("commit backfill_embeddings tx: {err}")))?;

    Ok(BackfillTxCommit {
        embeddings_stored: stored_vectors.len(),
        stored_vectors,
        woven_edges,
    })
}

type LinkedEntityAliases = Vec<(String, Vec<String>)>;

struct WriteTxCommit {
    outcome: WriteMemoryOutcome,
    linked_entities: LinkedEntityAliases,
    woven_edges: Vec<MemoryEdgeRecord>,
    stored_embedding: bool,
}

fn execute_remember_tx(
    conn: &mut Connection,
    input: &WriteMemoryInput,
    normalized_embedding: Option<&[f32]>,
    vec_near_dups: &[String],
    semantic_neighbors: &[(String, f32)],
) -> Result<WriteTxCommit> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| MemoryError::Storage(format!("begin remember tx: {err}")))?;

    let content_norm = normalize_content(&input.content);
    if let Some(dup_id) =
        find_active_duplicate_tx(&tx, &input.bank, input.kind, &content_norm, vec_near_dups)?
    {
        return reinforce_duplicate_tx(tx, &dup_id, input, normalized_embedding);
    }

    let mem_id = insert_new_memory_tx(&tx, input, &content_norm, normalized_embedding)?;
    let (linked_entities, mut woven_edges) = weave_entity_edges_tx(&tx, &mem_id, input)?;
    if let Some(temporal_edge) = weave_temporal_edge_tx(&tx, &mem_id, input)? {
        woven_edges.push(temporal_edge);
    }
    weave_semantic_edges_tx(
        &tx,
        &mem_id,
        input.ingested_at_ms,
        semantic_neighbors,
        &mut woven_edges,
    )?;

    let memory = load_memory_by_id_tx(&tx, &mem_id)?
        .ok_or_else(|| MemoryError::Storage(format!("inserted memory '{mem_id}' missing")))?;

    mark_matching_mental_models_dirty_tx(&tx, &input.bank)?;

    tx.commit()
        .map_err(|err| MemoryError::Storage(format!("commit remember tx: {err}")))?;

    let edges_created = woven_edges.len();
    Ok(WriteTxCommit {
        outcome: WriteMemoryOutcome {
            memory,
            created: true,
            edges_created,
        },
        linked_entities,
        woven_edges,
        stored_embedding: normalized_embedding.is_some(),
    })
}

fn find_active_duplicate_tx(
    tx: &rusqlite::Transaction<'_>,
    bank: &str,
    kind: MemoryKind,
    content_norm: &str,
    vec_near_dups: &[String],
) -> Result<Option<String>> {
    let exact_dup: Option<String> = tx
        .query_row(
            "SELECT id FROM memories
             WHERE bank = ?1 AND kind = ?2 AND content_norm = ?3 AND valid_to_ms IS NULL
             LIMIT 1",
            params![bank, kind.as_str(), content_norm],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("check exact dedup: {err}")))?;

    if exact_dup.is_some() {
        return Ok(exact_dup);
    }

    for candidate_id in vec_near_dups {
        let verified: Option<String> = tx
            .query_row(
                "SELECT id FROM memories
                 WHERE id = ?1 AND bank = ?2 AND kind = ?3 AND valid_to_ms IS NULL",
                params![candidate_id, bank, kind.as_str()],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|err| MemoryError::Storage(format!("verify dup candidate: {err}")))?;
        if verified.is_some() {
            return Ok(verified);
        }
    }
    Ok(None)
}

fn reinforce_duplicate_tx(
    tx: rusqlite::Transaction<'_>,
    dup_id: &str,
    input: &WriteMemoryInput,
    normalized_embedding: Option<&[f32]>,
) -> Result<WriteTxCommit> {
    let had_embedding: bool = tx
        .query_row(
            "SELECT (embedding IS NOT NULL) FROM memories WHERE id = ?1",
            params![dup_id],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )
        .map_err(|err| MemoryError::Storage(format!("check duplicate embedding: {err}")))?;

    let emb_blob = normalized_embedding.map(encode_f32_le);
    tx.execute(
        "UPDATE memories
         SET access_count = access_count + 1,
             last_accessed_ms = ?1,
             embedding = COALESCE(embedding, ?2),
             origin = CASE WHEN ?3 = 'explicit' THEN 'explicit' ELSE origin END
         WHERE id = ?4",
        params![
            input.ingested_at_ms,
            emb_blob,
            input.origin.as_str(),
            dup_id,
        ],
    )
    .map_err(|err| MemoryError::Storage(format!("reinforce duplicate memory: {err}")))?;

    if let Some(ref ep_id) = input.episode_id {
        tx.execute(
            "INSERT OR IGNORE INTO memory_evidence(memory_id, episode_id) VALUES (?1, ?2)",
            params![dup_id, ep_id],
        )
        .map_err(|err| MemoryError::Storage(format!("link duplicate evidence: {err}")))?;
    }

    let memory = load_memory_by_id_tx(&tx, dup_id)?
        .ok_or_else(|| MemoryError::Storage(format!("reinforced memory '{dup_id}' missing")))?;

    mark_matching_mental_models_dirty_tx(&tx, &input.bank)?;

    tx.commit()
        .map_err(|err| MemoryError::Storage(format!("commit reinforce tx: {err}")))?;

    Ok(WriteTxCommit {
        outcome: WriteMemoryOutcome {
            memory,
            created: false,
            edges_created: 0,
        },
        linked_entities: Vec::new(),
        woven_edges: Vec::new(),
        stored_embedding: !had_embedding && normalized_embedding.is_some(),
    })
}

fn insert_new_memory_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &WriteMemoryInput,
    content_norm: &str,
    normalized_embedding: Option<&[f32]>,
) -> Result<String> {
    let mem_id = generate_prefixed_id("mem");
    let clean_tags = deduplicate_strings(&input.tags);
    let tags_json = serde_json::to_string(&clean_tags)
        .map_err(|err| MemoryError::Storage(format!("encode memory tags: {err}")))?;
    let emb_blob = normalized_embedding.map(encode_f32_le);
    let start_i64 = input
        .start_event_id
        .map(|v| i64::try_from(v).unwrap_or(i64::MAX));
    let end_i64 = input
        .end_event_id
        .map(|v| i64::try_from(v).unwrap_or(i64::MAX));

    tx.execute(
        "INSERT INTO memories(
            id, bank, kind, content, content_norm, tags_json, origin, source_actor,
            confidence, access_count, last_accessed_ms, valid_from_ms, valid_to_ms,
            superseded_by, ingested_at_ms, episode_id, stream_key, start_event_id,
            end_event_id, embedding
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, NULL, ?10, NULL, NULL, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            mem_id,
            input.bank,
            input.kind.as_str(),
            input.content,
            content_norm,
            tags_json,
            input.origin.as_str(),
            input.source_actor,
            f64::from(input.confidence),
            input.valid_from_ms,
            input.ingested_at_ms,
            input.episode_id,
            input.stream_key,
            start_i64,
            end_i64,
            emb_blob,
        ],
    )
    .map_err(|err| MemoryError::Storage(format!("insert memory: {err}")))?;

    let fts_tokens = tokenize_for_fts(&input.content);
    tx.execute(
        "INSERT INTO memories_fts(memory_id, bank, content_tokens) VALUES (?1, ?2, ?3)",
        params![mem_id, input.bank, fts_tokens],
    )
    .map_err(|err| MemoryError::Storage(format!("insert memories_fts: {err}")))?;

    if let Some(ref ep_id) = input.episode_id {
        tx.execute(
            "INSERT OR IGNORE INTO memory_evidence(memory_id, episode_id) VALUES (?1, ?2)",
            params![mem_id, ep_id],
        )
        .map_err(|err| MemoryError::Storage(format!("insert memory_evidence: {err}")))?;
    }
    Ok(mem_id)
}

fn weave_entity_edges_tx(
    tx: &rusqlite::Transaction<'_>,
    mem_id: &str,
    input: &WriteMemoryInput,
) -> Result<(LinkedEntityAliases, Vec<MemoryEdgeRecord>)> {
    let mut linked_entities = Vec::new();
    let mut woven_edges = Vec::new();

    let clean_entities = deduplicate_strings(&input.entities);
    if clean_entities.is_empty() {
        return Ok((linked_entities, woven_edges));
    }

    let total_active = usize::try_from(query_count(
        tx,
        "SELECT COUNT(*) FROM memories WHERE valid_to_ms IS NULL",
    )?)
    .unwrap_or(usize::MAX);

    for raw_entity in clean_entities {
        let alias_norm = normalize_alias(&raw_entity);
        if alias_norm.is_empty() {
            continue;
        }
        let (entity_id, entity_aliases) =
            resolve_or_insert_entity_tx(tx, raw_entity, &alias_norm, input.ingested_at_ms)?;

        tx.execute(
            "INSERT OR IGNORE INTO memory_entities(memory_id, entity_id) VALUES (?1, ?2)",
            params![mem_id, entity_id],
        )
        .map_err(|err| MemoryError::Storage(format!("link memory_entities: {err}")))?;

        let entity_active_raw: i64 = tx
            .query_row(
                "SELECT COUNT(*)
                 FROM memory_entities me
                 JOIN memories m ON m.id = me.memory_id
                 WHERE me.entity_id = ?1 AND m.valid_to_ms IS NULL",
                params![entity_id],
                |r| r.get(0),
            )
            .map_err(|err| MemoryError::Storage(format!("count entity active links: {err}")))?;
        let entity_active = usize::try_from(entity_active_raw).unwrap_or(0);

        if !is_hub_entity(entity_active, total_active) {
            let mut peer_stmt = tx
                .prepare(
                    "SELECT m.id FROM memory_entities me
                     JOIN memories m ON m.id = me.memory_id
                     WHERE me.entity_id = ?1
                       AND m.id != ?2
                       AND m.bank = ?3
                       AND m.valid_to_ms IS NULL
                     ORDER BY m.ingested_at_ms DESC
                     LIMIT ?4",
                )
                .map_err(|err| MemoryError::Storage(format!("prepare entity peers: {err}")))?;
            let peers: Vec<String> = peer_stmt
                .query_map(
                    params![
                        entity_id,
                        mem_id,
                        input.bank,
                        i64::try_from(MAX_ENTITY_COOCCURRENCE_EDGES).unwrap_or(3)
                    ],
                    |r| r.get(0),
                )
                .map_err(|err| MemoryError::Storage(format!("query entity peers: {err}")))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|err| MemoryError::Storage(format!("collect entity peers: {err}")))?;
            drop(peer_stmt);

            for peer_id in peers {
                if insert_edge_tx(
                    tx,
                    mem_id,
                    &peer_id,
                    EdgeKind::Entity,
                    0.85,
                    input.ingested_at_ms,
                )? {
                    woven_edges.push(MemoryEdgeRecord {
                        src_id: mem_id.to_owned(),
                        dst_id: peer_id,
                        edge_kind: EdgeKind::Entity,
                        weight: 0.85,
                        created_at_ms: input.ingested_at_ms,
                    });
                }
            }
        }
        linked_entities.push((entity_id, entity_aliases));
    }

    Ok((linked_entities, woven_edges))
}

fn resolve_or_insert_entity_tx(
    tx: &rusqlite::Transaction<'_>,
    raw_entity: String,
    alias_norm: &str,
    ingested_at_ms: i64,
) -> Result<(String, Vec<String>)> {
    let existing_ent: Option<String> = tx
        .query_row(
            "SELECT entity_id FROM entity_aliases WHERE alias_norm = ?1",
            params![alias_norm],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("lookup entity alias: {err}")))?;

    if let Some(ent_id) = existing_ent {
        tx.execute(
            "UPDATE entities SET mention_count = mention_count + 1, last_seen_ms = ?1 WHERE id = ?2",
            params![ingested_at_ms, ent_id],
        )
        .map_err(|err| MemoryError::Storage(format!("update entity mention_count: {err}")))?;
        let mut alias_stmt = tx
            .prepare("SELECT raw_alias FROM entity_aliases WHERE entity_id = ?1")
            .map_err(|err| {
                MemoryError::Storage(format!("prepare existing entity aliases: {err}"))
            })?;
        let mut all_aliases: Vec<String> = alias_stmt
            .query_map(params![ent_id], |r| r.get(0))
            .map_err(|err| MemoryError::Storage(format!("query existing entity aliases: {err}")))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|err| {
                MemoryError::Storage(format!("collect existing entity aliases: {err}"))
            })?;
        if all_aliases.is_empty() {
            all_aliases.push(raw_entity);
        }
        return Ok((ent_id, all_aliases));
    }

    let ent_id = generate_prefixed_id("ent");
    tx.execute(
        "INSERT INTO entities(id, canonical_name, kind, summary, name_embedding, first_seen_ms, last_seen_ms, mention_count)
         VALUES (?1, ?2, 'concept', '', NULL, ?3, ?3, 1)",
        params![ent_id, raw_entity, ingested_at_ms],
    )
    .map_err(|err| MemoryError::Storage(format!("insert entity: {err}")))?;
    tx.execute(
        "INSERT OR IGNORE INTO entity_aliases(alias_norm, entity_id, raw_alias) VALUES (?1, ?2, ?3)",
        params![alias_norm, ent_id, raw_entity],
    )
    .map_err(|err| MemoryError::Storage(format!("insert entity alias: {err}")))?;
    Ok((ent_id, vec![raw_entity]))
}

fn weave_temporal_edge_tx(
    tx: &rusqlite::Transaction<'_>,
    mem_id: &str,
    input: &WriteMemoryInput,
) -> Result<Option<MemoryEdgeRecord>> {
    let temporal_floor = input.ingested_at_ms.saturating_sub(TEMPORAL_PROXIMITY_MS);
    let prev_temporal: Option<String> = if let Some(ref stream) = input.stream_key {
        tx.query_row(
            "SELECT id FROM memories
             WHERE bank = ?1 AND stream_key = ?2 AND id != ?3 AND valid_to_ms IS NULL
               AND ingested_at_ms >= ?4 AND ingested_at_ms <= ?5
             ORDER BY ingested_at_ms DESC
             LIMIT 1",
            params![
                input.bank,
                stream,
                mem_id,
                temporal_floor,
                input.ingested_at_ms
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("query temporal neighbor: {err}")))?
    } else {
        tx.query_row(
            "SELECT id FROM memories
             WHERE bank = ?1 AND id != ?2 AND valid_to_ms IS NULL
               AND ingested_at_ms >= ?3 AND ingested_at_ms <= ?4
             ORDER BY ingested_at_ms DESC
             LIMIT 1",
            params![input.bank, mem_id, temporal_floor, input.ingested_at_ms],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("query temporal neighbor: {err}")))?
    };

    if let Some(prev_id) = prev_temporal
        && insert_edge_tx(
            tx,
            mem_id,
            &prev_id,
            EdgeKind::Temporal,
            0.70,
            input.ingested_at_ms,
        )?
    {
        return Ok(Some(MemoryEdgeRecord {
            src_id: mem_id.to_owned(),
            dst_id: prev_id,
            edge_kind: EdgeKind::Temporal,
            weight: 0.70,
            created_at_ms: input.ingested_at_ms,
        }));
    }
    Ok(None)
}

fn weave_semantic_edges_tx(
    tx: &rusqlite::Transaction<'_>,
    mem_id: &str,
    ingested_at_ms: i64,
    semantic_neighbors: &[(String, f32)],
    woven_edges: &mut Vec<MemoryEdgeRecord>,
) -> Result<()> {
    for (neighbor_id, sim) in semantic_neighbors {
        if neighbor_id == mem_id {
            continue;
        }
        let exists: bool = tx
            .query_row(
                "SELECT 1 FROM memories WHERE id = ?1 AND valid_to_ms IS NULL",
                params![neighbor_id],
                |_| Ok(true),
            )
            .optional()
            .map_err(|err| MemoryError::Storage(format!("verify semantic neighbor: {err}")))?
            .unwrap_or(false);
        if exists
            && insert_edge_tx(
                tx,
                mem_id,
                neighbor_id,
                EdgeKind::Semantic,
                *sim,
                ingested_at_ms,
            )?
        {
            woven_edges.push(MemoryEdgeRecord {
                src_id: mem_id.to_owned(),
                dst_id: neighbor_id.clone(),
                edge_kind: EdgeKind::Semantic,
                weight: *sim,
                created_at_ms: ingested_at_ms,
            });
        }
    }
    Ok(())
}

fn insert_edge_tx(
    tx: &rusqlite::Transaction<'_>,
    src_id: &str,
    dst_id: &str,
    kind: EdgeKind,
    weight: f32,
    created_at_ms: i64,
) -> Result<bool> {
    let rows = tx
        .execute(
            "INSERT OR IGNORE INTO memory_edges(src_id, dst_id, edge_kind, weight, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                src_id,
                dst_id,
                kind.as_str(),
                f64::from(weight),
                created_at_ms
            ],
        )
        .map_err(|err| MemoryError::Storage(format!("insert memory_edge: {err}")))?;
    Ok(rows > 0)
}

fn configure_writer_connection(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = {DEFAULT_BUSY_TIMEOUT_MS};
         PRAGMA cache_size = {WRITER_CACHE_KB};
         PRAGMA temp_store = MEMORY;"
    ))
    .map_err(|err| MemoryError::Storage(format!("configure writer pragmas: {err}")))
}

fn configure_reader_connection(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "PRAGMA query_only = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = {DEFAULT_BUSY_TIMEOUT_MS};
         PRAGMA cache_size = {READER_CACHE_KB};
         PRAGMA temp_store = MEMORY;"
    ))
    .map_err(|err| MemoryError::Storage(format!("configure reader pragmas: {err}")))
}

fn hydrate_caches(conn: &Connection) -> Result<(VectorCache, GraphCache, BTreeSet<String>)> {
    let mut vcache = VectorCache::new();
    let mut gcache = GraphCache::new();
    hydrate_active_memories(conn, &mut vcache, &mut gcache)?;
    hydrate_entity_links(conn, &mut gcache)?;
    hydrate_active_edges(conn, &mut gcache)?;
    let known_banks = hydrate_known_banks(conn)?;
    Ok((vcache, gcache, known_banks))
}

fn hydrate_known_banks(conn: &Connection) -> Result<BTreeSet<String>> {
    let mut stmt = conn
        .prepare("SELECT DISTINCT bank FROM memories")
        .map_err(|err| MemoryError::Storage(format!("hydrate known banks prepare: {err}")))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| MemoryError::Storage(format!("hydrate known banks query: {err}")))?
        .collect::<std::result::Result<BTreeSet<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("hydrate known banks collect: {err}")))?;
    Ok(rows)
}

fn hydrate_active_memories(
    conn: &Connection,
    vcache: &mut VectorCache,
    gcache: &mut GraphCache,
) -> Result<()> {
    let mut stmt = conn
        .prepare("SELECT id, bank, embedding FROM memories WHERE valid_to_ms IS NULL")
        .map_err(|err| MemoryError::Storage(format!("hydrate memories prepare: {err}")))?;
    let mut rows = stmt
        .query([])
        .map_err(|err| MemoryError::Storage(format!("hydrate memories query: {err}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|err| MemoryError::Storage(format!("hydrate memories next: {err}")))?
    {
        let id: String = row
            .get(0)
            .map_err(|err| MemoryError::Storage(format!("hydrate memory id: {err}")))?;
        let bank: String = row
            .get(1)
            .map_err(|err| MemoryError::Storage(format!("hydrate memory bank: {err}")))?;
        let emb_blob: Option<Vec<u8>> = row
            .get(2)
            .map_err(|err| MemoryError::Storage(format!("hydrate memory embedding: {err}")))?;
        gcache.register_memory(id.clone(), bank.clone());
        if let Some(bytes) = emb_blob
            && let Some(vec) = decode_f32_le(&bytes)
        {
            vcache.upsert(id, bank, vec);
        }
    }
    Ok(())
}

fn hydrate_entity_links(conn: &Connection, gcache: &mut GraphCache) -> Result<()> {
    let mut aliases_by_entity: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT entity_id, raw_alias FROM entity_aliases")
            .map_err(|err| MemoryError::Storage(format!("hydrate aliases prepare: {err}")))?;
        let mut rows = stmt
            .query([])
            .map_err(|err| MemoryError::Storage(format!("hydrate aliases query: {err}")))?;
        while let Some(row) = rows
            .next()
            .map_err(|err| MemoryError::Storage(format!("hydrate aliases next: {err}")))?
        {
            let entity_id: String = row
                .get(0)
                .map_err(|err| MemoryError::Storage(format!("hydrate alias entity_id: {err}")))?;
            let raw_alias: String = row
                .get(1)
                .map_err(|err| MemoryError::Storage(format!("hydrate alias raw: {err}")))?;
            aliases_by_entity
                .entry(entity_id)
                .or_default()
                .push(raw_alias);
        }
    }

    let mut stmt = conn
        .prepare(
            "SELECT me.memory_id, me.entity_id
             FROM memory_entities me
             JOIN memories m ON m.id = me.memory_id
             WHERE m.valid_to_ms IS NULL",
        )
        .map_err(|err| MemoryError::Storage(format!("hydrate memory_entities prepare: {err}")))?;
    let mut rows = stmt
        .query([])
        .map_err(|err| MemoryError::Storage(format!("hydrate memory_entities query: {err}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|err| MemoryError::Storage(format!("hydrate memory_entities next: {err}")))?
    {
        let memory_id: String = row
            .get(0)
            .map_err(|err| MemoryError::Storage(format!("hydrate me memory_id: {err}")))?;
        let entity_id: String = row
            .get(1)
            .map_err(|err| MemoryError::Storage(format!("hydrate me entity_id: {err}")))?;
        let aliases = aliases_by_entity
            .get(&entity_id)
            .map_or(&[][..], Vec::as_slice);
        gcache.link_entity(&memory_id, &entity_id, aliases);
    }
    Ok(())
}

fn hydrate_active_edges(conn: &Connection, gcache: &mut GraphCache) -> Result<()> {
    let mut stmt = conn
        .prepare(
            "SELECT e.src_id, e.dst_id, e.edge_kind, e.weight
             FROM memory_edges e
             JOIN memories s ON s.id = e.src_id
             JOIN memories d ON d.id = e.dst_id
             WHERE s.valid_to_ms IS NULL AND d.valid_to_ms IS NULL AND e.edge_kind != 'supersedes'",
        )
        .map_err(|err| MemoryError::Storage(format!("hydrate edges prepare: {err}")))?;
    let mut rows = stmt
        .query([])
        .map_err(|err| MemoryError::Storage(format!("hydrate edges query: {err}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|err| MemoryError::Storage(format!("hydrate edges next: {err}")))?
    {
        let src_id: String = row
            .get(0)
            .map_err(|err| MemoryError::Storage(format!("hydrate edge src: {err}")))?;
        let dst_id: String = row
            .get(1)
            .map_err(|err| MemoryError::Storage(format!("hydrate edge dst: {err}")))?;
        let kind_str: String = row
            .get(2)
            .map_err(|err| MemoryError::Storage(format!("hydrate edge kind: {err}")))?;
        let weight: f64 = row
            .get(3)
            .map_err(|err| MemoryError::Storage(format!("hydrate edge weight: {err}")))?;
        if let Ok(edge_kind) = EdgeKind::parse(&kind_str) {
            #[allow(clippy::cast_possible_truncation)]
            gcache.add_edge(&src_id, &dst_id, edge_kind, weight as f32);
        }
    }
    Ok(())
}

pub(super) const MEMORY_SELECT_COLS: &str =
    "m.id, m.bank, m.kind, m.content, m.tags_json, m.origin, m.source_actor,
    m.confidence, m.access_count, m.last_accessed_ms, m.valid_from_ms, m.valid_to_ms,
    m.superseded_by, m.ingested_at_ms, m.episode_id, m.stream_key, m.start_event_id,
    m.end_event_id, (m.embedding IS NOT NULL)";

pub(super) fn decode_memory_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let kind_str: String = row.get(2)?;
    let tags_json: String = row.get(4)?;
    let origin_str: String = row.get(5)?;
    let confidence: f64 = row.get(7)?;
    let access_count: i64 = row.get(8)?;
    let start_event_id: Option<i64> = row.get(16)?;
    let end_event_id: Option<i64> = row.get(17)?;
    let has_emb: i64 = row.get(18)?;

    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let kind = MemoryKind::parse(&kind_str).unwrap_or(MemoryKind::World);
    let origin = MemoryOrigin::parse(&origin_str).unwrap_or(MemoryOrigin::Explicit);

    #[allow(clippy::cast_possible_truncation)]
    Ok(MemoryRecord {
        id: row.get(0)?,
        bank: row.get(1)?,
        kind,
        content: row.get(3)?,
        tags,
        origin,
        source_actor: row.get(6)?,
        confidence: confidence as f32,
        access_count: u64::try_from(access_count).unwrap_or(0),
        last_accessed_ms: row.get(9)?,
        valid_from_ms: row.get(10)?,
        valid_to_ms: row.get(11)?,
        superseded_by: row.get(12)?,
        ingested_at_ms: row.get(13)?,
        episode_id: row.get(14)?,
        stream_key: row.get(15)?,
        start_event_id: start_event_id.and_then(|v| u64::try_from(v).ok()),
        end_event_id: end_event_id.and_then(|v| u64::try_from(v).ok()),
        has_embedding: has_emb != 0,
    })
}

fn load_memory_by_id_tx(conn: &Connection, id: &str) -> Result<Option<MemoryRecord>> {
    let sql = format!("SELECT {MEMORY_SELECT_COLS} FROM memories m WHERE m.id = ?1");
    conn.query_row(&sql, params![id], decode_memory_row)
        .optional()
        .map_err(|err| MemoryError::Storage(format!("load memory '{id}': {err}")))
}

pub(super) fn load_memories_by_ids_sync(
    conn: &mut Connection,
    ids: &[String],
) -> Result<Vec<MemoryRecord>> {
    const CHUNK_SIZE: usize = 500;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut by_id: HashMap<String, MemoryRecord> = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(CHUNK_SIZE) {
        let placeholders = (1..=chunk.len())
            .map(|idx| format!("?{idx}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql =
            format!("SELECT {MEMORY_SELECT_COLS} FROM memories m WHERE m.id IN ({placeholders})");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| MemoryError::Storage(format!("prepare load_memories_by_ids: {err}")))?;
        let bound: Vec<rusqlite::types::Value> = chunk
            .iter()
            .map(|id| rusqlite::types::Value::Text(id.clone()))
            .collect();
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bound), decode_memory_row)
            .map_err(|err| MemoryError::Storage(format!("query load_memories_by_ids: {err}")))?;
        for row in rows {
            let rec = row.map_err(|err| {
                MemoryError::Storage(format!("decode load_memories_by_ids: {err}"))
            })?;
            by_id.insert(rec.id.clone(), rec);
        }
    }
    Ok(ids.iter().filter_map(|id| by_id.get(id).cloned()).collect())
}

pub(super) fn append_bank_pattern_sql(
    pattern: &str,
    clauses: &mut Vec<String>,
    bound: &mut Vec<rusqlite::types::Value>,
) {
    if let Some(expr) = bank_pattern_sql_expr(pattern, bound) {
        clauses.push(expr);
    }
}

fn bank_pattern_sql_expr(pattern: &str, bound: &mut Vec<rusqlite::types::Value>) -> Option<String> {
    if pattern == "*" {
        return None;
    }
    if let Some(prefix) = pattern.strip_suffix("/*") {
        let lo_idx = bound.len() + 1;
        bound.push(rusqlite::types::Value::Text(format!("{prefix}/")));
        let hi_idx = bound.len() + 1;
        bound.push(rusqlite::types::Value::Text(format!("{prefix}0")));
        return Some(format!("(m.bank > ?{lo_idx} AND m.bank < ?{hi_idx})"));
    }
    let idx = bound.len() + 1;
    bound.push(rusqlite::types::Value::Text(pattern.to_owned()));
    Some(format!("m.bank = ?{idx}"))
}

fn load_memory_detail(conn: &mut Connection, id: &str) -> Result<Option<MemoryDetail>> {
    let Some(memory) = load_memory_by_id_tx(conn, id)? else {
        return Ok(None);
    };
    let entities = load_detail_entities(conn, id)?;
    let edges = load_detail_edges(conn, id)?;
    let evidence = load_detail_evidence(conn, id)?;
    Ok(Some(MemoryDetail {
        memory,
        entities,
        edges,
        evidence,
    }))
}

fn load_detail_entities(conn: &Connection, memory_id: &str) -> Result<Vec<EntitySummary>> {
    let mut stmt = conn
        .prepare(
            "SELECT e.id, e.canonical_name, e.kind, e.mention_count
             FROM memory_entities me
             JOIN entities e ON e.id = me.entity_id
             WHERE me.memory_id = ?1
             ORDER BY e.canonical_name ASC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare detail entities: {err}")))?;
    let raw_ents = stmt
        .query_map(params![memory_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query detail entities: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect detail entities: {err}")))?;
    drop(stmt);

    let mut entities = Vec::with_capacity(raw_ents.len());
    let mut alias_stmt = conn
        .prepare("SELECT raw_alias FROM entity_aliases WHERE entity_id = ?1 ORDER BY raw_alias ASC")
        .map_err(|err| MemoryError::Storage(format!("prepare entity aliases: {err}")))?;
    for (ent_id, canonical_name, kind, mention_count) in raw_ents {
        let aliases = alias_stmt
            .query_map(params![ent_id], |r| r.get::<_, String>(0))
            .map_err(|err| MemoryError::Storage(format!("query entity aliases: {err}")))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|err| MemoryError::Storage(format!("collect entity aliases: {err}")))?;
        entities.push(EntitySummary {
            id: ent_id,
            canonical_name,
            kind,
            aliases,
            mention_count: u64::try_from(mention_count).unwrap_or(0),
        });
    }
    Ok(entities)
}

fn load_detail_edges(conn: &Connection, memory_id: &str) -> Result<Vec<MemoryEdgeRecord>> {
    let mut edges = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT src_id, dst_id, edge_kind, weight, created_at_ms
             FROM memory_edges
             WHERE src_id = ?1 OR dst_id = ?1
             ORDER BY created_at_ms DESC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare detail edges: {err}")))?;
    let mut rows = stmt
        .query(params![memory_id])
        .map_err(|err| MemoryError::Storage(format!("query detail edges: {err}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|err| MemoryError::Storage(format!("next detail edge: {err}")))?
    {
        let kind_str: String = row
            .get(2)
            .map_err(|err| MemoryError::Storage(format!("read edge kind: {err}")))?;
        let weight: f64 = row
            .get(3)
            .map_err(|err| MemoryError::Storage(format!("read edge weight: {err}")))?;
        if let Ok(edge_kind) = EdgeKind::parse(&kind_str) {
            #[allow(clippy::cast_possible_truncation)]
            edges.push(MemoryEdgeRecord {
                src_id: row
                    .get(0)
                    .map_err(|err| MemoryError::Storage(format!("read edge src: {err}")))?,
                dst_id: row
                    .get(1)
                    .map_err(|err| MemoryError::Storage(format!("read edge dst: {err}")))?,
                edge_kind,
                weight: weight as f32,
                created_at_ms: row
                    .get(4)
                    .map_err(|err| MemoryError::Storage(format!("read edge ts: {err}")))?,
            });
        }
    }
    Ok(edges)
}

fn load_detail_evidence(conn: &Connection, memory_id: &str) -> Result<Vec<EpisodeRecord>> {
    let mut evidence = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT e.id, e.stream_key, e.bot_id, e.channel_id, e.start_event_id, e.end_event_id,
                    e.started_at_ms, e.ended_at_ms, e.summary, e.tags_json, e.status
             FROM memory_evidence me
             JOIN episodes e ON e.id = me.episode_id
             WHERE me.memory_id = ?1
             ORDER BY e.ended_at_ms DESC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare detail evidence: {err}")))?;
    let mut rows = stmt
        .query(params![memory_id])
        .map_err(|err| MemoryError::Storage(format!("query detail evidence: {err}")))?;
    while let Some(row) = rows
        .next()
        .map_err(|err| MemoryError::Storage(format!("next detail evidence: {err}")))?
    {
        evidence.push(
            decode_episode_row(row)
                .map_err(|err| MemoryError::Storage(format!("decode evidence row: {err}")))?,
        );
    }
    Ok(evidence)
}

fn load_episode_by_id_sync(conn: &mut Connection, id: &str) -> Result<Option<EpisodeRecord>> {
    conn.query_row(
        "SELECT id, stream_key, bot_id, channel_id, start_event_id, end_event_id,
                started_at_ms, ended_at_ms, summary, tags_json, status
         FROM episodes WHERE id = ?1",
        params![id],
        decode_episode_row,
    )
    .optional()
    .map_err(|err| MemoryError::Storage(format!("load episode '{id}': {err}")))
}

pub(super) fn decode_episode_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EpisodeRecord> {
    let bot_raw: Option<String> = row.get(2)?;
    let chan_raw: Option<String> = row.get(3)?;
    let start_id: i64 = row.get(4)?;
    let end_id: i64 = row.get(5)?;
    let tags_json: String = row.get(9)?;
    Ok(EpisodeRecord {
        id: row.get(0)?,
        stream_key: row.get(1)?,
        bot_id: bot_raw.and_then(|s| BotId::new(s).ok()),
        channel_id: chan_raw.and_then(|s| SourceId::new(s).ok()),
        start_event_id: u64::try_from(start_id).unwrap_or(0),
        end_event_id: u64::try_from(end_id).unwrap_or(0),
        started_at_ms: row.get(6)?,
        ended_at_ms: row.get(7)?,
        summary: row.get(8)?,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        status: row.get(10)?,
    })
}

fn list_memories_sync(
    conn: &mut Connection,
    req: &MemoryListRequest,
) -> Result<MemoryListResponse> {
    let limit = req.limit.unwrap_or(50).clamp(1, 200);
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS}
         FROM memories m
         WHERE (?1 = 1 OR m.valid_to_ms IS NULL)
           AND (?2 IS NULL OR m.kind = ?2)
         ORDER BY m.ingested_at_ms DESC, m.id DESC"
    );
    let include_hist: i64 = i64::from(req.include_historical);
    let kind_filter = req.kind.map(MemoryKind::as_str);

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare list_memories: {err}")))?;
    let all_rows = stmt
        .query_map(params![include_hist, kind_filter], decode_memory_row)
        .map_err(|err| MemoryError::Storage(format!("query list_memories: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect list_memories: {err}")))?;

    let filtered: Vec<MemoryRecord> = all_rows
        .into_iter()
        .filter(|rec| {
            if let Some(ref bank_pat) = req.bank
                && !bank_pattern_matches(bank_pat, &rec.bank)
            {
                return false;
            }
            if let Some(ref wanted_tag) = req.tag
                && !rec
                    .tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(wanted_tag.trim()))
            {
                return false;
            }
            true
        })
        .collect();

    let total = u64::try_from(filtered.len()).unwrap_or(u64::MAX);
    let has_more = filtered.len() > req.offset.saturating_add(limit);
    let memories = filtered.into_iter().skip(req.offset).take(limit).collect();

    Ok(MemoryListResponse {
        memories,
        has_more,
        total,
    })
}

fn list_banks_sync(conn: &mut Connection) -> Result<Vec<BankSummary>> {
    let mut stmt = conn
        .prepare(
            "SELECT bank,
                    SUM(CASE WHEN valid_to_ms IS NULL THEN 1 ELSE 0 END) AS active_count,
                    SUM(CASE WHEN valid_to_ms IS NOT NULL THEN 1 ELSE 0 END) AS historical_count,
                    MAX(ingested_at_ms) AS latest_ingested_ms
             FROM memories
             GROUP BY bank
             ORDER BY bank ASC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare list_banks: {err}")))?;
    let rows = stmt
        .query_map([], |r| {
            let active: i64 = r.get(1)?;
            let historical: i64 = r.get(2)?;
            Ok(BankSummary {
                bank: r.get(0)?,
                active_count: u64::try_from(active).unwrap_or(0),
                historical_count: u64::try_from(historical).unwrap_or(0),
                latest_ingested_ms: r.get(3)?,
            })
        })
        .map_err(|err| MemoryError::Storage(format!("query list_banks: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect list_banks: {err}")))?;
    Ok(rows)
}

fn bm25_search_sync(
    conn: &mut Connection,
    fts_match_query: &str,
    opts: &CandidateQueryOpts,
) -> Result<Vec<Bm25Hit>> {
    if opts.allowed_bank_patterns.is_empty() {
        return Ok(Vec::new());
    }
    let mut bound: Vec<rusqlite::types::Value> = Vec::new();
    bound.push(rusqlite::types::Value::Text(fts_match_query.to_owned()));
    let mut clauses: Vec<String> = vec!["memories_fts MATCH ?1".to_owned()];

    if !opts.include_historical {
        clauses.push("m.valid_to_ms IS NULL".to_owned());
    }
    if !opts.allowed_bank_patterns.iter().any(|p| p == "*") {
        let mut allowed_exprs = Vec::with_capacity(opts.allowed_bank_patterns.len());
        for pat in &opts.allowed_bank_patterns {
            if let Some(expr) = bank_pattern_sql_expr(pat, &mut bound) {
                allowed_exprs.push(expr);
            }
        }
        if !allowed_exprs.is_empty() {
            clauses.push(format!("({})", allowed_exprs.join(" OR ")));
        }
    }
    if let Some(ref requested) = opts.requested_bank_pattern {
        append_bank_pattern_sql(requested, &mut clauses, &mut bound);
    }
    if let Some(kind) = opts.kind {
        let idx = bound.len() + 1;
        bound.push(rusqlite::types::Value::Text(kind.as_str().to_owned()));
        clauses.push(format!("m.kind = ?{idx}"));
    }
    if let Some(since) = opts.since_ms {
        let idx = bound.len() + 1;
        bound.push(rusqlite::types::Value::Integer(since));
        clauses.push(format!(
            "COALESCE(m.valid_from_ms, m.ingested_at_ms) >= ?{idx}"
        ));
    }
    if let Some(until) = opts.until_ms {
        let idx = bound.len() + 1;
        bound.push(rusqlite::types::Value::Integer(until));
        clauses.push(format!(
            "COALESCE(m.valid_from_ms, m.ingested_at_ms) <= ?{idx}"
        ));
    }

    let fetch_cap = if opts.tags.is_empty() {
        opts.limit
    } else {
        opts.limit.saturating_mul(32).max(1_024)
    };
    let limit_idx = bound.len() + 1;
    bound.push(rusqlite::types::Value::Integer(
        i64::try_from(fetch_cap).unwrap_or(i64::MAX),
    ));

    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS}, bm25(memories_fts) AS raw_bm25
         FROM memories_fts
         JOIN memories m ON m.id = memories_fts.memory_id
         WHERE {}
         ORDER BY raw_bm25 ASC
         LIMIT ?{limit_idx}",
        clauses.join(" AND ")
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare bm25_search: {err}")))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(bound))
        .map_err(|err| MemoryError::Storage(format!("execute bm25_search: {err}")))?;

    let mut hits = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| MemoryError::Storage(format!("next bm25 row: {err}")))?
    {
        let rec = decode_memory_row(row)
            .map_err(|err| MemoryError::Storage(format!("decode bm25 row: {err}")))?;
        let raw_bm25: f64 = row
            .get(19)
            .map_err(|err| MemoryError::Storage(format!("read bm25 score: {err}")))?;
        if !opts.allows_bank(&rec.bank) || !record_matches_meta_filters(&rec, opts) {
            continue;
        }
        // SQLite FTS5 bm25() returns negative scores where more negative = stronger match.
        #[allow(clippy::cast_possible_truncation)]
        let positive_score = (-raw_bm25).max(0.0) as f32;
        hits.push(Bm25Hit {
            memory_id: rec.id,
            score: positive_score,
        });
        if hits.len() >= opts.limit {
            break;
        }
    }
    Ok(hits)
}

fn load_bot_acl_sync(conn: &Connection, bot_id: &BotId) -> Result<Vec<BankAclRule>> {
    let mut stmt = conn
        .prepare(
            "SELECT bank_pattern, permission, source, updated_at_ms
             FROM bot_bank_acl
             WHERE bot_id = ?1
             ORDER BY bank_pattern ASC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare load_bot_acl: {err}")))?;
    let rows = stmt
        .query_map(params![bot_id.as_str()], |r| {
            let pattern: String = r.get(0)?;
            let perm_str: String = r.get(1)?;
            let source: String = r.get(2)?;
            let updated_at_ms: i64 = r.get(3)?;
            Ok((pattern, perm_str, source, updated_at_ms))
        })
        .map_err(|err| MemoryError::Storage(format!("query load_bot_acl: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect load_bot_acl: {err}")))?;

    let mut rules = Vec::with_capacity(rows.len());
    for (bank_pattern, perm_str, source, updated_at_ms) in rows {
        if let Ok(permission) = BankPermission::parse(&perm_str) {
            rules.push(BankAclRule {
                bot_id: bot_id.clone(),
                bank_pattern,
                permission,
                source,
                updated_at_ms,
            });
        }
    }
    Ok(rules)
}

fn record_matches_meta_filters(rec: &MemoryRecord, opts: &CandidateQueryOpts) -> bool {
    if !opts.include_historical && rec.valid_to_ms.is_some() {
        return false;
    }
    if let Some(kind) = opts.kind
        && rec.kind != kind
    {
        return false;
    }
    if !opts.tags.is_empty() {
        let any_tag = opts.tags.iter().any(|wanted| {
            rec.tags
                .iter()
                .any(|actual| actual.eq_ignore_ascii_case(wanted.trim()))
        });
        if !any_tag {
            return false;
        }
    }
    let anchor_ts = rec.valid_from_ms.unwrap_or(rec.ingested_at_ms);
    if let Some(since) = opts.since_ms
        && anchor_ts < since
    {
        return false;
    }
    if let Some(until) = opts.until_ms
        && anchor_ts > until
    {
        return false;
    }
    true
}

fn query_count(conn: &Connection, sql: &str) -> Result<u64> {
    let val: i64 = conn
        .query_row(sql, [], |r| r.get(0))
        .map_err(|err| MemoryError::Storage(format!("query count '{sql}': {err}")))?;
    Ok(u64::try_from(val).unwrap_or(0))
}

fn generate_prefixed_id(prefix: &str) -> String {
    let mut rng = rand::rng();
    let bytes: [u8; 8] = rng.random();
    let mut out = String::with_capacity(prefix.len() + 1 + 16);
    out.push_str(prefix);
    out.push('_');
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn normalize_optional_vec(mut vec: Vec<f32>) -> Option<Vec<f32>> {
    if l2_normalize(&mut vec) {
        Some(vec)
    } else {
        None
    }
}

fn deduplicate_strings(raw: &[String]) -> Vec<String> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if let std::collections::btree_map::Entry::Vacant(slot) = seen.entry(key) {
            slot.insert(trimmed.to_owned());
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn map_writer_err(err: tokio_rusqlite::Error<MemoryError>) -> MemoryError {
    match err {
        tokio_rusqlite::Error::Error(mem_err) => mem_err,
        tokio_rusqlite::Error::ConnectionClosed => {
            MemoryError::Storage("sqlite writer connection closed".to_owned())
        }
        tokio_rusqlite::Error::Close((_, inner)) => {
            MemoryError::Storage(format!("sqlite writer close error: {inner}"))
        }
        other => MemoryError::Storage(format!("sqlite error: {other}")),
    }
}

fn mark_matching_mental_models_dirty_tx(tx: &rusqlite::Transaction<'_>, bank: &str) -> Result<()> {
    let mut stmt = tx
        .prepare("SELECT slug, bank_pattern FROM mental_models")
        .map_err(|err| MemoryError::Storage(format!("prepare dirty mental models scan: {err}")))?;
    let candidates: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|err| MemoryError::Storage(format!("query dirty mental models scan: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect dirty mental models scan: {err}")))?;
    drop(stmt);

    for (slug, pattern) in candidates {
        if bank_pattern_matches(&pattern, bank) {
            tx.execute(
                "UPDATE mental_models SET dirty = 1, revision = revision + 1 WHERE slug = ?1",
                params![slug],
            )
            .map_err(|err| {
                MemoryError::Storage(format!("mark mental_model '{slug}' dirty: {err}"))
            })?;
        }
    }
    Ok(())
}

fn decode_stream_cursor_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StreamCursor> {
    let last_event_id: i64 = row.get(1)?;
    Ok(StreamCursor {
        stream_key: row.get(0)?,
        last_event_id: u64::try_from(last_event_id).unwrap_or(0),
        last_processed_ms: row.get(2)?,
    })
}

fn find_relevant_entities_sync(
    conn: &mut Connection,
    matched_ids: &BTreeSet<String>,
    limit: usize,
) -> Result<Vec<EntitySummary>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, canonical_name, kind, mention_count
             FROM entities
             ORDER BY mention_count DESC, last_seen_ms DESC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare find_relevant_entities: {err}")))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query find_relevant_entities: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect find_relevant_entities: {err}")))?;
    drop(stmt);

    let mut ranked: Vec<(bool, u64, String, String, String)> = Vec::with_capacity(rows.len());
    for (id, canonical_name, kind, mention_count_raw) in rows {
        let mention_count = u64::try_from(mention_count_raw).unwrap_or(0);
        let alias_hit = matched_ids.contains(&id);
        ranked.push((alias_hit, mention_count, id, canonical_name, kind));
    }

    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.3.cmp(&b.3))
    });
    ranked.truncate(limit);

    let mut alias_stmt = conn
        .prepare("SELECT raw_alias FROM entity_aliases WHERE entity_id = ?1 ORDER BY raw_alias ASC")
        .map_err(|err| MemoryError::Storage(format!("prepare relevant entity aliases: {err}")))?;
    let mut out = Vec::with_capacity(ranked.len());
    for (_, mention_count, id, canonical_name, kind) in ranked {
        let aliases = alias_stmt
            .query_map(params![id], |r| r.get::<_, String>(0))
            .map_err(|err| MemoryError::Storage(format!("query relevant entity aliases: {err}")))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|err| {
                MemoryError::Storage(format!("collect relevant entity aliases: {err}"))
            })?;
        out.push(EntitySummary {
            id,
            canonical_name,
            kind,
            aliases,
            mention_count,
        });
    }
    Ok(out)
}

fn db_file_size_bytes(db_path: &Path) -> u64 {
    let mut total = fs::metadata(db_path).map_or(0, |m| m.len());
    let base = db_path.as_os_str();
    for suffix in ["-wal", "-shm"] {
        let mut side = std::ffi::OsString::from(base);
        side.push(suffix);
        total = total.saturating_add(fs::metadata(Path::new(&side)).map_or(0, |m| m.len()));
    }
    total
}

pub(super) fn looks_like_state_change(content: &str) -> bool {
    const MARKERS: &[&str] = &[
        "switched",
        "no longer",
        "stopped",
        "instead of",
        "changed from",
        "changed to",
        "quit ",
        "replaced",
        "supersedes",
        "used to",
        "不再",
        "换成",
        "改为",
        "改用",
        "放弃",
    ];
    let lower = content.to_ascii_lowercase();
    MARKERS.iter().any(|m| lower.contains(m))
}
