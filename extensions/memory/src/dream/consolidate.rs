// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stage 2 of Cold Path `Dreamer`: reversible same-`kind` entity alias consolidation and
//! higher-order `kind = observation` synthesis from clustered active memories.

use std::collections::{BTreeMap, HashSet};

use proto::event::Part;
use proto::oracle::{InferenceGenerateRequest, InferenceTarget};
use sdk::CancelToken;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::backend::{MemoryBackend, ObservationCluster, WriteMemoryInput};
use crate::contract::{
    EntitySummary, MAX_MEMORY_CONTENT_BYTES, MemoryError, MemoryKind, MemoryOrigin, Result,
};
use crate::dream::race_cancel;
use crate::embed::Embedder;
use crate::observer::TextGenerator;
use crate::util::{format_utc_date, parse_llm_json_object, truncate_utf8_bytes};

const MAX_ENTITY_PAIRS_PER_CYCLE: usize = 24;
const MAX_CLUSTERS_PER_CYCLE: usize = 12;
/// Maximum UTF-8 byte length of the user prompt emitted by [`build_observation_request`].
pub const MAX_OBSERVATION_PROMPT_BYTES: usize = 16_384;
const META_KEY_OBSERVATION_FAILURES: &str = "dream_observation_failures";
const MAX_OBSERVATION_PARSE_FAILURES: u32 = 3;
const OBSERVATION_FAILURE_COOLDOWN_MS: i64 = 24 * 3_600 * 1_000;
const MAX_TRACKED_OBSERVATION_FAILURES: usize = 256;

/// Parsed reasoning-first verdict deciding whether two same-`kind` entities share one canonical node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityMergeVerdict {
    /// Reasoning explaining why the pair is or is not the same real-world entity.
    pub reasoning: String,
    /// `true` when both names refer to the exact same entity.
    pub same_entity: bool,
    /// Chosen canonical entity ID (`entity_a.id` or `entity_b.id`).
    pub canonical_id: Option<String>,
}

/// Parsed higher-order `kind = observation` synthesis returned for one fragmented memory cluster.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservationSynthesis {
    /// Concise, self-contained synthesized observation prose.
    pub observation: String,
    /// Topic tags carried onto the synthesized observation.
    pub tags: Vec<String>,
    /// Canonical entity names linked to the observation.
    pub entities: Vec<String>,
    /// Confidence clamped to `[0.5, 1.0]`.
    pub confidence: f32,
}

/// Counters produced by Stage 2 entity & observation consolidation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConsolidateStageStats {
    /// Number of duplicate same-kind entities reversibly consolidated into `entity_aliases`.
    pub entities_consolidated: u64,
    /// Number of higher-order `Observation` records created.
    pub observations_created: u64,
    /// `true` when any newly created observation lacked a dense vector and needs backfill.
    pub needs_backfill: bool,
}

/// Builds a deterministic reasoning-first entity equivalence check prompt.
#[must_use]
pub fn build_entity_merge_request(
    a: &EntitySummary,
    b: &EntitySummary,
    target: &InferenceTarget,
) -> InferenceGenerateRequest {
    let system = "You are consolidating canonical memory entities of the exact same kind.\n\
         Decide whether ENTITY_A and ENTITY_B refer to the exact same real-world entity.\n\
         Reply with ONLY a JSON object:\n\
         {\"reasoning\":\"concise justification\",\"same_entity\":false,\"canonical_id\":\"ent_...\"}\n\
         Rules:\n\
         1. Set `same_entity: true` ONLY when confident both refer to the exact same person, project, tool, or concept (e.g. \"O-Machine\" and \"O-Machine kernel\").\n\
         2. When `same_entity` is `true`, set `canonical_id` to the cleaner, more standard entity's ID.";

    let fmt_aliases = |aliases: &[String]| {
        if aliases.is_empty() {
            "none".to_owned()
        } else {
            aliases.join(", ")
        }
    };
    let user = format!(
        "KIND: {}\n\
         ENTITY_A: id={} name=\"{}\" aliases={} mentions={}\n\
         ENTITY_B: id={} name=\"{}\" aliases={} mentions={}",
        a.kind,
        a.id,
        a.canonical_name,
        fmt_aliases(&a.aliases),
        a.mention_count,
        b.id,
        b.canonical_name,
        fmt_aliases(&b.aliases),
        b.mention_count
    );

    InferenceGenerateRequest {
        target: target.clone(),
        system: vec![Part::text(system)],
        parts: vec![Part::text(user)],
        temperature: Some(0.0),
        max_tokens: None,
        extra: None,
    }
}

/// Parses a reasoning-first entity merge JSON verdict (tolerating markdown fences and duplicate
/// JSON keys).
pub fn parse_entity_merge_response(raw_text: &str) -> Result<EntityMergeVerdict> {
    let raw: RawEntityMergeVerdict = parse_llm_json_object(raw_text, "entity merge response")?;
    Ok(EntityMergeVerdict {
        reasoning: raw.reasoning.trim().to_owned(),
        same_entity: raw.same_entity,
        canonical_id: raw
            .canonical_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
    })
}

/// Builds a structured synthesis prompt converting a cluster of fragmented memories into one
/// concise, durable `kind = observation` memory.
#[must_use]
pub fn build_observation_request(
    cluster: &ObservationCluster,
    target: &InferenceTarget,
) -> InferenceGenerateRequest {
    let system = "You are synthesizing higher-order memory observations from related fragmented memories.\n\
         Combine the recurring pattern, consolidated facts, or enduring insight into ONE crisp, self-contained observation (2-4 sentences).\n\
         Reply with ONLY a JSON object:\n\
         {\"observation\":\"...\",\"tags\":[\"...\"],\"entities\":[\"...\"],\"confidence\":0.9}\n\
         Rules:\n\
         1. Preserve concrete names, decisions, preferences, and constraints without inventing unstated facts.\n\
         2. Keep `observation` strictly grounded in the listed supporting memories.";

    let header = format!(
        "BANK: {}\nCLUSTER ({}): {}\nSUPPORTING_MEMORIES:\n",
        cluster.bank, cluster.cluster_kind, cluster.cluster_key
    );
    let user = if header.len() >= MAX_OBSERVATION_PROMPT_BYTES {
        truncate_utf8_bytes(&header, MAX_OBSERVATION_PROMPT_BYTES).to_owned()
    } else {
        let mut out = String::with_capacity(header.len().saturating_add(1_024));
        out.push_str(&header);
        let mut emitted = 0usize;
        for mem in &cluster.memories {
            let date = format_utc_date(mem.valid_from_ms.unwrap_or(mem.ingested_at_ms));
            let sep = if emitted == 0 { "" } else { "\n" };
            let prefix = format!("{sep}- [{date} | {}] ", mem.kind);
            let remaining = MAX_OBSERVATION_PROMPT_BYTES.saturating_sub(out.len());
            if remaining <= prefix.len() {
                break;
            }
            let content = mem.content.trim();
            let content_budget = remaining - prefix.len();
            if content.len() <= content_budget {
                out.push_str(&prefix);
                out.push_str(content);
                emitted += 1;
            } else {
                if content_budget >= 4 {
                    let clipped = truncate_utf8_bytes(content, content_budget - 3);
                    if !clipped.is_empty() {
                        out.push_str(&prefix);
                        out.push_str(clipped);
                        out.push_str("...");
                    }
                }
                break;
            }
        }
        out
    };
    debug_assert!(user.len() <= MAX_OBSERVATION_PROMPT_BYTES);

    InferenceGenerateRequest {
        target: target.clone(),
        system: vec![Part::text(system)],
        parts: vec![Part::text(user)],
        temperature: Some(0.1),
        max_tokens: None,
        extra: None,
    }
}

/// Parses an observation synthesis JSON payload (tolerating markdown fences and duplicate JSON
/// keys).
pub fn parse_observation_response(raw_text: &str) -> Result<ObservationSynthesis> {
    let raw: RawObservationSynthesis = parse_llm_json_object(raw_text, "observation response")?;
    let trimmed = raw.observation.trim();
    if trimmed.is_empty() {
        return Err(MemoryError::InvalidArgument(
            "observation synthesis returned empty text".to_owned(),
        ));
    }
    let confidence = match raw.confidence {
        Some(c) if c.is_finite() => c.clamp(0.5, 1.0),
        _ => 0.9,
    };
    Ok(ObservationSynthesis {
        observation: truncate_utf8_bytes(trimmed, MAX_MEMORY_CONTENT_BYTES).to_owned(),
        tags: raw
            .tags
            .into_iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect(),
        entities: raw
            .entities
            .into_iter()
            .map(|e| e.trim().to_owned())
            .filter(|e| !e.is_empty())
            .collect(),
        confidence,
    })
}

/// Runs Stage 2: reversible same-kind entity alias consolidation + observation clustering.
pub async fn run_entity_and_observation_consolidation(
    backend: &dyn MemoryBackend,
    embedder: &dyn Embedder,
    generator: &dyn TextGenerator,
    cluster_min_items: usize,
    target: &InferenceTarget,
    now_ms: i64,
    cancel: &CancelToken,
) -> Result<ConsolidateStageStats> {
    if cancel.is_cancelled() {
        return Err(MemoryError::Cancelled);
    }
    let entities_consolidated = consolidate_entities(backend, generator, target, cancel).await?;
    let mut stats = ConsolidateStageStats {
        entities_consolidated,
        ..Default::default()
    };
    synthesize_observations(
        backend,
        embedder,
        generator,
        cluster_min_items,
        target,
        now_ms,
        cancel,
        &mut stats,
    )
    .await?;
    Ok(stats)
}

async fn consolidate_entities(
    backend: &dyn MemoryBackend,
    generator: &dyn TextGenerator,
    target: &InferenceTarget,
    cancel: &CancelToken,
) -> Result<u64> {
    let pairs = backend
        .list_entity_alias_candidates(MAX_ENTITY_PAIRS_PER_CYCLE)
        .await?;
    let mut merged_ids = HashSet::new();
    let mut consolidated = 0_u64;

    for (a, b) in pairs {
        if cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        if merged_ids.contains(&a.id) || merged_ids.contains(&b.id) {
            continue;
        }
        let req = build_entity_merge_request(&a, &b, target);
        let raw = race_cancel(cancel, generator.generate(req)).await?;
        let verdict = match parse_entity_merge_response(&raw) {
            Ok(v) => v,
            Err(err) => {
                debug!(error = %err, entity_a = %a.id, entity_b = %b.id, "skipping malformed entity merge verdict");
                continue;
            }
        };
        if !verdict.same_entity {
            backend
                .record_rejected_entity_pairs(&[(a.id, b.id)])
                .await?;
            continue;
        }
        let (keep_id, dup_id) = match verdict.canonical_id.as_deref() {
            Some(id) if id == b.id => (&b.id, &a.id),
            Some(id) if id == a.id => (&a.id, &b.id),
            _ if b.mention_count > a.mention_count => (&b.id, &a.id),
            _ => (&a.id, &b.id),
        };
        if backend.merge_entity_into(keep_id, dup_id).await? {
            merged_ids.insert(dup_id.clone());
            consolidated += 1;
        }
    }

    Ok(consolidated)
}

#[allow(clippy::too_many_arguments)]
async fn synthesize_observations(
    backend: &dyn MemoryBackend,
    embedder: &dyn Embedder,
    generator: &dyn TextGenerator,
    cluster_min_items: usize,
    target: &InferenceTarget,
    now_ms: i64,
    cancel: &CancelToken,
    stats: &mut ConsolidateStageStats,
) -> Result<()> {
    let clusters = backend
        .find_observation_clusters(cluster_min_items, MAX_CLUSTERS_PER_CYCLE)
        .await?;
    if clusters.is_empty() {
        return Ok(());
    }
    let (mut failure_states, pruned) = load_observation_failures(backend, now_ms).await?;
    if pruned {
        save_observation_failures(backend, &mut failure_states).await?;
    }
    for cluster in clusters {
        if cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        let cluster_key = observation_cluster_key(&cluster);
        if failure_states.get(&cluster_key).is_some_and(|st| {
            st.attempts >= MAX_OBSERVATION_PARSE_FAILURES && now_ms < st.cooldown_until_ms
        }) {
            debug!(
                bank = %cluster.bank,
                kind = %cluster.cluster_kind,
                key = %cluster.cluster_key,
                "skipping observation cluster in malformed-output cooldown"
            );
            continue;
        }
        let req = build_observation_request(&cluster, target);
        let raw = race_cancel(cancel, generator.generate(req)).await?;
        let synth = match parse_observation_response(&raw) {
            Ok(s) => {
                if failure_states.remove(&cluster_key).is_some() {
                    save_observation_failures(backend, &mut failure_states).await?;
                }
                s
            }
            Err(err) => {
                record_observation_parse_failure(
                    backend,
                    &mut failure_states,
                    &cluster,
                    cluster_key,
                    now_ms,
                    &err,
                )
                .await?;
                continue;
            }
        };

        let outcome =
            persist_synthesized_observation(backend, embedder, &cluster, synth, now_ms, cancel)
                .await?;

        stats.needs_backfill |= !outcome.memory.has_embedding;
        if outcome.created {
            stats.observations_created += 1;
        }
    }
    Ok(())
}

async fn persist_synthesized_observation(
    backend: &dyn MemoryBackend,
    embedder: &dyn Embedder,
    cluster: &ObservationCluster,
    synth: ObservationSynthesis,
    now_ms: i64,
    cancel: &CancelToken,
) -> Result<crate::backend::WriteMemoryOutcome> {
    let calibration = embedder.calibration();
    let mut tags = synth.tags;
    if cluster.cluster_kind == "tag" && !tags.iter().any(|t| t == &cluster.cluster_key) {
        tags.push(cluster.cluster_key.clone());
    }
    let mut entities = synth.entities;
    if cluster.cluster_kind == "entity"
        && !entities
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&cluster.cluster_key))
    {
        entities.push(cluster.cluster_key.clone());
    }

    let embedding = match race_cancel(
        cancel,
        embedder.embed_passages(std::slice::from_ref(&synth.observation)),
    )
    .await
    {
        Ok(vecs) => vecs.into_iter().next().flatten(),
        Err(MemoryError::Cancelled) => return Err(MemoryError::Cancelled),
        Err(_) => None,
    };

    let outcome = backend
        .remember(WriteMemoryInput {
            bank: cluster.bank.clone(),
            kind: MemoryKind::Observation,
            content: synth.observation,
            tags,
            entities,
            origin: MemoryOrigin::Extracted,
            source_actor: "dreamer".to_owned(),
            confidence: synth.confidence,
            valid_from_ms: Some(now_ms),
            ingested_at_ms: now_ms,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding,
            calibration,
        })
        .await?;

    let source_ids: Vec<String> = cluster.memories.iter().map(|m| m.id.clone()).collect();
    let _ = backend
        .propagate_observation_provenance(&outcome.memory.id, &source_ids, now_ms)
        .await?;
    Ok(outcome)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ObservationFailureState {
    attempts: u32,
    cooldown_until_ms: i64,
    last_failed_ms: i64,
}

fn observation_cluster_key(cluster: &ObservationCluster) -> String {
    format!(
        "{}|{}|{}",
        cluster.bank, cluster.cluster_kind, cluster.cluster_key
    )
}

async fn load_observation_failures(
    backend: &dyn MemoryBackend,
    now_ms: i64,
) -> Result<(BTreeMap<String, ObservationFailureState>, bool)> {
    let Some(raw) = backend.get_meta(META_KEY_OBSERVATION_FAILURES).await? else {
        return Ok((BTreeMap::new(), false));
    };
    let mut map: BTreeMap<String, ObservationFailureState> =
        serde_json::from_str(&raw).unwrap_or_default();
    let before = map.len();
    map.retain(|_, st| st.cooldown_until_ms == 0 || now_ms < st.cooldown_until_ms);
    let pruned = map.len() != before;
    Ok((map, pruned))
}

async fn save_observation_failures(
    backend: &dyn MemoryBackend,
    map: &mut BTreeMap<String, ObservationFailureState>,
) -> Result<()> {
    while map.len() > MAX_TRACKED_OBSERVATION_FAILURES {
        let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, st)| st.last_failed_ms)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest_key);
    }
    let encoded = serde_json::to_string(map)
        .map_err(|err| MemoryError::Storage(format!("encode observation failure state: {err}")))?;
    backend
        .set_meta(META_KEY_OBSERVATION_FAILURES, &encoded)
        .await
}

async fn record_observation_parse_failure(
    backend: &dyn MemoryBackend,
    failure_states: &mut BTreeMap<String, ObservationFailureState>,
    cluster: &ObservationCluster,
    cluster_key: String,
    now_ms: i64,
    err: &MemoryError,
) -> Result<()> {
    let entry = failure_states
        .entry(cluster_key)
        .or_insert(ObservationFailureState {
            attempts: 0,
            cooldown_until_ms: 0,
            last_failed_ms: now_ms,
        });
    entry.attempts = entry.attempts.saturating_add(1);
    entry.last_failed_ms = now_ms;
    if entry.attempts >= MAX_OBSERVATION_PARSE_FAILURES {
        entry.cooldown_until_ms = now_ms.saturating_add(OBSERVATION_FAILURE_COOLDOWN_MS);
        warn!(
            error = %err,
            bank = %cluster.bank,
            kind = %cluster.cluster_kind,
            key = %cluster.cluster_key,
            attempts = entry.attempts,
            "observation synthesis hit malformed retry cap; placing cluster on 24h cooldown"
        );
    } else {
        debug!(
            error = %err,
            bank = %cluster.bank,
            kind = %cluster.cluster_kind,
            key = %cluster.cluster_key,
            attempts = entry.attempts,
            "skipping malformed observation synthesis"
        );
    }
    save_observation_failures(backend, failure_states).await
}

#[derive(Debug, Deserialize)]
struct RawEntityMergeVerdict {
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    same_entity: bool,
    #[serde(default)]
    canonical_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawObservationSynthesis {
    #[serde(default)]
    observation: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    entities: Vec<String>,
    #[serde(default)]
    confidence: Option<f32>,
}
