// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hybrid cognitive recall engine (`BeforeInfer` hot path & explicit `memory__recall` / `memory.search`).
//!
//! Source: 4-way parallel retrieval, Reciprocal Rank Fusion (`k = 60`, Cormack et al. 2009), and
//! cross-encoder precision/abstention gating adapted from Vectorize Hindsight (MIT, `arXiv:2512.12818`)
//! and Zep/Graphiti (Apache-2.0, `arXiv:2501.13956`), extended with O-Machine's weighted 3-turn
//! sliding-window coreference, per-turn memoized query embedding cache across sibling `BeforeInfer`
//! hooks, and UTF-8 byte-budgeted `Zone 3A` `<recalled_memory>` packing.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use sha2::{Digest as _, Sha256};
use tokio::time::Instant;
use tracing::warn;

use crate::backend::tokenize::{
    build_fts_match_query, extract_query_tokens, lexical_term_coverage, normalize_content,
};
use crate::backend::{CandidateQueryOpts, MemoryBackend};
use crate::contract::{
    MemoryHit, MemoryRecord, MemorySearchResponse, ProviderStatus, RecallExplain, Result,
};
use crate::embed::{Embedder, Reranker, l2_normalize};
use crate::util::{
    MS_PER_DAY, days_from_civil, format_utc_date as util_format_utc_date, is_valid_civil_date,
    truncate_utf8_bytes,
};

const RRF_K: f32 = 60.0;
const RERANK_POOL_SIZE: usize = 12;
const PER_ARM_LIMIT: usize = 24;
const GRAPH_SEED_CAP: usize = 6;
const MIN_LEXICAL_COVERAGE_FLOOR: f32 = 0.34;
const MIN_GRAPH_ACTIVATION_FLOOR: f32 = 0.25;
/// Stage-1 bi-encoder cosine relaxation when a live cross-encoder reranker (`Ready`) performs
/// high-precision Stage-2 verification (lets borderline cross-lingual questions reach reranking).
const RERANKED_STAGE1_RELAX: f32 = 0.04;
const MIN_RERANKED_STAGE1_SIM: f32 = 0.75;
const COREFERENCE_WINDOW_TURNS: usize = 3;
const COREFERENCE_MAX_ACTORS: usize = 64;
const COREFERENCE_MAX_ENTRY_CHARS: usize = 512;
const TURN_EMBED_CACHE_CAPACITY: usize = 32;
const TURN_EMBED_CACHE_TTL: Duration = Duration::from_secs(5);
const TURN_EMBED_TIMEOUT_COOLDOWN: Duration = Duration::from_secs(2);
const RERANK_TIMEOUT_COOLDOWN: Duration = Duration::from_secs(2);
const MIN_COREF_EMBED_REMAINING: Duration = Duration::from_millis(200);
const MIN_RERANK_REMAINING: Duration = Duration::from_millis(250);

const TRIVIAL_ACKS: &[&str] = &[
    "ok",
    "okay",
    "k",
    "kk",
    "thanks",
    "thank you",
    "thx",
    "ty",
    "got it",
    "sure",
    "yes",
    "yep",
    "yeah",
    "no",
    "nope",
    "cool",
    "nice",
    "great",
    "awesome",
    "lol",
    "haha",
    "好的",
    "好",
    "好哒",
    "好吧",
    "嗯",
    "嗯嗯",
    "谢谢",
    "多谢",
    "收到",
    "明白",
    "知道了",
    "可以",
    "行",
    "哈哈",
    "哈哈哈",
    "没问题",
    "ok的",
];

const ANAPHORA_CUES_ZH: &[&str] = &[
    "它",
    "他",
    "她",
    "那个",
    "这个",
    "刚才",
    "之前",
    "前面",
    "上面",
    "那件",
    "那次",
    "那个呢",
];

const ANAPHORA_CUES_EN: &[&str] = &[
    "it", "its", "this", "that", "they", "them", "those", "these", "he", "him", "she", "her",
    "earlier", "above", "previous",
];

/// Bounded per-actor RAM ring buffer retaining the latest `3` user turns for sliding-window
/// coreference expansion on short or anaphoric queries.
#[derive(Debug, Default)]
pub struct CoreferenceWindow {
    per_actor: RwLock<HashMap<String, VecDeque<String>>>,
}

impl CoreferenceWindow {
    /// Constructs an empty [`CoreferenceWindow`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a user turn for `actor_key` (trimmed and bounded to `512` characters).
    pub fn record_turn(&self, actor_key: &str, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() || is_trivial_ack(trimmed) {
            return;
        }
        let clipped: String = trimmed.chars().take(COREFERENCE_MAX_ENTRY_CHARS).collect();
        let mut map = self
            .per_actor
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !map.contains_key(actor_key)
            && map.len() >= COREFERENCE_MAX_ACTORS
            && let Some(evict_key) = map.keys().next().cloned()
        {
            map.remove(&evict_key);
        }
        let ring = map.entry(actor_key.to_owned()).or_default();
        if ring.back().is_some_and(|prev| prev == &clipped) {
            return;
        }
        if ring.len() >= COREFERENCE_WINDOW_TURNS {
            ring.pop_front();
        }
        ring.push_back(clipped);
    }

    /// Returns concatenated recent context turns for `actor_key`, excluding `current_query` if it
    /// already matches the most recent entry.
    #[must_use]
    pub fn recent_context(&self, actor_key: &str, current_query: &str) -> Option<String> {
        let cur_norm = normalize_content(current_query);
        let map = self
            .per_actor
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ring = map.get(actor_key)?;
        let parts: Vec<&str> = ring
            .iter()
            .filter(|entry| normalize_content(entry) != cur_norm)
            .map(String::as_str)
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }
}

#[derive(Debug, Clone)]
enum CachedEmbedEntry {
    Ready(Vec<f32>),
    TimedOut,
}

#[derive(Debug, Clone)]
struct CachedQueryEmbed {
    key: [u8; 32],
    inserted_at: Instant,
    entry: CachedEmbedEntry,
}

impl CachedQueryEmbed {
    fn is_fresh(&self, now: Instant) -> bool {
        let ttl = match self.entry {
            CachedEmbedEntry::Ready(_) => TURN_EMBED_CACHE_TTL,
            CachedEmbedEntry::TimedOut => TURN_EMBED_TIMEOUT_COOLDOWN,
        };
        now.saturating_duration_since(self.inserted_at) <= ttl
    }
}

/// Short-lived memoized query embedding cache shared across sibling `BeforeInfer` hooks
/// (`recall_self`, `recall_shared`, `recall_bot`) within the same inference turn.
///
/// Caches successful `Some(Vec<f32>)` vectors for `5 s` and soft-timeout cooldown markers for
/// `2 s` (scoped to `embed_timeout.is_some()` callers only, so sibling hooks degrade immediately
/// without cascading duplicate ONNX calls while explicit `memory__recall` bypasses cooldown).
#[derive(Debug, Default)]
struct TurnEmbedCache {
    entries: RwLock<VecDeque<CachedQueryEmbed>>,
}

impl TurnEmbedCache {
    #[must_use]
    fn new() -> Self {
        Self::default()
    }

    #[must_use]
    fn get(&self, actor_key: &str, model_id: &str, text: &str) -> Option<CachedEmbedEntry> {
        let key = embed_cache_key(actor_key, model_id, text);
        let now = Instant::now();
        let guard = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .rev()
            .find(|e| e.key == key && e.is_fresh(now))
            .map(|e| e.entry.clone())
    }

    fn insert_vector(&self, actor_key: &str, model_id: &str, text: &str, vector: Vec<f32>) {
        if vector.is_empty() {
            return;
        }
        self.insert_entry(actor_key, model_id, text, CachedEmbedEntry::Ready(vector));
    }

    fn insert_timeout(&self, actor_key: &str, model_id: &str, text: &str) {
        self.insert_entry(actor_key, model_id, text, CachedEmbedEntry::TimedOut);
    }

    fn insert_entry(&self, actor_key: &str, model_id: &str, text: &str, entry: CachedEmbedEntry) {
        let key = embed_cache_key(actor_key, model_id, text);
        let now = Instant::now();
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|e| e.key != key && e.is_fresh(now));
        while guard.len() >= TURN_EMBED_CACHE_CAPACITY {
            guard.pop_front();
        }
        guard.push_back(CachedQueryEmbed {
            key,
            inserted_at: now,
            entry,
        });
    }
}

fn embed_cache_key(actor_key: &str, model_id: &str, text: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(actor_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(model_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(text.trim().as_bytes());
    hasher.finalize().into()
}

/// Parsed inclusive temporal bounds extracted deterministically from a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemporalWindow {
    /// Inclusive lower bound in Unix epoch ms.
    pub since_ms: i64,
    /// Inclusive upper bound in Unix epoch ms.
    pub until_ms: i64,
}

/// Returns `true` when `text` is a short pure acknowledgment suitable for `BeforeInfer` fast-skip.
#[must_use]
pub fn is_trivial_ack(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().count() > 16 {
        return false;
    }
    let stripped = trimmed
        .trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '.' | '!' | '?' | ',' | '~' | '。' | '！' | '？' | '，' | '～' | '、'
                )
        })
        .to_lowercase();
    TRIVIAL_ACKS.contains(&stripped.as_str())
}

/// Returns `true` when `text` is short (`<= 24` chars) or contains anaphoric/pronoun references
/// that benefit from weighted `0.75 / 0.25` sliding-window coreference expansion.
#[must_use]
pub fn is_short_or_anaphoric(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.chars().count() <= 24 {
        return true;
    }
    if ANAPHORA_CUES_ZH.iter().any(|cue| trimmed.contains(cue)) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| ANAPHORA_CUES_EN.contains(&word))
}

/// Deterministically parses explicit ISO dates (`YYYY-MM-DD`, `YYYY-MM`) and Chinese/English
/// relative temporal cues (`today`/`今天`, `yesterday`/`昨天`, `前天`, `last week`/`上周`,
/// `last month`/`上个月`, `past N days`/`最近N天`) anchored strictly to `now_ms`.
#[must_use]
pub fn parse_temporal_cue(query: &str, now_ms: i64) -> Option<TemporalWindow> {
    if let Some(iso) = parse_iso_date_cue(query) {
        return Some(iso);
    }

    let lower = query.to_ascii_lowercase();
    let today_start = start_of_utc_day_ms(now_ms);
    let today_end = today_start + MS_PER_DAY - 1;

    if query.contains("前天") || lower.contains("day before yesterday") {
        let start = today_start - 2 * MS_PER_DAY;
        return Some(TemporalWindow {
            since_ms: start,
            until_ms: start + MS_PER_DAY - 1,
        });
    }
    if query.contains("昨天") || lower.contains("yesterday") {
        let start = today_start - MS_PER_DAY;
        return Some(TemporalWindow {
            since_ms: start,
            until_ms: start + MS_PER_DAY - 1,
        });
    }
    if query.contains("今天") || contains_word(&lower, "today") {
        return Some(TemporalWindow {
            since_ms: today_start,
            until_ms: today_end,
        });
    }
    if query.contains("上周")
        || query.contains("最近一周")
        || lower.contains("last week")
        || lower.contains("past week")
    {
        return Some(TemporalWindow {
            since_ms: today_start - 14 * MS_PER_DAY,
            until_ms: today_end,
        });
    }
    if query.contains("上个月")
        || query.contains("上月")
        || query.contains("最近一个月")
        || lower.contains("last month")
        || lower.contains("past month")
    {
        return Some(TemporalWindow {
            since_ms: today_start - 60 * MS_PER_DAY,
            until_ms: today_end,
        });
    }
    if let Some(days) = parse_recent_days(query, &lower) {
        return Some(TemporalWindow {
            since_ms: today_start - i64::from(days) * MS_PER_DAY,
            until_ms: today_end,
        });
    }
    None
}

/// Formats a Unix epoch ms timestamp as `YYYY-MM-DD` (UTC).
#[must_use]
pub fn format_utc_date(epoch_ms: i64) -> String {
    util_format_utc_date(epoch_ms)
}

/// Full query specification accepted by [`RecallEngine::search`].
#[derive(Debug, Clone)]
pub struct RecallQuery {
    /// Natural-language query string.
    pub query: String,
    /// Actor cache/coreference key (`"foreground"` or `"bot:<id>"`).
    pub actor_key: Option<String>,
    /// Candidate bank/kind/tag/temporal filters.
    pub opts: CandidateQueryOpts,
    /// Authoritative current Unix epoch ms (used for temporal cue anchoring and recency boost).
    pub now_ms: i64,
    /// Gentle recency tie-break weight (`0.0..=1.0`).
    pub recency_alpha: f64,
    /// Enables trivial-ack fast-skip (true for `BeforeInfer`, false for explicit tool/CLI search).
    pub allow_fast_skip: bool,
    /// Enables weighted `0.75 / 0.25` sliding-window coreference expansion on short/anaphoric inputs.
    pub use_coreference: bool,
    /// Populates [`RecallExplain`] per hit when `true`.
    pub explain: bool,
    /// Optional soft deadline for dense query embedding; on expiry recall degrades cleanly to
    /// lexical BM25 + graph retrieval instead of failing the caller's hook timeout.
    pub embed_timeout: Option<Duration>,
    /// Maximum hits returned (`1..=50`).
    pub limit: usize,
}

#[derive(Debug, Clone, Copy)]
enum RerankPlan {
    Skip,
    Unbounded,
    Bounded(Duration),
}

/// Orchestrates 4-way pre-gated hybrid retrieval, RRF fusion, reranking, calibrated abstention,
/// coreference expansion, and memoized per-turn query embeddings.
pub struct RecallEngine {
    backend: Arc<dyn MemoryBackend>,
    embedder: Arc<dyn Embedder>,
    reranker: Arc<dyn Reranker>,
    coref: Arc<CoreferenceWindow>,
    embed_cache: Arc<TurnEmbedCache>,
    rerank_cooldown_until: RwLock<Option<Instant>>,
}

impl std::fmt::Debug for RecallEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecallEngine").finish_non_exhaustive()
    }
}

impl RecallEngine {
    /// Constructs a [`RecallEngine`] wired to `backend`, `embedder`, and `reranker`.
    #[must_use]
    pub fn new(
        backend: Arc<dyn MemoryBackend>,
        embedder: Arc<dyn Embedder>,
        reranker: Arc<dyn Reranker>,
    ) -> Self {
        Self {
            backend,
            embedder,
            reranker,
            coref: Arc::new(CoreferenceWindow::new()),
            embed_cache: Arc::new(TurnEmbedCache::new()),
            rerank_cooldown_until: RwLock::new(None),
        }
    }

    /// Returns a handle to the per-actor 3-turn sliding-window coreference buffer.
    #[inline]
    #[must_use]
    pub fn coreference_window(&self) -> &CoreferenceWindow {
        &self.coref
    }

    /// Executes the full pre-gated hybrid recall pipeline for `req`.
    pub async fn search(&self, req: &RecallQuery) -> Result<MemorySearchResponse> {
        let started = Instant::now();
        let trimmed = req.query.trim();
        let limit = req.limit.clamp(1, 50);

        if trimmed.is_empty() || req.opts.allowed_bank_patterns.is_empty() {
            return Ok(empty_response(
                started,
                0,
                if trimmed.is_empty() {
                    "empty query"
                } else {
                    "no permitted banks"
                },
            ));
        }

        if req.allow_fast_skip
            && is_trivial_ack(trimmed)
            && !self.backend.matches_any_entity(trimmed).await
        {
            return Ok(empty_response(started, 0, "trivial acknowledgment skipped"));
        }

        let coref_context = if req.use_coreference && is_short_or_anaphoric(trimmed) {
            req.actor_key
                .as_deref()
                .and_then(|key| self.coref.recent_context(key, trimmed))
        } else {
            None
        };

        let actor_cache_key = req.actor_key.as_deref().unwrap_or("global");
        let (query_vec, embed_timed_out) = self
            .resolve_query_vector(
                actor_cache_key,
                trimmed,
                coref_context.as_deref(),
                req.embed_timeout,
            )
            .await?;

        let mut effective_opts = req.opts.clone();
        effective_opts.limit = PER_ARM_LIMIT;
        if effective_opts.since_ms.is_none()
            && effective_opts.until_ms.is_none()
            && let Some(window) = parse_temporal_cue(trimmed, req.now_ms)
        {
            effective_opts.since_ms = Some(window.since_ms);
            effective_opts.until_ms = Some(window.until_ms);
        }

        let (query_tokens, acc) = self
            .gather_rrf_candidates(
                trimmed,
                coref_context.as_deref(),
                query_vec.as_deref(),
                &effective_opts,
            )
            .await?;

        let candidates_evaluated = acc.len();
        if candidates_evaluated == 0 {
            return Ok(empty_response(
                started,
                0,
                "no candidates cleared pre-gates",
            ));
        }

        let hydrated_pool = self
            .hydrate_top_pool(
                acc,
                RERANK_POOL_SIZE.max(limit),
                req.opts.include_historical,
            )
            .await?;
        if hydrated_pool.is_empty() {
            return Ok(empty_response(
                started,
                candidates_evaluated,
                "candidates unavailable",
            ));
        }

        let rerank_plan = self.compute_rerank_plan(req, started, embed_timed_out);
        self.rerank_and_gate(
            trimmed,
            &query_tokens,
            hydrated_pool,
            req,
            limit,
            candidates_evaluated,
            started,
            rerank_plan,
        )
        .await
    }

    fn is_rerank_in_cooldown(&self) -> bool {
        self.rerank_cooldown_until
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|until| Instant::now() < until)
    }

    fn record_rerank_timeout_cooldown(&self) {
        *self
            .rerank_cooldown_until
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Instant::now() + RERANK_TIMEOUT_COOLDOWN);
    }

    fn compute_rerank_plan(
        &self,
        req: &RecallQuery,
        started: Instant,
        embed_timed_out: bool,
    ) -> RerankPlan {
        let Some(budget) = req.embed_timeout else {
            return RerankPlan::Unbounded;
        };
        if embed_timed_out || self.is_rerank_in_cooldown() {
            return RerankPlan::Skip;
        }
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining < MIN_RERANK_REMAINING {
            RerankPlan::Skip
        } else {
            RerankPlan::Bounded(remaining)
        }
    }

    async fn score_reranker(
        &self,
        trimmed: &str,
        passages: &[&str],
        plan: RerankPlan,
    ) -> Result<Option<Vec<f32>>> {
        match plan {
            RerankPlan::Skip => Ok(None),
            RerankPlan::Unbounded => self.reranker.score_pairs(trimmed, passages).await,
            RerankPlan::Bounded(budget) => {
                match tokio::time::timeout(budget, self.reranker.score_pairs(trimmed, passages))
                    .await
                {
                    Ok(Ok(scores)) => Ok(scores),
                    Ok(Err(err)) => {
                        warn!(
                            error = %err,
                            "cross-encoder reranker failed; degrading to calibrated RRF recall"
                        );
                        Ok(None)
                    }
                    Err(_) => {
                        self.record_rerank_timeout_cooldown();
                        warn!(
                            timeout_ms = budget.as_millis(),
                            "cross-encoder reranker exceeded remaining soft budget; degrading to calibrated RRF recall"
                        );
                        Ok(None)
                    }
                }
            }
        }
    }

    async fn gather_rrf_candidates(
        &self,
        trimmed: &str,
        coref_context: Option<&str>,
        query_vec: Option<&[f32]>,
        effective_opts: &CandidateQueryOpts,
    ) -> Result<(Vec<String>, HashMap<String, CandidateSignals>)> {
        let cal = self.embedder.calibration();
        let effective_min_sim = if self.reranker.status() == ProviderStatus::Ready {
            (cal.min_admit_sim - RERANKED_STAGE1_RELAX).max(MIN_RERANKED_STAGE1_SIM)
        } else {
            cal.min_admit_sim
        };
        let vector_hits = if let Some(vec) = query_vec {
            self.backend
                .vector_search(vec, effective_opts, effective_min_sim)
                .await?
        } else {
            Vec::new()
        };

        let mut query_tokens = extract_query_tokens(trimmed);
        let lexical_source = if query_tokens.len() < 2
            && let Some(ctx) = coref_context
        {
            let combined = format!("{trimmed} {ctx}");
            query_tokens = extract_query_tokens(&combined);
            combined
        } else {
            trimmed.to_owned()
        };

        let bm25_hits = if let Some(fts_query) = build_fts_match_query(&lexical_source) {
            self.backend.bm25_search(&fts_query, effective_opts).await?
        } else {
            Vec::new()
        };

        let mut graph_seeds: Vec<(String, f32)> = Vec::new();
        for (id, sim) in vector_hits.iter().take(GRAPH_SEED_CAP) {
            graph_seeds.push((id.clone(), (*sim).clamp(0.4, 1.0) * 0.65));
        }
        for hit in bm25_hits.iter().take(GRAPH_SEED_CAP) {
            graph_seeds.push((hit.memory_id.clone(), 0.60));
        }
        let entity_query = match coref_context {
            Some(ctx) => format!("{trimmed} {ctx}"),
            None => trimmed.to_owned(),
        };
        let graph_hits = self
            .backend
            .graph_search(&entity_query, &graph_seeds, effective_opts)
            .await?;

        let mut acc: HashMap<String, CandidateSignals> = HashMap::new();
        for (rank, (id, sim)) in vector_hits.iter().enumerate() {
            let entry = acc.entry(id.clone()).or_default();
            entry.vector_sim = Some(*sim);
            entry.rrf_score += rrf_contribution(rank);
        }
        for (rank, hit) in bm25_hits.iter().enumerate() {
            let entry = acc.entry(hit.memory_id.clone()).or_default();
            entry.bm25_score = Some(hit.score);
            entry.rrf_score += rrf_contribution(rank);
        }
        for (rank, hit) in graph_hits.iter().enumerate() {
            let entry = acc.entry(hit.memory_id.clone()).or_default();
            entry.graph_activation = Some(hit.activation);
            entry.entity_matched |= hit.entity_matched;
            entry.graph_propagated |= hit.propagated;
            entry.rrf_score += rrf_contribution(rank);
        }

        Ok((query_tokens, acc))
    }

    async fn hydrate_top_pool(
        &self,
        acc: HashMap<String, CandidateSignals>,
        pool_cap: usize,
        include_historical: bool,
    ) -> Result<Vec<(MemoryRecord, CandidateSignals)>> {
        let mut pool: Vec<(String, CandidateSignals)> = acc.into_iter().collect();
        pool.sort_by(|a, b| {
            b.1.rrf_score
                .total_cmp(&a.1.rrf_score)
                .then_with(|| a.0.cmp(&b.0))
        });
        pool.truncate(pool_cap);

        let pool_ids: Vec<String> = pool.iter().map(|(id, _)| id.clone()).collect();
        let records_by_id: HashMap<String, MemoryRecord> = self
            .backend
            .load_memories_by_ids(&pool_ids)
            .await?
            .into_iter()
            .filter(|r| include_historical || r.is_active())
            .map(|r| (r.id.clone(), r))
            .collect();

        Ok(pool
            .into_iter()
            .filter_map(|(id, sig)| records_by_id.get(&id).cloned().map(|rec| (rec, sig)))
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    async fn rerank_and_gate(
        &self,
        trimmed: &str,
        query_tokens: &[String],
        hydrated_pool: Vec<(MemoryRecord, CandidateSignals)>,
        req: &RecallQuery,
        limit: usize,
        candidates_evaluated: usize,
        started: Instant,
        rerank_plan: RerankPlan,
    ) -> Result<MemorySearchResponse> {
        let passages: Vec<&str> = hydrated_pool
            .iter()
            .map(|(rec, _)| rec.content.as_str())
            .collect();
        let rerank_scores = self.score_reranker(trimmed, &passages, rerank_plan).await?;
        let use_reranker = rerank_scores
            .as_ref()
            .is_some_and(|scores| scores.len() == hydrated_pool.len());

        let cal = self.embedder.calibration();
        let recency_alpha = req.recency_alpha.clamp(0.0, 1.0);
        let reranker_floor = self.reranker.min_score();

        let mut admitted_hits: Vec<MemoryHit> = Vec::new();
        for (idx, (rec, sig)) in hydrated_pool.into_iter().enumerate() {
            let coverage = if sig.bm25_score.is_some() || sig.graph_activation.is_some() {
                Some(lexical_term_coverage(query_tokens, &rec.content))
            } else {
                None
            };
            let recency_mod = compute_recency_modifier(
                rec.valid_from_ms.unwrap_or(rec.ingested_at_ms),
                req.now_ms,
                recency_alpha,
            );
            let rerank_score = if use_reranker {
                rerank_scores.as_ref().and_then(|s| s.get(idx).copied())
            } else {
                None
            };

            let (admitted, final_score) = if let Some(r_score) = rerank_score {
                (r_score >= reranker_floor, r_score * recency_mod)
            } else {
                let vector_pass = sig.vector_sim.is_some_and(|s| s >= cal.min_admit_sim);
                let bm25_pass = sig.bm25_score.is_some()
                    && coverage.is_some_and(|c| c >= MIN_LEXICAL_COVERAGE_FLOOR);
                let graph_pass = sig
                    .graph_activation
                    .is_some_and(|a| a >= MIN_GRAPH_ACTIVATION_FLOOR)
                    && (sig.entity_matched
                        || (sig.graph_propagated
                            && (vector_pass || coverage.is_some_and(|c| c >= 0.20))));
                (
                    vector_pass || bm25_pass || graph_pass,
                    sig.rrf_score * recency_mod,
                )
            };

            if admitted {
                let explain = req.explain.then_some(RecallExplain {
                    vector_sim: sig.vector_sim,
                    bm25_score: sig.bm25_score,
                    lexical_coverage: coverage,
                    graph_activation: sig.graph_activation,
                    rrf_score: sig.rrf_score,
                    rerank_score,
                    recency_modifier: recency_mod,
                    final_score,
                    admitted,
                });
                admitted_hits.push(MemoryHit {
                    memory: rec,
                    score: final_score,
                    explain,
                });
            }
        }

        if admitted_hits.is_empty() {
            let reason = if use_reranker {
                "top reranker score below calibrated threshold"
            } else {
                "no candidates cleared calibrated relevance floor"
            };
            return Ok(empty_response(started, candidates_evaluated, reason));
        }

        admitted_hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.memory.id.cmp(&b.memory.id))
        });
        admitted_hits.truncate(limit);

        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(MemorySearchResponse {
            hits: admitted_hits,
            abstained: false,
            abstain_reason: None,
            candidates_evaluated,
            elapsed_ms,
        })
    }

    async fn resolve_query_vector(
        &self,
        actor_key: &str,
        current_query: &str,
        coref_context: Option<&str>,
        embed_timeout: Option<Duration>,
    ) -> Result<(Option<Vec<f32>>, bool)> {
        let started = Instant::now();
        let (curr_opt, curr_timed_out) = self
            .embed_query_cached(actor_key, current_query, embed_timeout)
            .await?;
        let Some(curr_vec) = curr_opt else {
            return Ok((None, curr_timed_out));
        };
        let Some(window_text) = coref_context else {
            return Ok((Some(curr_vec), false));
        };
        let win_budget = match embed_timeout {
            Some(total) => {
                let remaining = total.saturating_sub(started.elapsed());
                if remaining < MIN_COREF_EMBED_REMAINING {
                    return Ok((Some(curr_vec), false));
                }
                Some(remaining)
            }
            None => None,
        };
        let (win_opt, win_timed_out) = self
            .embed_query_cached(actor_key, window_text, win_budget)
            .await?;
        let Some(win_vec) = win_opt else {
            return Ok((Some(curr_vec), win_timed_out));
        };
        if curr_vec.len() != win_vec.len() {
            return Ok((Some(curr_vec), false));
        }
        // Weighted sliding-window blend: 0.75 * curr + 0.25 * window, re-normalized.
        let mut blended: Vec<f32> = curr_vec
            .iter()
            .zip(win_vec.iter())
            .map(|(c, w)| 0.75 * c + 0.25 * w)
            .collect();
        if l2_normalize(&mut blended) {
            Ok((Some(blended), false))
        } else {
            Ok((Some(curr_vec), false))
        }
    }

    async fn embed_query_cached(
        &self,
        actor_key: &str,
        text: &str,
        embed_timeout: Option<Duration>,
    ) -> Result<(Option<Vec<f32>>, bool)> {
        let model_id = self.embedder.model_id();
        match self.embed_cache.get(actor_key, model_id, text) {
            Some(CachedEmbedEntry::Ready(hit)) => return Ok((Some(hit), false)),
            Some(CachedEmbedEntry::TimedOut) if embed_timeout.is_some() => {
                return Ok((None, true));
            }
            Some(CachedEmbedEntry::TimedOut) | None => {}
        }
        let computed = match embed_timeout {
            Some(budget) => {
                let Ok(res) = tokio::time::timeout(budget, self.embedder.embed_query(text)).await
                else {
                    self.embed_cache.insert_timeout(actor_key, model_id, text);
                    warn!(
                        timeout_ms = budget.as_millis(),
                        actor = actor_key,
                        "query embedding exceeded soft budget; falling back to BM25 + graph recall"
                    );
                    return Ok((None, true));
                };
                res?
            }
            None => self.embedder.embed_query(text).await?,
        };
        if let Some(ref vec) = computed {
            self.embed_cache
                .insert_vector(actor_key, model_id, text, vec.clone());
        }
        Ok((computed, false))
    }
}

/// Packs admitted memory hits into a `<recalled_memory scope="...">` `Zone 3A` block strictly
/// bounded to `byte_budget` UTF-8 bytes without splitting multi-byte characters.
#[must_use]
pub fn pack_recalled_memory_xml(
    hits: &[MemoryHit],
    scope: &str,
    byte_budget: usize,
) -> Option<String> {
    const FOOTER: &str = "</recalled_memory>";
    let header = format!("<recalled_memory scope=\"{scope}\">\n");

    if hits.is_empty() || byte_budget <= header.len() + FOOTER.len() + 16 {
        return None;
    }

    let max_body = byte_budget - header.len() - FOOTER.len();
    let mut body = String::new();

    for hit in hits {
        let rec = &hit.memory;
        let date = format_utc_date(rec.valid_from_ms.unwrap_or(rec.ingested_at_ms));
        let ref_suffix = rec
            .tape_ref()
            .map_or_else(String::new, |r| format!(" ref={r}"));
        let prefix = format!("- [{date}] [{}] ({}) ", rec.bank, rec.kind);
        let suffix = format!(" [id={}{ref_suffix}]\n", rec.id);
        let full_line = format!("{prefix}{}{suffix}", rec.content.trim());

        if body.len() + full_line.len() <= max_body {
            body.push_str(&full_line);
            continue;
        }

        // If no hit has been emitted yet, safely clip the first hit's content on UTF-8 char boundaries.
        if body.is_empty() {
            let overhead = prefix.len() + suffix.len() + 3; // "..."
            if overhead < max_body {
                let avail = max_body - overhead;
                let clipped = truncate_utf8_bytes(rec.content.trim(), avail);
                if !clipped.is_empty() {
                    body.push_str(&prefix);
                    body.push_str(clipped);
                    body.push_str("...");
                    body.push_str(&suffix);
                }
            }
        }
        break;
    }

    if body.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(header.len() + body.len() + FOOTER.len());
    out.push_str(&header);
    out.push_str(&body);
    out.push_str(FOOTER);
    debug_assert!(out.len() <= byte_budget);
    Some(out)
}

#[derive(Debug, Default)]
struct CandidateSignals {
    vector_sim: Option<f32>,
    bm25_score: Option<f32>,
    graph_activation: Option<f32>,
    entity_matched: bool,
    graph_propagated: bool,
    rrf_score: f32,
}

#[allow(clippy::cast_precision_loss)]
fn rrf_contribution(zero_based_rank: usize) -> f32 {
    1.0_f32 / (RRF_K + (zero_based_rank + 1) as f32)
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn compute_recency_modifier(anchor_ms: i64, now_ms: i64, alpha: f64) -> f32 {
    if alpha <= 0.0 {
        return 1.0;
    }
    let age_ms = now_ms.saturating_sub(anchor_ms).max(0);
    let age_days = (age_ms as f64) / (MS_PER_DAY as f64);
    let boost = alpha * (-age_days / 30.0).exp();
    (1.0 + boost) as f32
}

fn empty_response(
    started: Instant,
    candidates_evaluated: usize,
    reason: &str,
) -> MemorySearchResponse {
    MemorySearchResponse {
        hits: Vec::new(),
        abstained: true,
        abstain_reason: Some(reason.to_owned()),
        candidates_evaluated,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

fn contains_word(haystack_lower: &str, word: &str) -> bool {
    haystack_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == word)
}

fn start_of_utc_day_ms(epoch_ms: i64) -> i64 {
    epoch_ms.div_euclid(MS_PER_DAY) * MS_PER_DAY
}

fn parse_recent_days(raw: &str, lower: &str) -> Option<u32> {
    // English: "past N days" / "last N days"
    for prefix in ["past ", "last "] {
        if let Some(rest) = lower.split(prefix).nth(1) {
            let mut parts = rest.split_whitespace();
            if let (Some(num_str), Some(unit)) = (parts.next(), parts.next())
                && unit.starts_with("day")
                && let Ok(n) = num_str.parse::<u32>()
                && (1..=3650).contains(&n)
            {
                return Some(n);
            }
        }
    }
    // Chinese: "最近N天" / "过去N天"
    for prefix in ["最近", "过去"] {
        if let Some(rest) = raw.split(prefix).nth(1) {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty()
                && rest[digits.len()..].starts_with('天')
                && let Ok(n) = digits.parse::<u32>()
                && (1..=3650).contains(&n)
            {
                return Some(n);
            }
        }
    }
    None
}

fn parse_iso_date_cue(query: &str) -> Option<TemporalWindow> {
    let bytes = query.as_bytes();
    for i in 0..bytes.len() {
        // Check YYYY-MM-DD (10 ASCII bytes; checking ASCII digits guarantees UTF-8 char boundaries).
        if i + 10 <= bytes.len()
            && bytes[i + 4] == b'-'
            && bytes[i + 7] == b'-'
            && bytes[i..i + 4].iter().all(u8::is_ascii_digit)
            && bytes[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && bytes[i + 8..i + 10].iter().all(u8::is_ascii_digit)
            && let (Ok(y), Ok(m), Ok(d)) = (
                query[i..i + 4].parse::<i32>(),
                query[i + 5..i + 7].parse::<u32>(),
                query[i + 8..i + 10].parse::<u32>(),
            )
            && (1970..=2100).contains(&y)
            && is_valid_civil_date(y, m, d)
        {
            let start = days_from_civil(y, m, d) * MS_PER_DAY;
            return Some(TemporalWindow {
                since_ms: start,
                until_ms: start + MS_PER_DAY - 1,
            });
        }
        // Check YYYY-MM (7 ASCII bytes; checking ASCII digits guarantees UTF-8 char boundaries).
        if i + 7 <= bytes.len()
            && bytes[i + 4] == b'-'
            && !bytes.get(i + 7).is_some_and(u8::is_ascii_digit)
            && bytes[i..i + 4].iter().all(u8::is_ascii_digit)
            && bytes[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && let (Ok(y), Ok(m)) = (
                query[i..i + 4].parse::<i32>(),
                query[i + 5..i + 7].parse::<u32>(),
            )
            && (1970..=2100).contains(&y)
            && (1..=12).contains(&m)
        {
            let start = days_from_civil(y, m, 1) * MS_PER_DAY;
            let (next_y, next_m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            let end = days_from_civil(next_y, next_m, 1) * MS_PER_DAY - 1;
            return Some(TemporalWindow {
                since_ms: start,
                until_ms: end,
            });
        }
    }
    None
}
