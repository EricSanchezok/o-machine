// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Focused SQLite Cold Path (`Dreamer`) & Markdown export query helpers supporting
//! [`crate::backend::SqliteBackend`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::RwLock;

use proto::AgentExposure;
use proto::runtime::{MAX_SLOT_BYTES_PER_EXTENSION, MAX_SLOTS_PER_EXTENSION, StaticSlot};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use crate::backend::cache::VectorCache;
use crate::backend::sqlite::{
    MEMORY_SELECT_COLS, append_bank_pattern_sql, decode_memory_row, load_memories_by_ids_sync,
    looks_like_state_change,
};
use crate::backend::tokenize::{
    build_fts_match_query, extract_query_tokens, extract_tokens, lexical_term_coverage,
};
use crate::backend::{
    CommitMentalModelOutcome, MAX_ITEMS_PER_CLUSTER, MentalModelSlotAction, ObservationCluster,
    SetMentalModelOutcome, UpsertMentalModelOutcome, VersionedMentalModel, is_hub_entity,
};
use crate::bank::validate_bank_pattern;
use crate::contract::{
    DEFAULT_MENTAL_MODEL_SLOT_BYTES, EdgeKind, EntitySummary, MAX_MENTAL_MODEL_PROMPT_BYTES,
    MIN_MENTAL_MODEL_SLOT_BYTES, MemoryError, MemoryModelSetRequest, MemoryOrigin, MemoryRecord,
    MentalModelRecord, Result, validate_mental_model_slug,
};
use crate::dream::clamp_markdown_bytes;
use crate::embed::DEFAULT_E5_SEMANTIC_EDGE_SIM;
use crate::util::sha256_hex;

const CONFLICT_VECTOR_THRESHOLD: f32 = DEFAULT_E5_SEMANTIC_EDGE_SIM;
const CONFLICT_MIN_LEXICAL_COVERAGE: f32 = 0.25;
const CONFLICT_ENTITY_LEXICAL_FLOOR: f32 = 0.15;
const CONFLICT_ENTITY_TIEBREAK_BOOST: f32 = 0.15;
const OBSERVATION_PROVENANCE_WEIGHT: f32 = 0.90;
const META_KEY_REJECTED_ENTITY_PAIRS: &str = "dream_rejected_entity_pairs";
const MAX_REJECTED_ENTITY_PAIRS: usize = 4_096;

const MENTAL_MODEL_SELECT_COLS: &str = "slug, bank_pattern, exposure, query_prompt, max_bytes, compiled_md, content_sha256, source_ids_json, dirty, updated_at_ms, revision";

pub(super) fn list_mental_models_sync(conn: &Connection) -> Result<Vec<MentalModelRecord>> {
    Ok(list_mental_models_with_revision_sync(conn)?
        .into_iter()
        .map(|entry| entry.model)
        .collect())
}

pub(super) fn list_mental_models_with_revision_sync(
    conn: &Connection,
) -> Result<Vec<VersionedMentalModel>> {
    let sql = format!(
        "SELECT {MENTAL_MODEL_SELECT_COLS}
         FROM mental_models
         ORDER BY slug ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare list_mental_models: {err}")))?;
    let rows = stmt
        .query_map([], decode_versioned_mental_model_row)
        .map_err(|err| MemoryError::Storage(format!("query list_mental_models: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect list_mental_models: {err}")))?;
    Ok(rows)
}

pub(super) fn get_mental_model_sync(
    conn: &Connection,
    slug: &str,
) -> Result<Option<MentalModelRecord>> {
    Ok(get_mental_model_with_revision_sync(conn, slug)?.map(|entry| entry.model))
}

pub(super) fn get_mental_model_with_revision_sync(
    conn: &Connection,
    slug: &str,
) -> Result<Option<VersionedMentalModel>> {
    let sql = format!(
        "SELECT {MENTAL_MODEL_SELECT_COLS}
         FROM mental_models
         WHERE slug = ?1"
    );
    conn.query_row(&sql, params![slug], decode_versioned_mental_model_row)
        .optional()
        .map_err(|err| MemoryError::Storage(format!("get mental_model '{slug}': {err}")))
}

/// Updates an existing mental model row in-place without resurrecting deleted rows.
pub(super) fn save_mental_model_tx(tx: &Transaction<'_>, model: &MentalModelRecord) -> Result<()> {
    let source_ids_json = serde_json::to_string(&model.source_ids)
        .map_err(|err| MemoryError::Storage(format!("serialize mental_model source_ids: {err}")))?;
    let max_bytes = i64::try_from(model.max_bytes).unwrap_or(i64::MAX);
    tx.execute(
        "UPDATE mental_models
         SET bank_pattern = ?2,
             exposure = ?3,
             query_prompt = ?4,
             max_bytes = ?5,
             compiled_md = ?6,
             content_sha256 = ?7,
             source_ids_json = ?8,
             dirty = ?9,
             updated_at_ms = ?10,
             revision = revision + 1
         WHERE slug = ?1",
        params![
            model.slug,
            model.bank_pattern,
            exposure_as_str(model.exposure),
            model.query_prompt,
            max_bytes,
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

pub(super) fn commit_mental_model_compilation_tx(
    tx: &Transaction<'_>,
    model: &MentalModelRecord,
    expected_revision: u64,
) -> Result<CommitMentalModelOutcome> {
    let source_ids_json = serde_json::to_string(&model.source_ids)
        .map_err(|err| MemoryError::Storage(format!("serialize mental_model source_ids: {err}")))?;
    let max_bytes = i64::try_from(model.max_bytes).unwrap_or(i64::MAX);
    let expected_rev_i64 = i64::try_from(expected_revision).unwrap_or(i64::MAX);
    let updated = tx
        .execute(
            "UPDATE mental_models
             SET compiled_md = ?2,
                 content_sha256 = ?3,
                 source_ids_json = ?4,
                 dirty = 0,
                 updated_at_ms = ?5,
                 revision = revision + 1
             WHERE slug = ?1
               AND revision = ?6
               AND bank_pattern = ?7
               AND exposure = ?8
               AND query_prompt = ?9
               AND max_bytes = ?10",
            params![
                model.slug,
                model.compiled_md,
                model.content_sha256,
                source_ids_json,
                model.updated_at_ms,
                expected_rev_i64,
                model.bank_pattern,
                exposure_as_str(model.exposure),
                model.query_prompt,
                max_bytes,
            ],
        )
        .map_err(|err| {
            MemoryError::Storage(format!(
                "commit compiled mental_model '{}': {err}",
                model.slug
            ))
        })?;
    if updated == 0 {
        Ok(CommitMentalModelOutcome::Stale)
    } else {
        Ok(CommitMentalModelOutcome::Committed {
            new_revision: expected_revision.saturating_add(1),
        })
    }
}

pub(super) fn clear_mental_model_dirty_if_revision_tx(
    tx: &Transaction<'_>,
    slug: &str,
    expected_revision: u64,
) -> Result<bool> {
    let expected_rev_i64 = i64::try_from(expected_revision).unwrap_or(i64::MAX);
    let updated = tx
        .execute(
            "UPDATE mental_models
             SET dirty = 0, revision = revision + 1
             WHERE slug = ?1 AND revision = ?2",
            params![slug, expected_rev_i64],
        )
        .map_err(|err| {
            MemoryError::Storage(format!("clear dirty flag on mental_model '{slug}': {err}"))
        })?;
    Ok(updated > 0)
}

pub(super) fn mark_mental_model_dirty_if_revision_tx(
    tx: &Transaction<'_>,
    slug: &str,
    expected_revision: u64,
) -> Result<bool> {
    let expected_rev_i64 = i64::try_from(expected_revision).unwrap_or(i64::MAX);
    let updated = tx
        .execute(
            "UPDATE mental_models
             SET dirty = 1, revision = revision + 1
             WHERE slug = ?1 AND revision = ?2",
            params![slug, expected_rev_i64],
        )
        .map_err(|err| {
            MemoryError::Storage(format!(
                "re-mark dirty flag on mental_model '{slug}': {err}"
            ))
        })?;
    Ok(updated > 0)
}

struct QuotaCheckOutcome {
    created: bool,
    reserved_slot_bytes: usize,
}

fn validate_mental_model_inputs(
    slug: &str,
    bank_pattern: &str,
    query_prompt: &str,
    max_bytes: usize,
    host_slot_quota: usize,
) -> Result<String> {
    validate_mental_model_slug(slug)?;
    validate_bank_pattern(bank_pattern)?;
    let trimmed_prompt = query_prompt.trim();
    if trimmed_prompt.is_empty() || trimmed_prompt.len() > MAX_MENTAL_MODEL_PROMPT_BYTES {
        return Err(MemoryError::InvalidArgument(format!(
            "mental model 'query_prompt' must be 1..={MAX_MENTAL_MODEL_PROMPT_BYTES} non-whitespace UTF-8 bytes"
        )));
    }
    let effective_limit =
        host_slot_quota.clamp(MIN_MENTAL_MODEL_SLOT_BYTES, MAX_SLOT_BYTES_PER_EXTENSION);
    if !(MIN_MENTAL_MODEL_SLOT_BYTES..=effective_limit).contains(&max_bytes) {
        let host_note = if effective_limit < MAX_SLOT_BYTES_PER_EXTENSION {
            format!(
                " (connected oms host enforces legacy {effective_limit}-byte StaticSlot quota; upgrade oms to unlock {MAX_SLOT_BYTES_PER_EXTENSION} bytes)"
            )
        } else {
            String::new()
        };
        return Err(MemoryError::InvalidArgument(format!(
            "mental model 'max_bytes' ({max_bytes}) must be within {MIN_MENTAL_MODEL_SLOT_BYTES}..={effective_limit}{host_note}"
        )));
    }
    Ok(trimmed_prompt.to_owned())
}

fn validate_mental_model_quota_tx(
    tx: &Transaction<'_>,
    slug: &str,
    max_bytes: usize,
    host_slot_quota: usize,
) -> Result<QuotaCheckOutcome> {
    let mut existing: HashMap<String, usize> = HashMap::new();
    {
        let mut stmt = tx
            .prepare("SELECT slug, max_bytes FROM mental_models")
            .map_err(|err| {
                MemoryError::Storage(format!("prepare mental_model quota scan: {err}"))
            })?;
        let rows = stmt
            .query_map([], |r| {
                let row_slug: String = r.get(0)?;
                let raw_bytes: i64 = r.get(1)?;
                Ok((row_slug, usize::try_from(raw_bytes).unwrap_or(0)))
            })
            .map_err(|err| MemoryError::Storage(format!("query mental_model quota scan: {err}")))?;
        for row in rows {
            let (row_slug, bytes) = row.map_err(|err| {
                MemoryError::Storage(format!("read mental_model quota row: {err}"))
            })?;
            existing.insert(row_slug, bytes);
        }
    }

    let prev_bytes = existing.get(slug).copied();
    let created = prev_bytes.is_none();
    let next_count = existing.len().saturating_add(usize::from(created));
    if next_count > MAX_SLOTS_PER_EXTENSION {
        return Err(MemoryError::InvalidArgument(format!(
            "standing mental models ({next_count}) would exceed kernel quota of {MAX_SLOTS_PER_EXTENSION} slots"
        )));
    }
    let other_bytes: usize = existing
        .iter()
        .filter(|(row_slug, _)| row_slug.as_str() != slug)
        .map(|(_, bytes)| *bytes)
        .sum();
    let reserved_slot_bytes = other_bytes.saturating_add(max_bytes);
    let effective_limit =
        host_slot_quota.clamp(MIN_MENTAL_MODEL_SLOT_BYTES, MAX_SLOT_BYTES_PER_EXTENSION);
    let strictly_shrinking_legacy = prev_bytes.is_some_and(|prev| max_bytes < prev)
        && reserved_slot_bytes <= MAX_SLOT_BYTES_PER_EXTENSION;
    if reserved_slot_bytes > effective_limit && !strictly_shrinking_legacy {
        let host_note = if effective_limit < MAX_SLOT_BYTES_PER_EXTENSION {
            format!(
                "; connected oms host enforces legacy {effective_limit}-byte quota — upgrade oms for {MAX_SLOT_BYTES_PER_EXTENSION} bytes, or shrink/delete models to fit within {effective_limit} bytes"
            )
        } else {
            "; shrink another model's max_bytes or delete an unused model first".to_owned()
        };
        return Err(MemoryError::InvalidArgument(format!(
            "total reserved mental model budget ({reserved_slot_bytes} bytes) exceeds extension StaticSlot quota of {effective_limit} bytes (other models reserve {other_bytes} bytes{host_note})"
        )));
    }

    Ok(QuotaCheckOutcome {
        created,
        reserved_slot_bytes,
    })
}

fn persist_upserted_mental_model_tx(
    tx: &Transaction<'_>,
    model: &MentalModelRecord,
    created: bool,
    prev_revision: u64,
) -> Result<u64> {
    let source_ids_json = serde_json::to_string(&model.source_ids)
        .map_err(|err| MemoryError::Storage(format!("serialize mental_model source_ids: {err}")))?;
    let max_bytes = i64::try_from(model.max_bytes).unwrap_or(i64::MAX);
    if created {
        tx.execute(
            "INSERT INTO mental_models
                (slug, bank_pattern, exposure, query_prompt, max_bytes, compiled_md, content_sha256, source_ids_json, dirty, updated_at_ms, revision)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)",
            params![
                model.slug,
                model.bank_pattern,
                exposure_as_str(model.exposure),
                model.query_prompt,
                max_bytes,
                model.compiled_md,
                model.content_sha256,
                source_ids_json,
                i64::from(model.dirty),
                model.updated_at_ms,
            ],
        )
        .map_err(|err| {
            MemoryError::Storage(format!("insert mental_model '{}': {err}", model.slug))
        })?;
        Ok(0)
    } else {
        save_mental_model_tx(tx, model)?;
        Ok(prev_revision.saturating_add(1))
    }
}

pub(super) fn upsert_mental_model_tx(
    tx: &Transaction<'_>,
    model: &MentalModelRecord,
) -> Result<UpsertMentalModelOutcome> {
    let trimmed_prompt = validate_mental_model_inputs(
        &model.slug,
        &model.bank_pattern,
        &model.query_prompt,
        model.max_bytes,
        MAX_SLOT_BYTES_PER_EXTENSION,
    )?;
    let quota = validate_mental_model_quota_tx(
        tx,
        &model.slug,
        model.max_bytes,
        MAX_SLOT_BYTES_PER_EXTENSION,
    )?;
    let prev_revision =
        get_mental_model_with_revision_sync(tx, &model.slug)?.map_or(0, |entry| entry.revision);
    let normalized = MentalModelRecord {
        query_prompt: trimmed_prompt,
        ..model.clone()
    };
    let _ = persist_upserted_mental_model_tx(tx, &normalized, quota.created, prev_revision)?;
    Ok(UpsertMentalModelOutcome {
        model: normalized,
        created: quota.created,
        reserved_slot_bytes: quota.reserved_slot_bytes,
    })
}

pub(super) fn set_mental_model_tx(
    tx: &Transaction<'_>,
    req: &MemoryModelSetRequest,
    host_slot_quota: usize,
) -> Result<SetMentalModelOutcome> {
    let slug = req.slug.trim().to_owned();
    validate_mental_model_slug(&slug)?;

    let existing_entry = get_mental_model_with_revision_sync(tx, &slug)?;
    let existing = existing_entry.as_ref().map(|entry| &entry.model);

    let bank_pattern = match req.bank_pattern.as_deref() {
        Some(pat) => pat.trim().to_owned(),
        None => existing.map(|m| m.bank_pattern.clone()).ok_or_else(|| {
            MemoryError::InvalidArgument(
                "missing required field 'bank_pattern' when creating a new mental model".to_owned(),
            )
        })?,
    };
    let raw_prompt = match req.query_prompt.as_deref() {
        Some(prompt) => prompt.to_owned(),
        None => existing.map(|m| m.query_prompt.clone()).ok_or_else(|| {
            MemoryError::InvalidArgument(
                "missing required field 'query_prompt' when creating a new mental model".to_owned(),
            )
        })?,
    };
    let exposure = req
        .exposure
        .or_else(|| existing.map(|m| m.exposure))
        .unwrap_or(AgentExposure::Foreground);
    let max_bytes = req
        .max_bytes
        .or_else(|| existing.map(|m| m.max_bytes))
        .unwrap_or(DEFAULT_MENTAL_MODEL_SLOT_BYTES);

    let query_prompt = validate_mental_model_inputs(
        &slug,
        &bank_pattern,
        &raw_prompt,
        max_bytes,
        host_slot_quota,
    )?;
    let quota = validate_mental_model_quota_tx(tx, &slug, max_bytes, host_slot_quota)?;
    let (candidate, slot_action) = build_model_set_transition(
        slug,
        bank_pattern,
        exposure,
        query_prompt,
        max_bytes,
        existing,
    );
    let prev_revision = existing_entry.as_ref().map_or(0, |entry| entry.revision);
    let revision = persist_upserted_mental_model_tx(tx, &candidate, quota.created, prev_revision)?;

    Ok(SetMentalModelOutcome {
        model: candidate,
        revision,
        created: quota.created,
        reserved_slot_bytes: quota.reserved_slot_bytes,
        slot_action,
    })
}

fn build_model_set_transition(
    slug: String,
    bank_pattern: String,
    exposure: AgentExposure,
    query_prompt: String,
    max_bytes: usize,
    existing: Option<&MentalModelRecord>,
) -> (MentalModelRecord, MentalModelSlotAction) {
    let Some(prev) = existing else {
        return (
            MentalModelRecord {
                slug,
                bank_pattern,
                exposure,
                query_prompt,
                max_bytes,
                compiled_md: String::new(),
                content_sha256: String::new(),
                source_ids: Vec::new(),
                dirty: true,
                updated_at_ms: 0,
            },
            MentalModelSlotAction::None,
        );
    };

    let pattern_changed = prev.bank_pattern != bank_pattern;
    let exposure_changed = prev.exposure != exposure;
    let prompt_changed = prev.query_prompt != query_prompt;
    let budget_changed = prev.max_bytes != max_bytes;

    if pattern_changed {
        let action = if prev.compiled_md.is_empty() && prev.content_sha256.is_empty() {
            MentalModelSlotAction::None
        } else {
            MentalModelSlotAction::Delete
        };
        return (
            MentalModelRecord {
                slug,
                bank_pattern,
                exposure,
                query_prompt,
                max_bytes,
                compiled_md: String::new(),
                content_sha256: String::new(),
                source_ids: Vec::new(),
                dirty: true,
                updated_at_ms: 0,
            },
            action,
        );
    }

    if !prev.compiled_md.is_empty() && (exposure_changed || prev.compiled_md.len() > max_bytes) {
        let clamped = clamp_markdown_bytes(&prev.compiled_md, max_bytes);
        let is_empty = clamped.is_empty();
        let new_sha = if is_empty {
            String::new()
        } else {
            sha256_hex(clamped.as_bytes())
        };
        let action = if is_empty {
            MentalModelSlotAction::Delete
        } else {
            MentalModelSlotAction::Put(StaticSlot::new(&slug, &clamped).with_exposure(exposure))
        };
        return (
            MentalModelRecord {
                slug,
                bank_pattern,
                exposure,
                query_prompt,
                max_bytes,
                compiled_md: clamped,
                content_sha256: new_sha,
                source_ids: if is_empty {
                    Vec::new()
                } else {
                    prev.source_ids.clone()
                },
                dirty: prev.dirty || prompt_changed || budget_changed,
                updated_at_ms: if is_empty { 0 } else { prev.updated_at_ms },
            },
            action,
        );
    }

    (
        MentalModelRecord {
            slug,
            bank_pattern,
            exposure,
            query_prompt,
            max_bytes,
            compiled_md: prev.compiled_md.clone(),
            content_sha256: prev.content_sha256.clone(),
            source_ids: prev.source_ids.clone(),
            dirty: prev.dirty || prompt_changed || budget_changed,
            updated_at_ms: prev.updated_at_ms,
        },
        MentalModelSlotAction::None,
    )
}

pub(super) fn delete_mental_model_tx(tx: &Transaction<'_>, slug: &str) -> Result<bool> {
    let deleted = tx
        .execute("DELETE FROM mental_models WHERE slug = ?1", params![slug])
        .map_err(|err| MemoryError::Storage(format!("delete mental_model '{slug}': {err}")))?;
    Ok(deleted > 0)
}

pub(super) fn list_recent_memories_since_sync(
    conn: &Connection,
    since_ingested_ms: i64,
    since_id: &str,
    limit: usize,
) -> Result<Vec<MemoryRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS}
         FROM memories m
         WHERE m.valid_to_ms IS NULL
           AND m.kind != 'observation'
           AND (m.ingested_at_ms > ?1 OR (m.ingested_at_ms = ?1 AND m.id > ?2))
         ORDER BY m.ingested_at_ms ASC, m.id ASC
         LIMIT ?3"
    );
    let mut stmt = conn.prepare(&sql).map_err(|err| {
        MemoryError::Storage(format!("prepare list_recent_memories_since: {err}"))
    })?;
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt
        .query_map(
            params![since_ingested_ms, since_id, limit_i64],
            decode_memory_row,
        )
        .map_err(|err| MemoryError::Storage(format!("query list_recent_memories_since: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| {
            MemoryError::Storage(format!("collect list_recent_memories_since: {err}"))
        })?;
    Ok(rows)
}

pub(super) fn find_conflict_candidates_sync(
    conn: &mut Connection,
    vector_cache: &RwLock<VectorCache>,
    target: &MemoryRecord,
    limit: usize,
) -> Result<Vec<MemoryRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let query_tokens = extract_query_tokens(&target.content);
    let mut scored: HashMap<String, f32> = HashMap::new();

    // 1. Primary gate when dense embeddings are present: calibrated same-bank vector similarity
    //    (`>= DEFAULT_E5_SEMANTIC_EDGE_SIM = 0.84`) plus lexical fallback strictly for older
    //    unembedded rows. Non-hub shared entities act strictly as a tie-break boost, never
    //    admitting semantically unrelated memories on entity overlap alone.
    let has_target_vec = score_vector_conflict_candidates(vector_cache, target, &mut scored);
    if has_target_vec {
        score_fts_conflict_candidates(conn, target, &query_tokens, true, &mut scored)?;
        if !scored.is_empty() {
            let non_hub_entity_peers = find_non_hub_entity_conflict_peers(conn, target)?;
            for peer_id in &non_hub_entity_peers {
                if let Some(score) = scored.get_mut(peer_id) {
                    *score += CONFLICT_ENTITY_TIEBREAK_BOOST;
                }
            }
        }
    } else {
        // 2. Embedder-disabled / offline fallback: require calibrated FTS lexical coverage, or a
        //    non-hub shared entity backed by lexical overlap or explicit state-change cues.
        let non_hub_entity_peers = find_non_hub_entity_conflict_peers(conn, target)?;
        score_fts_conflict_candidates(conn, target, &query_tokens, false, &mut scored)?;
        let target_state_change = looks_like_state_change(&target.content);
        let peer_records = if non_hub_entity_peers.is_empty() {
            Vec::new()
        } else {
            load_memories_by_ids_sync(conn, &non_hub_entity_peers)?
        };
        for rec in peer_records {
            if let Some(score) = scored.get_mut(&rec.id) {
                *score += CONFLICT_ENTITY_TIEBREAK_BOOST;
                continue;
            }
            let cov = lexical_term_coverage(&query_tokens, &rec.content);
            if cov >= CONFLICT_ENTITY_LEXICAL_FLOOR
                || target_state_change
                || query_tokens.len() <= 4
            {
                scored.insert(rec.id, 0.25 + cov * 0.5);
            }
        }
    }

    let mut ranked: Vec<(String, f32)> = scored.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(limit.saturating_mul(4).max(32));

    let ranked_ids: Vec<String> = ranked.iter().map(|(id, _)| id.clone()).collect();
    let by_id: HashMap<String, MemoryRecord> = load_memories_by_ids_sync(conn, &ranked_ids)?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();

    let mut out = Vec::with_capacity(limit);
    for (id, _) in ranked {
        let Some(rec) = by_id.get(&id) else {
            continue;
        };
        // Enforce strict total-order age bound, active status, bank, and kind invariants
        // (essential because VectorCache contains all active vectors regardless of age/kind).
        let strictly_older = rec.ingested_at_ms < target.ingested_at_ms
            || (rec.ingested_at_ms == target.ingested_at_ms && rec.id < target.id);
        if !strictly_older
            || !rec.is_active()
            || rec.bank != target.bank
            || rec.kind == crate::contract::MemoryKind::Observation
        {
            continue;
        }
        // Hard invariant: extracted memories NEVER supersede explicit memories.
        if target.origin == MemoryOrigin::Extracted && rec.origin == MemoryOrigin::Explicit {
            continue;
        }
        out.push(rec.clone());
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

fn find_non_hub_entity_conflict_peers(
    conn: &Connection,
    target: &MemoryRecord,
) -> Result<Vec<String>> {
    let total_active_raw: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM memories WHERE valid_to_ms IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(|err| {
            MemoryError::Storage(format!("count active memories for conflict: {err}"))
        })?;
    let total_active = usize::try_from(total_active_raw).unwrap_or(0);

    let mut target_ents_stmt = conn
        .prepare(
            "SELECT me.entity_id,
                    (SELECT COUNT(*)
                     FROM memory_entities me_all
                     JOIN memories m_all ON m_all.id = me_all.memory_id
                     WHERE me_all.entity_id = me.entity_id AND m_all.valid_to_ms IS NULL)
             FROM memory_entities me
             WHERE me.memory_id = ?1",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare target conflict entities: {err}")))?;
    let non_hub_entity_ids: Vec<String> = target_ents_stmt
        .query_map(params![target.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .map_err(|err| MemoryError::Storage(format!("query target conflict entities: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect target conflict entities: {err}")))?
        .into_iter()
        .filter(|(_, count)| !is_hub_entity(usize::try_from(*count).unwrap_or(0), total_active))
        .map(|(id, _)| id)
        .collect();
    drop(target_ents_stmt);

    if non_hub_entity_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut peers = BTreeSet::new();
    let mut peer_stmt = conn
        .prepare(
            "SELECT m2.id
             FROM memory_entities me2
             JOIN memories m2 ON m2.id = me2.memory_id
             WHERE me2.entity_id = ?1
               AND m2.bank = ?2
               AND m2.valid_to_ms IS NULL
               AND m2.kind != 'observation'
               AND (m2.ingested_at_ms < ?4 OR (m2.ingested_at_ms = ?4 AND m2.id < ?3))
             ORDER BY m2.ingested_at_ms DESC
             LIMIT 16",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare entity conflict peers: {err}")))?;
    for ent_id in non_hub_entity_ids {
        let rows = peer_stmt
            .query_map(
                params![ent_id, target.bank, target.id, target.ingested_at_ms],
                |r| r.get::<_, String>(0),
            )
            .map_err(|err| MemoryError::Storage(format!("query entity conflict peers: {err}")))?;
        for row in rows {
            peers.insert(row.map_err(|err| {
                MemoryError::Storage(format!("read entity conflict peer: {err}"))
            })?);
        }
    }
    Ok(peers.into_iter().collect())
}

fn score_vector_conflict_candidates(
    vector_cache: &RwLock<VectorCache>,
    target: &MemoryRecord,
    scored: &mut HashMap<String, f32>,
) -> bool {
    let guard = vector_cache
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(target_vec) = guard.get_vector(&target.id).map(<[f32]>::to_vec) else {
        return false;
    };
    let hits = guard.search(
        &target_vec,
        |bank| bank == target.bank,
        CONFLICT_VECTOR_THRESHOLD,
        32,
    );
    for (cand_id, sim) in hits {
        if cand_id != target.id {
            scored
                .entry(cand_id)
                .and_modify(|s| *s = s.max(sim))
                .or_insert(sim);
        }
    }
    true
}

fn score_fts_conflict_candidates(
    conn: &Connection,
    target: &MemoryRecord,
    query_tokens: &[String],
    unembedded_only: bool,
    scored: &mut HashMap<String, f32>,
) -> Result<()> {
    let Some(fts_query) = build_fts_match_query(&target.content) else {
        return Ok(());
    };
    let emb_clause = if unembedded_only {
        "AND m.embedding IS NULL"
    } else {
        ""
    };
    let sql = format!(
        "SELECT f.memory_id, m.content
         FROM memories_fts f
         JOIN memories m ON m.id = f.memory_id
         WHERE memories_fts MATCH ?1
           AND m.bank = ?2
           AND m.valid_to_ms IS NULL
           AND m.kind != 'observation'
           {emb_clause}
           AND (m.ingested_at_ms < ?4 OR (m.ingested_at_ms = ?4 AND m.id < ?3))
         ORDER BY bm25(memories_fts) ASC
         LIMIT 16"
    );
    let mut fts_stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare fts conflict candidates: {err}")))?;
    if let Ok(rows) = fts_stmt.query_map(
        params![fts_query, target.bank, target.id, target.ingested_at_ms],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ) {
        for (id, content) in rows.flatten() {
            let coverage = lexical_term_coverage(query_tokens, &content);
            if coverage >= CONFLICT_MIN_LEXICAL_COVERAGE {
                let score = if unembedded_only {
                    0.80 + coverage * 0.20
                } else {
                    coverage
                };
                scored
                    .entry(id)
                    .and_modify(|s| *s = s.max(score))
                    .or_insert(score);
            }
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
    let rejected = load_rejected_entity_pairs(conn)?;

    let mut stmt = conn
        .prepare(
            "SELECT e.id, e.canonical_name, e.kind, e.mention_count
             FROM entities e
             WHERE EXISTS (
                 SELECT 1 FROM memory_entities me
                 JOIN memories m ON m.id = me.memory_id
                 WHERE me.entity_id = e.id AND m.valid_to_ms IS NULL
             )
             ORDER BY e.mention_count DESC, e.id ASC
             LIMIT 256",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare entity alias candidates: {err}")))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query entity alias candidates: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect entity alias candidates: {err}")))?;
    drop(stmt);

    let aliases_by_entity = load_all_entity_aliases(conn)?;
    let mut entries = Vec::with_capacity(rows.len());
    for (id, canonical_name, kind, mentions_raw) in rows {
        let aliases = aliases_by_entity.get(&id).cloned().unwrap_or_default();
        let tokens: BTreeSet<String> = extract_tokens(&canonical_name).into_iter().collect();
        let summary = EntitySummary {
            id,
            canonical_name,
            kind,
            aliases,
            mention_count: u64::try_from(mentions_raw).unwrap_or(0),
        };
        entries.push((summary, tokens));
    }

    let mut pairs = Vec::new();
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            let (a, tok_a) = &entries[i];
            let (b, tok_b) = &entries[j];
            // Never auto-pair entities of different `kind`.
            if !a.kind.eq_ignore_ascii_case(&b.kind) {
                continue;
            }
            if rejected.contains(&canonical_pair_key(&a.id, &b.id)) {
                continue;
            }
            if entities_look_related(a, tok_a, b, tok_b) {
                pairs.push((a.clone(), b.clone()));
                if pairs.len() >= limit {
                    return Ok(pairs);
                }
            }
        }
    }
    Ok(pairs)
}

pub(super) fn record_rejected_entity_pairs_tx(
    tx: &Transaction<'_>,
    pairs: &[(String, String)],
) -> Result<()> {
    if pairs.is_empty() {
        return Ok(());
    }
    let mut existing = load_rejected_entity_pairs(tx)?;
    for (a, b) in pairs {
        if a != b {
            existing.insert(canonical_pair_key(a, b));
        }
    }
    // Prune pairs referencing deleted/merged entities and bound persisted cardinality.
    let mut live_stmt = tx
        .prepare("SELECT id FROM entities")
        .map_err(|err| MemoryError::Storage(format!("prepare live entities: {err}")))?;
    let live_ids: HashSet<String> = live_stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|err| MemoryError::Storage(format!("query live entities: {err}")))?
        .collect::<std::result::Result<HashSet<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect live entities: {err}")))?;
    drop(live_stmt);

    let mut kept: Vec<String> = existing
        .into_iter()
        .filter(|pair| {
            pair.split_once('|')
                .is_some_and(|(a, b)| live_ids.contains(a) && live_ids.contains(b))
        })
        .collect();
    kept.sort();
    if kept.len() > MAX_REJECTED_ENTITY_PAIRS {
        kept.truncate(MAX_REJECTED_ENTITY_PAIRS);
    }
    let encoded = serde_json::to_string(&kept)
        .map_err(|err| MemoryError::Storage(format!("encode rejected entity pairs: {err}")))?;
    tx.execute(
        "INSERT INTO memory_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![META_KEY_REJECTED_ENTITY_PAIRS, encoded],
    )
    .map_err(|err| MemoryError::Storage(format!("save rejected entity pairs: {err}")))?;
    Ok(())
}

pub(super) fn merge_entity_into_tx(
    tx: &Transaction<'_>,
    canonical_id: &str,
    duplicate_id: &str,
) -> Result<Option<Vec<String>>> {
    if canonical_id == duplicate_id {
        return Ok(None);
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
        return Ok(None);
    };
    if !keep_kind.eq_ignore_ascii_case(&dup_kind) {
        return Ok(None);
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

    let mut alias_stmt = tx
        .prepare("SELECT raw_alias FROM entity_aliases WHERE entity_id = ?1")
        .map_err(|err| MemoryError::Storage(format!("prepare merged entity aliases: {err}")))?;
    let all_aliases: Vec<String> = alias_stmt
        .query_map(params![canonical_id], |r| r.get(0))
        .map_err(|err| MemoryError::Storage(format!("query merged entity aliases: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("collect merged entity aliases: {err}")))?;

    Ok(Some(all_aliases))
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
                 AND e.edge_kind = 'derived'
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
        let mut remaining: Vec<MemoryRecord> = cluster
            .memory_ids
            .into_iter()
            .filter(|id| !claimed.contains(id))
            .filter_map(|id| mem_by_id.get(&id).cloned())
            .collect();
        if remaining.len() < min_items {
            continue;
        }
        remaining.sort_by(|a, b| {
            b.ingested_at_ms
                .cmp(&a.ingested_at_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        remaining.truncate(MAX_ITEMS_PER_CLUSTER);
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

fn load_active_entity_counts(conn: &Connection) -> Result<(usize, HashMap<String, usize>)> {
    let total_active_raw: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM memories WHERE valid_to_ms IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(|err| {
            MemoryError::Storage(format!("count active memories for clusters: {err}"))
        })?;
    let total_active = usize::try_from(total_active_raw).unwrap_or(0);

    let mut stmt = conn
        .prepare(
            "SELECT me.entity_id, COUNT(*)
             FROM memory_entities me
             JOIN memories m ON m.id = me.memory_id
             WHERE m.valid_to_ms IS NULL
             GROUP BY me.entity_id",
        )
        .map_err(|err| {
            MemoryError::Storage(format!("prepare cluster entity active counts: {err}"))
        })?;
    let counts = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                usize::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query cluster entity active counts: {err}")))?
        .collect::<std::result::Result<HashMap<_, _>, _>>()
        .map_err(|err| {
            MemoryError::Storage(format!("collect cluster entity active counts: {err}"))
        })?;
    Ok((total_active, counts))
}

fn collect_raw_observation_clusters(
    conn: &Connection,
    active_mems: &[MemoryRecord],
    mem_by_id: &HashMap<String, MemoryRecord>,
    min_items: usize,
) -> Result<Vec<RawCluster>> {
    let (total_active, active_count_by_entity) = load_active_entity_counts(conn)?;
    let mut entity_groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut ent_stmt = conn
        .prepare(
            "SELECT me.memory_id, e.id, e.canonical_name
             FROM memory_entities me
             JOIN entities e ON e.id = me.entity_id",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare cluster entities: {err}")))?;
    let ent_rows = ent_stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|err| MemoryError::Storage(format!("query cluster entities: {err}")))?;
    for row in ent_rows {
        let (mem_id, ent_id, ent_name) =
            row.map_err(|err| MemoryError::Storage(format!("read cluster entity row: {err}")))?;
        let active_count = active_count_by_entity.get(&ent_id).copied().unwrap_or(0);
        if is_hub_entity(active_count, total_active) {
            continue;
        }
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
    let obs_active: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM memories WHERE id = ?1 AND valid_to_ms IS NULL",
            params![obs_id],
            |r| r.get(0),
        )
        .map_err(|err| MemoryError::Storage(format!("verify observation active: {err}")))?;
    if obs_active == 0 {
        return Ok(Vec::new());
    }
    let mut linked_edges = Vec::new();
    for src_id in source_memory_ids {
        if src_id == obs_id {
            continue;
        }
        let src_active: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE id = ?1 AND valid_to_ms IS NULL",
                params![src_id],
                |r| r.get(0),
            )
            .map_err(|err| MemoryError::Storage(format!("verify source memory active: {err}")))?;
        if src_active == 0 {
            continue;
        }
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO memory_edges(src_id, dst_id, edge_kind, weight, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    obs_id,
                    src_id,
                    EdgeKind::Derived.as_str(),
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
    fair_per_bank: bool,
    limit: usize,
) -> Result<Vec<MemoryRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut clauses: Vec<String> = Vec::new();
    let mut bound: Vec<rusqlite::types::Value> = Vec::new();
    if !include_historical {
        clauses.push("m.valid_to_ms IS NULL".to_owned());
    }
    append_bank_pattern_sql(bank_pattern, &mut clauses, &mut bound);
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let limit_idx = bound.len() + 1;
    bound.push(rusqlite::types::Value::Integer(
        i64::try_from(limit).unwrap_or(i64::MAX),
    ));

    let is_wildcard = bank_pattern == "*" || bank_pattern.ends_with("/*");
    let use_per_bank_fairness = fair_per_bank && is_wildcard && !include_historical;
    let order_by_sql = if use_per_bank_fairness {
        "ROW_NUMBER() OVER (
                PARTITION BY m.bank
                ORDER BY
                    CASE m.kind WHEN 'observation' THEN 0 ELSE 1 END ASC,
                    CASE m.origin WHEN 'explicit' THEN 0 ELSE 1 END ASC,
                    m.confidence DESC,
                    m.access_count DESC,
                    m.ingested_at_ms DESC,
                    m.id ASC
            ) ASC,
            CASE m.kind WHEN 'observation' THEN 0 ELSE 1 END ASC,
            CASE m.origin WHEN 'explicit' THEN 0 ELSE 1 END ASC,
            m.confidence DESC,
            m.access_count DESC,
            m.ingested_at_ms DESC,
            m.bank ASC,
            m.id ASC"
    } else if include_historical {
        "CASE WHEN m.valid_to_ms IS NULL THEN 0 ELSE 1 END ASC,
            CASE m.kind WHEN 'observation' THEN 0 ELSE 1 END ASC,
            CASE m.origin WHEN 'explicit' THEN 0 ELSE 1 END ASC,
            m.confidence DESC,
            m.access_count DESC,
            m.ingested_at_ms DESC,
            m.bank ASC,
            m.id ASC"
    } else {
        "CASE m.kind WHEN 'observation' THEN 0 ELSE 1 END ASC,
            CASE m.origin WHEN 'explicit' THEN 0 ELSE 1 END ASC,
            m.confidence DESC,
            m.access_count DESC,
            m.ingested_at_ms DESC,
            m.id ASC"
    };

    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS}
         FROM memories m
         {where_sql}
         ORDER BY {order_by_sql}
         LIMIT ?{limit_idx}"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MemoryError::Storage(format!("prepare bank_pattern memories: {err}")))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bound), decode_memory_row)
        .map_err(|err| MemoryError::Storage(format!("query bank_pattern memories: {err}")))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| MemoryError::Storage(format!("read bank_pattern memory: {err}")))?;
    Ok(rows)
}

fn canonical_pair_key(a: &str, b: &str) -> String {
    if a <= b {
        format!("{a}|{b}")
    } else {
        format!("{b}|{a}")
    }
}

fn load_rejected_entity_pairs(conn: &Connection) -> Result<HashSet<String>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM memory_meta WHERE key = ?1",
            params![META_KEY_REJECTED_ENTITY_PAIRS],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MemoryError::Storage(format!("load rejected entity pairs: {err}")))?;
    let Some(json) = raw else {
        return Ok(HashSet::new());
    };
    Ok(serde_json::from_str::<Vec<String>>(&json)
        .unwrap_or_default()
        .into_iter()
        .collect())
}

fn load_all_entity_aliases(conn: &Connection) -> Result<HashMap<String, Vec<String>>> {
    let mut stmt = conn
        .prepare(
            "SELECT entity_id, raw_alias FROM entity_aliases ORDER BY entity_id ASC, raw_alias ASC",
        )
        .map_err(|err| MemoryError::Storage(format!("prepare all entity aliases: {err}")))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|err| MemoryError::Storage(format!("query all entity aliases: {err}")))?;
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        let (ent_id, alias) =
            row.map_err(|err| MemoryError::Storage(format!("read entity alias row: {err}")))?;
        map.entry(ent_id).or_default().push(alias);
    }
    Ok(map)
}

fn decode_versioned_mental_model_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<VersionedMentalModel> {
    let exposure_str: String = row.get(2)?;
    let max_bytes_raw: i64 = row.get(4)?;
    let source_ids_json: String = row.get(7)?;
    let dirty_int: i64 = row.get(8)?;
    let revision_raw: i64 = row.get(10)?;
    Ok(VersionedMentalModel {
        model: MentalModelRecord {
            slug: row.get(0)?,
            bank_pattern: row.get(1)?,
            exposure: parse_exposure(&exposure_str),
            query_prompt: row.get(3)?,
            max_bytes: usize::try_from(max_bytes_raw).unwrap_or(0),
            compiled_md: row.get(5)?,
            content_sha256: row.get(6)?,
            source_ids: serde_json::from_str(&source_ids_json).unwrap_or_default(),
            dirty: dirty_int != 0,
            updated_at_ms: row.get(9)?,
        },
        revision: u64::try_from(revision_raw).unwrap_or(0),
    })
}

fn entities_look_related(
    a: &EntitySummary,
    tok_a: &BTreeSet<String>,
    b: &EntitySummary,
    tok_b: &BTreeSet<String>,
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
    min_len > 0 && overlap * 2 >= min_len && overlap >= 1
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
