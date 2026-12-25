// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pluggable storage and retrieval backend seam ([`MemoryBackend`]) with built-in SWMR WAL
//! SQLite implementation ([`SqliteBackend`]).

pub mod cache;
pub mod graph;
pub mod migrations;
pub mod sqlite;
mod sqlite_cold;
mod sqlite_viz;
pub mod tokenize;

use async_trait::async_trait;
use proto::BotId;
use proto::runtime::StaticSlot;
use serde::{Deserialize, Serialize};

use crate::contract::{
    BankAclRule, BankSummary, EdgeKind, EntitySummary, EpisodeRecord, MemoryAclSetRequest,
    MemoryDetail, MemoryEntityListRequest, MemoryEntityListResponse, MemoryEpisodeListRequest,
    MemoryEpisodeListResponse, MemoryGraphRequest, MemoryGraphResponse, MemoryKind,
    MemoryListRequest, MemoryListResponse, MemoryModelSetRequest, MemoryOrigin, MemoryRecord,
    MentalModelRecord, Result,
};
use crate::embed::EmbeddingCalibration;

pub use sqlite::SqliteBackend;

/// Minimum active memory count before ubiquitous super-hub entity pruning activates.
pub(crate) const HUB_ENTITY_MIN_ACTIVE_MEMORIES: usize = 20;
/// An entity linked to strictly more than `1 / 4` (`25%`) of active memories is a hub stop-entity.
pub(crate) const HUB_ENTITY_MAX_ACTIVE_SHARE_DENOMINATOR: usize = 4;

/// Returns `true` when an entity appears on too large a fraction of active memories (`> 25%`,
/// once at least `20` active memories exist) to be informative for co-occurrence edge weaving,
/// direct entity graph seeding, or conflict candidate retrieval.
#[inline]
#[must_use]
pub(crate) const fn is_hub_entity(
    entity_active_count: usize,
    total_active_memories: usize,
) -> bool {
    total_active_memories >= HUB_ENTITY_MIN_ACTIVE_MEMORIES
        && entity_active_count.saturating_mul(HUB_ENTITY_MAX_ACTIVE_SHARE_DENOMINATOR)
            > total_active_memories
}

/// Storage health check result backing `memory.test_config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendHealth {
    /// Backend name (`"sqlite"`).
    pub backend: String,
    /// Active schema version (`PRAGMA user_version`).
    pub schema_version: u32,
    /// Number of currently active (`valid_to_ms IS NULL`) memories.
    pub active_memories: u64,
}

/// Live storage and cache metrics backing `memory.status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendStats {
    /// Backend name (`"sqlite"`).
    pub backend: String,
    /// On-disk database file size in bytes.
    pub db_bytes: u64,
    /// Active schema version (`PRAGMA user_version`).
    pub schema_version: u32,
    /// Count of active memories.
    pub active_memories: u64,
    /// Count of historical (superseded or forgotten) memories.
    pub historical_memories: u64,
    /// Count of canonical entities.
    pub entities: u64,
    /// Count of graph edges.
    pub edges: u64,
    /// Count of distinct banks.
    pub banks: u64,
    /// Count of tape-anchored L2 episodes.
    pub episodes: u64,
    /// Count of tracked stream ingestion cursors.
    pub cursors_tracked: u64,
    /// Count of standing compiled mental models in `mental_models`.
    pub mental_models: u64,
    /// Count of mental models currently marked `dirty`.
    pub mental_models_dirty: u64,
    /// Timestamp of the last completed Cold Path `Dreamer` run in Unix epoch ms, if any.
    pub last_dream_ms: Option<i64>,
    /// Count of active memories with embeddings loaded in [`cache::VectorCache`].
    pub embeddings_ready: u64,
    /// Count of active memories missing embeddings.
    pub embeddings_pending: u64,
}

/// Structured write request accepted by [`MemoryBackend::remember`].
#[derive(Debug, Clone)]
pub struct WriteMemoryInput {
    /// Target validated hierarchical bank path.
    pub bank: String,
    /// Epistemic kind (`world`, `experience`, `observation`).
    pub kind: MemoryKind,
    /// Self-contained narrative content.
    pub content: String,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// Entity display names to link in `entities`, `entity_aliases`, and `memory_edges`.
    pub entities: Vec<String>,
    /// Provenance (`explicit` or `extracted`).
    pub origin: MemoryOrigin,
    /// Originating actor tag (`"foreground"`, `"bot:<id>"`, `"control:<id>"`).
    pub source_actor: String,
    /// Confidence in `(0.0, 1.0]`.
    pub confidence: f32,
    /// Optional start of validity interval in Unix epoch ms.
    pub valid_from_ms: Option<i64>,
    /// Authoritative ingestion timestamp in Unix epoch ms.
    pub ingested_at_ms: i64,
    /// Optional L2 episode ID.
    pub episode_id: Option<String>,
    /// Optional lossless kernel stream key (`"foreground"` or `"bot:<id>"`).
    pub stream_key: Option<String>,
    /// Optional inclusive start `Event::id`.
    pub start_event_id: Option<u64>,
    /// Optional inclusive end `Event::id`.
    pub end_event_id: Option<u64>,
    /// Optional pre-computed dense embedding vector.
    pub embedding: Option<Vec<f32>>,
    /// Model calibration used for write-time near-dup reinforcement and semantic edge weaving.
    pub calibration: EmbeddingCalibration,
}

/// Outcome returned by [`MemoryBackend::remember`].
#[derive(Debug, Clone)]
pub struct WriteMemoryOutcome {
    /// Created or reinforced memory record.
    pub memory: MemoryRecord,
    /// `true` when newly inserted, `false` when write-time dedup reinforced an existing record.
    pub created: bool,
    /// Number of graph edges woven during this write.
    pub edges_created: usize,
}

/// Soft-invalidation request accepted by [`MemoryBackend::forget`].
#[derive(Debug, Clone)]
pub struct ForgetMemoryInput {
    /// Target memory ID.
    pub memory_id: String,
    /// Bi-temporal invalidation timestamp (`valid_to_ms`).
    pub now_ms: i64,
    /// Optional newer superseding memory ID.
    pub superseded_by: Option<String>,
}

/// Outcome returned by [`MemoryBackend::forget`].
#[derive(Debug, Clone)]
pub struct ForgetMemoryOutcome {
    /// Invalidated memory ID.
    pub memory_id: String,
    /// Bank owning the memory.
    pub bank: String,
    /// Effective `valid_to_ms` timestamp.
    pub valid_to_ms: i64,
    /// `true` when transitioned from active to historical, `false` if already historical.
    pub invalidated: bool,
}

/// Candidate filtering options shared across BM25, Vector, and Graph retrieval arms.
#[derive(Debug, Clone)]
pub struct CandidateQueryOpts {
    /// Allowed bank patterns (`"*"`, exact path, or `"<prefix>/*"`). Empty matches nothing.
    pub allowed_bank_patterns: Vec<String>,
    /// Optional additional bank pattern narrowing requested by the caller/hook.
    pub requested_bank_pattern: Option<String>,
    /// Optional epistemic kind filter.
    pub kind: Option<MemoryKind>,
    /// Optional tag filters (empty = any).
    pub tags: Vec<String>,
    /// Optional inclusive lower temporal bound in Unix epoch ms.
    pub since_ms: Option<i64>,
    /// Optional inclusive upper temporal bound in Unix epoch ms.
    pub until_ms: Option<i64>,
    /// Include historical (`valid_to_ms IS NOT NULL`) records when `true`.
    pub include_historical: bool,
    /// Maximum candidates to return from a single retrieval arm.
    pub limit: usize,
}

impl CandidateQueryOpts {
    /// Evaluates whether `bank` is permitted by both `allowed_bank_patterns` and optional
    /// `requested_bank_pattern`.
    #[must_use]
    pub fn allows_bank(&self, bank: &str) -> bool {
        let acl_ok = self
            .allowed_bank_patterns
            .iter()
            .any(|pat| crate::bank::bank_pattern_matches(pat, bank));
        if !acl_ok {
            return false;
        }
        match self.requested_bank_pattern.as_deref() {
            Some(req) => crate::bank::bank_pattern_matches(req, bank),
            None => true,
        }
    }
}

/// Lexical retrieval hit returned by [`MemoryBackend::bm25_search`].
#[derive(Debug, Clone)]
pub struct Bm25Hit {
    /// Matched memory ID.
    pub memory_id: String,
    /// Positive normalized BM25 relevance score (`-raw_sqlite_bm25`).
    pub score: f32,
}

/// Graph retrieval hit returned by [`MemoryBackend::graph_search`].
#[derive(Debug, Clone)]
pub struct GraphHit {
    /// Reached active memory ID.
    pub memory_id: String,
    /// Spreading activation score.
    pub activation: f32,
    /// `true` when at least one entity alias matched in the query directly seeded activation.
    pub entity_matched: bool,
    /// `true` when activation propagated across at least one graph edge (not isolated seed weight).
    pub propagated: bool,
}

/// Active memory record currently missing a dense embedding vector (returned by
/// [`MemoryBackend::list_unembedded_memories`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnembeddedMemory {
    /// Target memory ID.
    pub id: String,
    /// Owning hierarchical bank path.
    pub bank: String,
    /// Self-contained narrative content to embed.
    pub content: String,
    /// Original ingestion timestamp in Unix epoch ms.
    pub ingested_at_ms: i64,
}

/// One computed dense embedding scheduled for batch persistence via
/// [`MemoryBackend::store_memory_embeddings`].
#[derive(Debug, Clone)]
pub struct EmbeddingBackfillItem {
    /// Target memory ID.
    pub memory_id: String,
    /// Owning hierarchical bank path (used for same-bank `semantic` edge weaving).
    pub bank: String,
    /// Computed dense embedding vector (normalized before persistence).
    pub embedding: Vec<f32>,
    /// Timestamp recorded on newly woven `EdgeKind::Semantic` edges.
    pub now_ms: i64,
}

/// Summary returned by [`MemoryBackend::store_memory_embeddings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddingBackfillReport {
    /// Number of active memories whose embedding BLOB and `VectorCache` entry were updated.
    pub embeddings_stored: usize,
    /// Number of new same-bank `EdgeKind::Semantic` edges woven during this batch.
    pub semantic_edges_created: usize,
}

/// Durable per-timeline ingestion watermark persisted in `stream_cursors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamCursor {
    /// Kernel stream key (`"foreground"` or `"bot:<id>"`).
    pub stream_key: String,
    /// Highest committed `Event::id` already processed on `stream_key`.
    pub last_event_id: u64,
    /// Wall-clock Unix epoch ms when this cursor was last updated.
    pub last_processed_ms: i64,
}

/// Maximum active memories included in a single [`ObservationCluster`] synthesis pass.
pub const MAX_ITEMS_PER_CLUSTER: usize = 20;

/// Cluster of un-consolidated active memories sharing a bank and entity or tag, ready for
/// Cold Path `Dreamer` synthesis into a concise `kind = observation` memory.
#[derive(Debug, Clone)]
pub struct ObservationCluster {
    /// Owning hierarchical bank path.
    pub bank: String,
    /// Grouping dimension (`"entity"` or `"tag"`).
    pub cluster_kind: String,
    /// Canonical entity display name or lowercase tag grouping the cluster.
    pub cluster_key: String,
    /// Active non-`Observation` memories belonging to this cluster.
    pub memories: Vec<MemoryRecord>,
}

/// Outcome of [`MemoryBackend::upsert_mental_model`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertMentalModelOutcome {
    /// Resulting persisted standing mental model.
    pub model: MentalModelRecord,
    /// `true` when newly inserted, `false` when an existing slug was updated.
    pub created: bool,
    /// Aggregate reserved `max_bytes` across all standing mental models after commit.
    pub reserved_slot_bytes: usize,
}

/// Standing mental model snapshot paired with its monotonic SQLite concurrency `revision`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedMentalModel {
    /// Authoritative persisted mental model record.
    pub model: MentalModelRecord,
    /// Monotonic revision incremented on every matching `remember`/`forget`, config update, or commit.
    pub revision: u64,
}

/// Kernel `StaticSlot` projection action derived atomically from a `mental_models` transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MentalModelSlotAction {
    /// No kernel `StaticSlot` update needed.
    None,
    /// Remove any mounted kernel `StaticSlot` for this slug.
    Delete,
    /// Upsert the mounted kernel `StaticSlot` with the projected content and exposure.
    Put(StaticSlot),
}

/// Outcome of an atomic [`MemoryBackend::set_mental_model`] transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetMentalModelOutcome {
    /// Resulting persisted standing mental model.
    pub model: MentalModelRecord,
    /// Monotonic revision committed by this transition.
    pub revision: u64,
    /// `true` when newly inserted, `false` when an existing slug was updated.
    pub created: bool,
    /// Aggregate reserved `max_bytes` across all standing mental models after commit.
    pub reserved_slot_bytes: usize,
    /// Kernel `StaticSlot` projection action to execute after SQLite commit.
    pub slot_action: MentalModelSlotAction,
}

/// Result of a conditional Dreamer mental-model compilation commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitMentalModelOutcome {
    /// Committed cleanly and advanced `revision` to `new_revision`.
    Committed {
        /// Monotonic revision stored after the conditional commit.
        new_revision: u64,
    },
    /// Skipped because a concurrent `remember`, `forget`, `model.set`, or `model.delete`
    /// modified or deleted the row before commit.
    Stale,
}

/// Async storage and indexing abstraction isolating `extensions/memory` from concrete persistence
/// backends (built-in [`SqliteBackend`] by default; optional external sidecars pluggable later).
#[async_trait]
pub trait MemoryBackend: Send + Sync {
    /// Verifies storage health and returns active schema metadata.
    async fn health_check(&self) -> Result<BackendHealth>;

    /// Collects live storage and cache counters for `memory.status`.
    async fn stats(&self) -> Result<BackendStats>;

    /// Writes a new memory or reinforces a same-bank exact/near-duplicate, weaving graph edges
    /// and updating `VectorCache` + `GraphCache` atomically.
    async fn remember(&self, input: WriteMemoryInput) -> Result<WriteMemoryOutcome>;

    /// Soft-invalidates a memory (`valid_to_ms = now_ms`) and evicts it from active caches.
    async fn forget(&self, input: ForgetMemoryInput) -> Result<ForgetMemoryOutcome>;

    /// Loads one memory along with its linked entities, edges, and supporting episodes.
    async fn get_memory(&self, memory_id: &str) -> Result<Option<MemoryDetail>>;

    /// Loads a batch of memory records by ID.
    async fn load_memories_by_ids(&self, ids: &[String]) -> Result<Vec<MemoryRecord>>;

    /// Lists memories matching optional bank, kind, tag, and history filters.
    async fn list_memories(&self, req: &MemoryListRequest) -> Result<MemoryListResponse>;

    /// Enumerates all distinct banks with active and historical counts.
    async fn list_banks(&self) -> Result<Vec<BankSummary>>;

    /// Returns distinct known bank paths (served from RAM cache in `SqliteBackend`; default
    /// delegates to [`Self::list_banks`]).
    async fn list_bank_names(&self) -> Result<Vec<String>> {
        Ok(self
            .list_banks()
            .await?
            .into_iter()
            .map(|summary| summary.bank)
            .collect())
    }

    /// Executes `FTS5` BM25 lexical search over CJK-bigram + Latin tokens.
    async fn bm25_search(
        &self,
        fts_match_query: &str,
        opts: &CandidateQueryOpts,
    ) -> Result<Vec<Bm25Hit>>;

    /// Executes pre-gated pure safe-Rust dense cosine similarity search over active vectors.
    async fn vector_search(
        &self,
        query_vec: &[f32],
        opts: &CandidateQueryOpts,
        min_sim: f32,
    ) -> Result<Vec<(String, f32)>>;

    /// Executes dual-seeded, hub-damped spreading activation strictly within allowed banks.
    async fn graph_search(
        &self,
        query_text: &str,
        seed_memories: &[(String, f32)],
        opts: &CandidateQueryOpts,
    ) -> Result<Vec<GraphHit>>;

    /// Returns `true` when `query_text` matches any known entity alias in `GraphCache`.
    async fn matches_any_entity(&self, query_text: &str) -> bool;

    /// Increments `access_count` and sets `last_accessed_ms` for recalled memory IDs.
    async fn touch_accessed(&self, memory_ids: &[String], now_ms: i64) -> Result<()>;

    /// Reads all explicit `bot_bank_acl` grants for `bot_id`.
    async fn get_bot_acl(&self, bot_id: &BotId) -> Result<Vec<BankAclRule>>;

    /// Atomically applies grants/revocations to `bot_bank_acl` and returns the resulting rules.
    async fn set_bot_acl(
        &self,
        req: &MemoryAclSetRequest,
        default_source: &str,
        now_ms: i64,
    ) -> Result<Vec<BankAclRule>>;

    /// Persists an idempotent L2 episode pointer anchored to kernel `EventStore`, returning the
    /// authoritative canonical [`EpisodeRecord`] (preserving the original row ID on conflict).
    async fn upsert_episode(&self, episode: &EpisodeRecord) -> Result<EpisodeRecord>;

    /// Loads one L2 episode by ID (used by `memory__drill_down`).
    async fn get_episode(&self, episode_id: &str) -> Result<Option<EpisodeRecord>>;

    /// Reads the durable Warm Path ingestion cursor for `stream_key`, if any.
    async fn get_stream_cursor(&self, stream_key: &str) -> Result<Option<StreamCursor>>;

    /// Upserts a durable Warm Path ingestion cursor (`stream_cursors`).
    async fn upsert_stream_cursor(&self, cursor: &StreamCursor) -> Result<()>;

    /// Lists all tracked stream ingestion cursors ordered by `stream_key`.
    async fn list_stream_cursors(&self) -> Result<Vec<StreamCursor>>;

    /// Pre-blocks up to `limit` transcript-relevant existing canonical entities via alias matching
    /// and high-mention fallback for extraction prompt grounding.
    async fn find_relevant_entities(
        &self,
        transcript: &str,
        limit: usize,
    ) -> Result<Vec<EntitySummary>>;

    /// Persists a directed graph edge between two active memories and updates `GraphCache`
    /// atomically. Returns `true` when newly inserted, `false` if already present or inactive.
    async fn add_memory_edge(
        &self,
        src_id: &str,
        dst_id: &str,
        edge_kind: EdgeKind,
        weight: f32,
        created_at_ms: i64,
    ) -> Result<bool>;

    /// Reads one key-value metadata entry from `memory_meta`.
    async fn get_meta(&self, key: &str) -> Result<Option<String>>;

    /// Upserts one key-value metadata entry into `memory_meta`.
    async fn set_meta(&self, key: &str, value: &str) -> Result<()>;

    /// Ensures `memory_meta(embedding_model, embedding_dim)` matches `(model_id, dim)`.
    ///
    /// When an incompatible vector space is detected, clears all stored `memories.embedding` BLOBs,
    /// drops stale `EdgeKind::Semantic` edges, clears `VectorCache`, and returns the count of
    /// invalidated memory rows now queued for background re-embedding.
    async fn reconcile_embedding_space(&self, model_id: &str, dim: usize) -> Result<u64>;

    /// Lists up to `limit` active memories (`valid_to_ms IS NULL`) currently missing embeddings,
    /// ordered most-recent first for responsive background backfill.
    async fn list_unembedded_memories(&self, limit: usize) -> Result<Vec<UnembeddedMemory>>;

    /// Persists a batch of normalized embeddings transactionally for still-active memories,
    /// updates `VectorCache`, and weaves Top-3 same-bank `EdgeKind::Semantic` edges into SQLite
    /// and `GraphCache`.
    async fn store_memory_embeddings(
        &self,
        items: Vec<EmbeddingBackfillItem>,
        calibration: EmbeddingCalibration,
    ) -> Result<EmbeddingBackfillReport>;

    /// Lists all standing mental models ordered lexicographically by `slug`.
    async fn list_mental_models(&self) -> Result<Vec<MentalModelRecord>>;

    /// Lists all standing mental models paired with their monotonic SQLite `revision`.
    async fn list_mental_models_with_revision(&self) -> Result<Vec<VersionedMentalModel>>;

    /// Loads one standing mental model by exact relative `slug`.
    async fn get_mental_model(&self, slug: &str) -> Result<Option<MentalModelRecord>>;

    /// Loads one standing mental model paired with its monotonic SQLite `revision`.
    async fn get_mental_model_with_revision(
        &self,
        slug: &str,
    ) -> Result<Option<VersionedMentalModel>>;

    /// Updates an existing [`MentalModelRecord`] (compiled Markdown, SHA-256, `source_ids`,
    /// `dirty`) without resurrecting deleted rows.
    async fn save_mental_model(&self, model: &MentalModelRecord) -> Result<()>;

    /// Conditionally commits compiled Dreamer output strictly when `revision` and the model
    /// definition (`bank_pattern`, `exposure`, `query_prompt`, `max_bytes`) still match the
    /// pre-generation snapshot, preventing stale or forgotten memories from publishing or clearing
    /// `dirty`.
    async fn commit_mental_model_compilation(
        &self,
        model: &MentalModelRecord,
        expected_revision: u64,
    ) -> Result<CommitMentalModelOutcome>;

    /// Conditionally clears `dirty = 0` strictly when `revision == expected_revision`.
    async fn clear_mental_model_dirty_if_revision(
        &self,
        slug: &str,
        expected_revision: u64,
    ) -> Result<bool>;

    /// Conditionally marks `dirty = 1` strictly when `revision == expected_revision` (used when
    /// a post-commit kernel `StaticSlot` projection fails transiently so reconciliation retries).
    async fn mark_mental_model_dirty_if_revision(
        &self,
        slug: &str,
        expected_revision: u64,
    ) -> Result<bool>;

    /// Atomically validates and applies a `memory.model.set` request inside a single SQLite
    /// transaction against the live host `max_slot_bytes` quota, returning the committed record
    /// and resulting [`MentalModelSlotAction`].
    async fn set_mental_model(
        &self,
        req: &MemoryModelSetRequest,
        max_slot_bytes: usize,
    ) -> Result<SetMentalModelOutcome>;

    /// Atomically validates and creates or updates a standing mental model, enforcing per-model
    /// byte bounds, `MAX_SLOTS_PER_EXTENSION`, and aggregate `sum(max_bytes) <= MAX_SLOT_BYTES_PER_EXTENSION`.
    async fn upsert_mental_model(
        &self,
        model: &MentalModelRecord,
    ) -> Result<UpsertMentalModelOutcome>;

    /// Deletes a standing mental model by exact relative `slug`, returning `true` if one existed.
    async fn delete_mental_model(&self, slug: &str) -> Result<bool>;

    /// Lists active non-`Observation` memories strictly after the composite `(since_ingested_ms,
    /// since_id)` cursor, ordered chronologically (`ingested_at_ms ASC, id ASC`) so same-ms batches
    /// never skip records across cycle limits.
    async fn list_recent_memories_since(
        &self,
        since_ingested_ms: i64,
        since_id: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>>;

    /// Finds up to `limit` strictly older active same-bank memories that may conflict with `target`.
    ///
    /// When `target` has a dense embedding, candidates are primarily gated by calibrated vector
    /// similarity (`>= 0.84`, plus FTS lexical fallback for older unembedded rows), with non-hub
    /// shared entities acting solely as a tie-break boost. When dense embeddings are unavailable,
    /// falls back to calibrated FTS lexical coverage and non-hub entity overlap with lexical or
    /// state-change cues.
    ///
    /// Hard-excludes `origin = explicit` candidates whenever `target.origin == Extracted`.
    async fn find_conflict_candidates(
        &self,
        target: &MemoryRecord,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>>;

    /// Finds up to `limit` pairs of distinct active entities sharing the same `kind` with strong
    /// lexical token overlap, excluding previously rejected pairs.
    async fn list_entity_alias_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<(EntitySummary, EntitySummary)>>;

    /// Persists entity pairs confirmed as distinct (`same_entity == false`) so future Dreamer
    /// cycles do not re-evaluate them or starve lower-mention duplicates.
    async fn record_rejected_entity_pairs(&self, pairs: &[(String, String)]) -> Result<()>;

    /// Reversibly merges `duplicate_id` into `canonical_id` by rebinding `entity_aliases` and
    /// `memory_entities`, summing `mention_count`, and synchronizing `GraphCache`.
    async fn merge_entity_into(&self, canonical_id: &str, duplicate_id: &str) -> Result<bool>;

    /// Discovers up to `max_clusters` groups of at least `min_items` active non-`Observation`
    /// memories in the same bank sharing an entity or tag that have not yet been synthesized into
    /// an active `Observation`.
    async fn find_observation_clusters(
        &self,
        min_items: usize,
        max_clusters: usize,
    ) -> Result<Vec<ObservationCluster>>;

    /// Propagates backing `episode_id`s from `source_memory_ids` into `memory_evidence(obs_id, ep)`
    /// and weaves `EdgeKind::Derived` provenance edges `(obs_id -> src)` in SQLite and `GraphCache`.
    async fn propagate_observation_provenance(
        &self,
        obs_id: &str,
        source_memory_ids: &[String],
        now_ms: i64,
    ) -> Result<usize>;

    /// Lists memories matching `bank_pattern` (used by Mental Model compilation and Markdown export).
    ///
    /// When `fair_per_bank` is `true` on an active wildcard pattern (`"*"` or `"<prefix>/*"`),
    /// interleaves rows round-robin across matching banks so large banks never starve smaller ones.
    async fn list_memories_for_bank_pattern(
        &self,
        bank_pattern: &str,
        include_historical: bool,
        fair_per_bank: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>>;

    /// Queries a self-contained associative graph snapshot (`memory.graph`) with zero dangling edges.
    async fn query_graph(&self, req: &MemoryGraphRequest) -> Result<MemoryGraphResponse>;

    /// Lists canonical entities with aliases (`memory.entity.list`).
    async fn list_entities(
        &self,
        req: &MemoryEntityListRequest,
    ) -> Result<MemoryEntityListResponse>;

    /// Lists tape-anchored L2 episodes ordered newest-first (`memory.episode.list`).
    async fn list_episodes(
        &self,
        req: &MemoryEpisodeListRequest,
    ) -> Result<MemoryEpisodeListResponse>;
}
