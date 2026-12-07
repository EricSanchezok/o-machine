// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Focused SQLite Cold Path (`Dreamer`) & Markdown export query helpers supporting
//! [`crate::backend::SqliteBackend`].

use std::collections::{BTreeMap, BTreeSet, HashMap};

use proto::AgentExposure;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use crate::backend::ObservationCluster;
use crate::backend::sqlite::{MEMORY_SELECT_COLS, decode_memory_row};
use crate::backend::tokenize::{build_fts_match_query, extract_tokens};
use crate::bank::bank_pattern_matches;
use crate::contract::{
    BANK_SELF_PREFS, BANK_SELF_PRIVATE, EdgeKind, EntitySummary, MemoryError, MemoryOrigin,
    MemoryRecord, MentalModelRecord, Result, SLOT_SELF_PREFS, SLOT_SELF_PRIVATE,
};
use crate::embed::{decode_f32_le, dot_product};
use crate::util::current_unix_ms;

const CONFLICT_VECTOR_THRESHOLD: f32 = 0.78;
const ENTITY_MERGE_VECTOR_THRESHOLD: f32 = 0.85;
const OBSERVATION_PROVENANCE_WEIGHT: f32 = 0.90;

const SELF_PRIVATE_PROMPT: &str = "Synthesize a concise, factual personal profile and active project/life context for Foreground from private memories. Organize with short Markdown headings and bullet points; keep dates concrete and omit speculative chatter.";
const SELF_PREFS_PROMPT: &str = "Synthesize concise standing user preferences, communication style, toolchain defaults, and workflow conventions shared across Foreground and specialist Bots. Use short Markdown bullets.";

pub(super) fn seed_default_mental_models(conn: &Connection) -> Result<()> {
    let now_ms = current_unix_ms();
    let defaults = [
        (
            SLOT_SELF_PRIVATE,
            BANK_SELF_PRIVATE,
            exposure_as_str(AgentExposure::Foreground),
            SELF_PRIVATE_PROMPT,
        ),
        (
            SLOT_SELF_PREFS,
            BANK_SELF_PREFS,
            exposure_as_str(AgentExposure::Both),
            SELF_PREFS_PROMPT,
        ),
    ];
    for (slug, bank_pattern, exposure, prompt) in defaults {
        conn.execute(
            "INSERT OR IGNORE INTO mental_models
                (slug, bank_pattern, exposure, query_prompt, compiled_md, content_sha256, source_ids_json, dirty, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, '', '', '[]', 1, ?5)",
            params![slug, bank_pattern, exposure, prompt, now_ms],
        )
        .map_err(|err| MemoryError::Storage(format!("seed mental_model '{slug}': {err}")))?;
    }
    Ok(())
}

pub(super) fn list_mental_models_sync(conn: &Connection) -> Result<Vec<MentalModelRecord>> {
    let mut stmt = conn
        .prepare(
            "SELECT slug, bank_pattern, exposure, query_prompt, compiled_md, content_sha256,
                    source_ids_json, dirty, updated_at_ms
             FROM mental_models
             ORDER BY slug ASC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare list_mental_models: {err}")))?;
    let rows = stmt
        .query_map([], decode_mental_model_row)
        .map_err(|err| MemoryError::Storage(format!("query list_mental_models: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect list_mental_models: {err}")))?;
    Ok(rows)
}

pub(super) fn save_mental_model_tx(tx: &Transaction<'_>, model: &MentalModelRecord) -> Result<()> {
    let source_ids_json = serde_json::to_string(&model.source_ids)
        .map_err(|err| MemoryError::Storage(format!("serialize mental_model source_ids: {err}")))?;
    tx.execute(
        "INSERT INTO mental_models
            (slug, bank_pattern, exposure, query_prompt, compiled_md, content_sha256, source_ids_json, dirty, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(slug) DO UPDATE SET
            bank_pattern = excluded.bank_pattern,
            exposure = excluded.exposure,
            query_prompt = excluded.query_prompt,
            compiled_md = excluded.compiled_md,
            content_sha256 = excluded.content_sha256,
            source_ids_json = excluded.source_ids_json,
            dirty = excluded.dirty,
            updated_at_ms = excluded.updated_at_ms",
        params![
            model.slug,
            model.bank_pattern,
            exposure_as_str(model.exposure),
            model.query_prompt,
            model.compiled_md,
            model.content_sha256,
            source_ids_json,
            i64::from(model.dirty),
            model.updated_at_ms,
        ],
    )
    .map_err(|err| MemoryError::Storage(format!("save mental_model '{}': {err}", model.slug)))?;
    Ok(())
}

pub(super) fn list_recent_memories_since_sync(
    conn: &Connection,
    since_ingested_ms: i64,
    limit: usize,
) -> Result<Vec<MemoryRecord>> {
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS}
         FROM memories m
         WHERE m.valid_to_ms IS NULL
           AND m.kind != 'observation'
           AND m.ingested_at_ms > ?1
         ORDER BY m.ingested_at_ms ASC, m.id ASC
         LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql).map_err(|err| {
        MemoryError::Storage(format!("prepare list_recent_memories_since: {err}"))
    })?;
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt
        .query_map(params![since_ingested_ms, limit_i64], decode_memory_row)
        .map_err(|err| MemoryError::Storage(format!("query list_recent_memories_since: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| {
            MemoryError::Storage(format!("collect list_recent_memories_since: {err}"))
        })?;
    Ok(rows)
}

pub(super) fn find_conflict_candidates_sync(
    conn: &Connection,
    target: &MemoryRecord,
    limit: usize,
) -> Result<Vec<MemoryRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut scored: HashMap<String, f32> = HashMap::new();

    // 1. Same-bank active older memories sharing at least one linked entity.
    let mut ent_stmt = conn
        .prepare(
            "SELECT DISTINCT m2.id
             FROM memory_entities me1
             JOIN memory_entities me2 ON me2.entity_id = me1.entity_id
             JOIN memories m2 ON m2.id = me2.memory_id
             WHERE me1.memory_id = ?1
               AND m2.id != ?1
               AND m2.bank = ?2
               AND m2.valid_to_ms IS NULL
               AND m2.kind != 'observation'
               AND m2.ingested_at_ms <= ?3",
        )
        .map_err(|err| {
            MemoryError::Storage(format!("prepare entity conflict candidates: {err}"))
        })?;
    let entity_ids: Vec<String> = ent_stmt
        .query_map(
            params![target.id, target.bank, target.ingested_at_ms],
            |r| r.get(0),
        )
        .map_err(|err| MemoryError::Storage(format!("query entity conflict candidates: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| {
            MemoryError::Storage(format!("collect entity conflict candidates: {err}"))
        })?;
    for id in entity_ids {
        scored.entry(id).and_modify(|s| *s += 1.0).or_insert(1.0);
    }

    // 2. Dense vector similarity over same-bank active older memories when target has embedding.
    score_vector_conflict_candidates(conn, target, &mut scored)?;

    // 3. FTS5 lexical overlap in the same bank.
    score_fts_conflict_candidates(conn, target, &mut scored)?;

    let mut ranked: Vec<(String, f32)> = scored.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let sql = format!("SELECT {MEMORY_SELECT_COLS} FROM memories m WHERE m.id = ?1");
    let mut load_stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare load conflict candidate: {err}")))?;
    let mut out = Vec::with_capacity(limit);
    for (id, _) in ranked {
        let Some(rec) = load_stmt
            .query_row(params![id], decode_memory_row)
            .optional()
            .map_err(|err| {
                MemoryError::Storage(format!("load conflict candidate '{id}': {err}"))
            })?
        else {
            continue;
        };
        // Hard invariant: extracted memories NEVER supersede explicit memories.
        if target.origin == MemoryOrigin::Extracted && rec.origin == MemoryOrigin::Explicit {
            continue;
        }
        out.push(rec);
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

fn score_vector_conflict_candidates(
    conn: &Connection,
    target: &MemoryRecord,
    scored: &mut HashMap<String, f32>,
) -> Result<()> {
    let target_emb: Option<Vec<u8>> = conn
        .query_row(
            "SELECT embedding FROM memories WHERE id = ?1",
            params![target.id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("load target conflict embedding: {err}")))?
        .flatten();
    let Some(target_vec) = target_emb.as_deref().and_then(decode_f32_le) else {
        return Ok(());
    };
    let mut vec_stmt = conn
        .prepare(
            "SELECT id, embedding FROM memories
             WHERE bank = ?1
               AND id != ?2
               AND valid_to_ms IS NULL
               AND kind != 'observation'
               AND ingested_at_ms <= ?3
               AND embedding IS NOT NULL",
        )
        .map_err(|err| {
            MemoryError::Storage(format!("prepare vector conflict candidates: {err}"))
        })?;
    let vec_rows = vec_stmt
        .query_map(
            params![target.bank, target.id, target.ingested_at_ms],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .map_err(|err| MemoryError::Storage(format!("query vector conflict candidates: {err}")))?;
    for row in vec_rows {
        let (cand_id, blob) = row.map_err(|err| {
            MemoryError::Storage(format!("read vector conflict candidate: {err}"))
        })?;
        if let Some(cand_vec) = decode_f32_le(&blob) {
            let sim = dot_product(&target_vec, &cand_vec);
            if sim >= CONFLICT_VECTOR_THRESHOLD {
                scored
                    .entry(cand_id)
                    .and_modify(|s| *s += sim)
                    .or_insert(sim);
            }
        }
    }
    Ok(())
}

fn score_fts_conflict_candidates(
    conn: &Connection,
    target: &MemoryRecord,
    scored: &mut HashMap<String, f32>,
) -> Result<()> {
    let Some(fts_query) = build_fts_match_query(&target.content) else {
        return Ok(());
    };
    let mut fts_stmt = conn
        .prepare(
            "SELECT f.memory_id
             FROM memories_fts f
             JOIN memories m ON m.id = f.memory_id
             WHERE memories_fts MATCH ?1
               AND m.bank = ?2
               AND m.id != ?3
               AND m.valid_to_ms IS NULL
               AND m.kind != 'observation'
               AND m.ingested_at_ms <= ?4
             ORDER BY bm25(memories_fts) ASC
             LIMIT 16",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare fts conflict candidates: {err}")))?;
    if let Ok(rows) = fts_stmt.query_map(
        params![fts_query, target.bank, target.id, target.ingested_at_ms],
        |r| r.get::<_, String>(0),
    ) {
        for id in rows.flatten() {
            scored.entry(id).and_modify(|s| *s += 0.6).or_insert(0.6);
        }
    }
    Ok(())
}

pub(super) fn list_entity_alias_candidates_sync(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<(EntitySummary, EntitySummary)>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, canonical_name, kind, name_embedding, mention_count
             FROM entities
             ORDER BY mention_count DESC, id ASC
             LIMIT 256",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare entity alias candidates: {err}")))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<Vec<u8>>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query entity alias candidates: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect entity alias candidates: {err}")))?;
    drop(stmt);

    let mut alias_stmt = conn
        .prepare("SELECT raw_alias FROM entity_aliases WHERE entity_id = ?1 ORDER BY raw_alias ASC")
        .map_err(|err| MemoryError::Storage(format!("prepare entity alias lookup: {err}")))?;
    let mut entries = Vec::with_capacity(rows.len());
    for (id, canonical_name, kind, emb_blob, mentions_raw) in rows {
        let aliases: Vec<String> = alias_stmt
            .query_map(params![id], |r| r.get(0))
            .map_err(|err| MemoryError::Storage(format!("query entity aliases: {err}")))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|err| MemoryError::Storage(format!("collect entity aliases: {err}")))?;
        let tokens: BTreeSet<String> = extract_tokens(&canonical_name).into_iter().collect();
        let vec = emb_blob.as_deref().and_then(decode_f32_le);
        let summary = EntitySummary {
            id,
            canonical_name,
            kind,
            aliases,
            mention_count: u64::try_from(mentions_raw).unwrap_or(0),
        };
        entries.push((summary, tokens, vec));
    }

    let mut pairs = Vec::new();
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            let (a, tok_a, vec_a) = &entries[i];
            let (b, tok_b, vec_b) = &entries[j];
            // Never auto-pair entities of different `kind`.
            if !a.kind.eq_ignore_ascii_case(&b.kind) {
                continue;
            }
            if entities_look_related(a, tok_a, vec_a.as_deref(), b, tok_b, vec_b.as_deref()) {
                pairs.push((a.clone(), b.clone()));
                if pairs.len() >= limit {
                    return Ok(pairs);
                }
            }
        }
    }
    Ok(pairs)
}

pub(super) fn merge_entity_into_tx(
    tx: &Transaction<'_>,
    canonical_id: &str,
    duplicate_id: &str,
) -> Result<bool> {
    if canonical_id == duplicate_id {
        return Ok(false);
    }
    let keep: Option<(String, i64)> = tx
        .query_row(
            "SELECT kind, mention_count FROM entities WHERE id = ?1",
            params![canonical_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("lookup canonical entity: {err}")))?;
    let dup: Option<(String, i64, i64)> = tx
        .query_row(
            "SELECT kind, mention_count, last_seen_ms FROM entities WHERE id = ?1",
            params![duplicate_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("lookup duplicate entity: {err}")))?;

    let (Some((keep_kind, _)), Some((dup_kind, dup_mentions, dup_last_seen))) = (keep, dup) else {
        return Ok(false);
    };
    if !keep_kind.eq_ignore_ascii_case(&dup_kind) {
        return Ok(false);
    }

    tx.execute(
        "UPDATE entity_aliases SET entity_id = ?1 WHERE entity_id = ?2",
        params![canonical_id, duplicate_id],
    )
    .map_err(|err| MemoryError::Storage(format!("rebind entity_aliases: {err}")))?;

    tx.execute(
        "INSERT OR IGNORE INTO memory_entities(memory_id, entity_id)
         SELECT memory_id, ?1 FROM memory_entities WHERE entity_id = ?2",
        params![canonical_id, duplicate_id],
    )
    .map_err(|err| MemoryError::Storage(format!("rebind memory_entities: {err}")))?;

    tx.execute(
        "DELETE FROM memory_entities WHERE entity_id = ?1",
        params![duplicate_id],
    )
    .map_err(|err| MemoryError::Storage(format!("cleanup duplicate memory_entities: {err}")))?;

    tx.execute(
        "UPDATE entities
         SET mention_count = mention_count + ?1,
             last_seen_ms = MAX(last_seen_ms, ?2)
         WHERE id = ?3",
        params![dup_mentions, dup_last_seen, canonical_id],
    )
    .map_err(|err| MemoryError::Storage(format!("update canonical entity mentions: {err}")))?;

    tx.execute("DELETE FROM entities WHERE id = ?1", params![duplicate_id])
        .map_err(|err| MemoryError::Storage(format!("delete merged duplicate entity: {err}")))?;

    Ok(true)
}

pub(super) fn find_observation_clusters_sync(
    conn: &Connection,
    min_items: usize,
    max_clusters: usize,
) -> Result<Vec<ObservationCluster>> {
    if min_items < 2 || max_clusters == 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS}
         FROM memories m
         WHERE m.valid_to_ms IS NULL
           AND m.kind != 'observation'
           AND NOT EXISTS (
               SELECT 1
               FROM memory_edges e
               JOIN memories obs ON obs.id = e.src_id
               WHERE e.dst_id = m.id
                 AND obs.kind = 'observation'
                 AND obs.valid_to_ms IS NULL
           )
         ORDER BY m.ingested_at_ms DESC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare unconsolidated memories: {err}")))?;
    let active_mems: Vec<MemoryRecord> = stmt
        .query_map([], decode_memory_row)
        .map_err(|err| MemoryError::Storage(format!("query unconsolidated memories: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect unconsolidated memories: {err}")))?;
    drop(stmt);

    let mem_by_id: HashMap<String, MemoryRecord> = active_mems
        .iter()
        .map(|m| (m.id.clone(), m.clone()))
        .collect();
    if mem_by_id.is_empty() {
        return Ok(Vec::new());
    }

    let raw_clusters = collect_raw_observation_clusters(conn, &active_mems, &mem_by_id, min_items)?;
    let mut claimed: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for cluster in raw_clusters {
        let remaining: Vec<MemoryRecord> = cluster
            .memory_ids
            .into_iter()
            .filter(|id| !claimed.contains(id))
            .filter_map(|id| mem_by_id.get(&id).cloned())
            .collect();
        if remaining.len() < min_items {
            continue;
        }
        for mem in &remaining {
            claimed.insert(mem.id.clone());
        }
        out.push(ObservationCluster {
            bank: cluster.bank,
            cluster_kind: cluster.cluster_kind,
            cluster_key: cluster.cluster_key,
            memories: remaining,
        });
        if out.len() >= max_clusters {
            break;
        }
    }
    Ok(out)
}

struct RawCluster {
    bank: String,
    cluster_kind: String,
    cluster_key: String,
    memory_ids: Vec<String>,
}

fn collect_raw_observation_clusters(
    conn: &Connection,
    active_mems: &[MemoryRecord],
    mem_by_id: &HashMap<String, MemoryRecord>,
    min_items: usize,
) -> Result<Vec<RawCluster>> {
    let mut entity_groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut ent_stmt = conn
        .prepare(
            "SELECT me.memory_id, e.canonical_name
             FROM memory_entities me
             JOIN entities e ON e.id = me.entity_id",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare cluster entities: {err}")))?;
    let ent_rows = ent_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|err| MemoryError::Storage(format!("query cluster entities: {err}")))?;
    for row in ent_rows {
        let (mem_id, ent_name) =
            row.map_err(|err| MemoryError::Storage(format!("read cluster entity row: {err}")))?;
        if let Some(mem) = mem_by_id.get(&mem_id) {
            entity_groups
                .entry((mem.bank.clone(), ent_name))
                .or_default()
                .push(mem_id);
        }
    }

    let mut tag_groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for mem in active_mems {
        for tag in &mem.tags {
            let norm = tag.trim().to_ascii_lowercase();
            if !norm.is_empty() {
                tag_groups
                    .entry((mem.bank.clone(), norm))
                    .or_default()
                    .push(mem.id.clone());
            }
        }
    }

    let mut raw_clusters = Vec::new();
    for ((bank, key), ids) in entity_groups {
        let unique = dedup_ids(ids);
        if unique.len() >= min_items {
            raw_clusters.push(RawCluster {
                bank,
                cluster_kind: "entity".to_owned(),
                cluster_key: key,
                memory_ids: unique,
            });
        }
    }
    for ((bank, key), ids) in tag_groups {
        let unique = dedup_ids(ids);
        if unique.len() >= min_items {
            raw_clusters.push(RawCluster {
                bank,
                cluster_kind: "tag".to_owned(),
                cluster_key: key,
                memory_ids: unique,
            });
        }
    }

    raw_clusters.sort_by(|a, b| {
        b.memory_ids
            .len()
            .cmp(&a.memory_ids.len())
            .then_with(|| a.bank.cmp(&b.bank))
            .then_with(|| a.cluster_key.cmp(&b.cluster_key))
    });
    Ok(raw_clusters)
}

pub(super) fn propagate_observation_provenance_tx(
    tx: &Transaction<'_>,
    obs_id: &str,
    source_memory_ids: &[String],
    now_ms: i64,
) -> Result<Vec<(String, String)>> {
    let mut linked_edges = Vec::new();
    for src_id in source_memory_ids {
        if src_id == obs_id {
            continue;
        }
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO memory_edges(src_id, dst_id, edge_kind, weight, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    obs_id,
                    src_id,
                    EdgeKind::Semantic.as_str(),
                    f64::from(OBSERVATION_PROVENANCE_WEIGHT),
                    now_ms,
                ],
            )
            .map_err(|err| MemoryError::Storage(format!("link observation provenance edge: {err}")))?;
        if inserted > 0 {
            linked_edges.push((obs_id.to_owned(), src_id.clone()));
        }

        // Propagate episode evidence from `memory_evidence` and direct `memories.episode_id`.
        tx.execute(
            "INSERT OR IGNORE INTO memory_evidence(memory_id, episode_id)
             SELECT ?1, episode_id FROM memory_evidence WHERE memory_id = ?2",
            params![obs_id, src_id],
        )
        .map_err(|err| {
            MemoryError::Storage(format!("propagate observation evidence table: {err}"))
        })?;
        tx.execute(
            "INSERT OR IGNORE INTO memory_evidence(memory_id, episode_id)
             SELECT ?1, episode_id FROM memories WHERE id = ?2 AND episode_id IS NOT NULL",
            params![obs_id, src_id],
        )
        .map_err(|err| {
            MemoryError::Storage(format!("propagate observation direct episode: {err}"))
        })?;
    }
    Ok(linked_edges)
}

pub(super) fn list_memories_for_bank_pattern_sync(
    conn: &Connection,
    bank_pattern: &str,
    include_historical: bool,
    limit: usize,
) -> Result<Vec<MemoryRecord>> {
    let active_clause = if include_historical {
        ""
    } else {
        "WHERE m.valid_to_ms IS NULL"
    };
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS}
         FROM memories m
         {active_clause}
         ORDER BY
            CASE m.kind WHEN 'observation' THEN 0 ELSE 1 END ASC,
            CASE m.origin WHEN 'explicit' THEN 0 ELSE 1 END ASC,
            m.confidence DESC,
            m.access_count DESC,
            m.ingested_at_ms DESC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare bank_pattern memories: {err}")))?;
    let rows = stmt
        .query_map([], decode_memory_row)
        .map_err(|err| MemoryError::Storage(format!("query bank_pattern memories: {err}")))?;
    let mut out = Vec::new();
    for row in rows {
        let rec =
            row.map_err(|err| MemoryError::Storage(format!("read bank_pattern memory: {err}")))?;
        if bank_pattern_matches(bank_pattern, &rec.bank) {
            out.push(rec);
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

fn decode_mental_model_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MentalModelRecord> {
    let exposure_str: String = row.get(2)?;
    let source_ids_json: String = row.get(6)?;
    let dirty_int: i64 = row.get(7)?;
    Ok(MentalModelRecord {
        slug: row.get(0)?,
        bank_pattern: row.get(1)?,
        exposure: parse_exposure(&exposure_str),
        query_prompt: row.get(3)?,
        compiled_md: row.get(4)?,
        content_sha256: row.get(5)?,
        source_ids: serde_json::from_str(&source_ids_json).unwrap_or_default(),
        dirty: dirty_int != 0,
        updated_at_ms: row.get(8)?,
    })
}

fn entities_look_related(
    a: &EntitySummary,
    tok_a: &BTreeSet<String>,
    vec_a: Option<&[f32]>,
    b: &EntitySummary,
    tok_b: &BTreeSet<String>,
    vec_b: Option<&[f32]>,
) -> bool {
    let norm_a = a.canonical_name.to_ascii_lowercase();
    let norm_b = b.canonical_name.to_ascii_lowercase();
    if norm_a.len() >= 3
        && norm_b.len() >= 3
        && (norm_a.contains(&norm_b) || norm_b.contains(&norm_a))
    {
        return true;
    }
    let overlap = tok_a.intersection(tok_b).count();
    let min_len = tok_a.len().min(tok_b.len());
    if min_len > 0 && overlap * 2 >= min_len && overlap >= 1 {
        return true;
    }
    vec_a
        .zip(vec_b)
        .is_some_and(|(va, vb)| dot_product(va, vb) >= ENTITY_MERGE_VECTOR_THRESHOLD)
}

fn dedup_ids(ids: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for id in ids {
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    out
}

const fn exposure_as_str(exposure: AgentExposure) -> &'static str {
    match exposure {
        AgentExposure::Foreground => "foreground",
        AgentExposure::Bot => "bot",
        AgentExposure::Both => "both",
    }
}

fn parse_exposure(raw: &str) -> AgentExposure {
    match raw.trim().to_ascii_lowercase().as_str() {
        "foreground" => AgentExposure::Foreground,
        "bot" => AgentExposure::Bot,
        _ => AgentExposure::Both,
    }
}
