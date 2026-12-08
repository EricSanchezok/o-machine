// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stage 1 of Cold Path `Dreamer`: reasoning-first bi-temporal conflict resolution with
//! hypothetical/joke rejection and hard `origin = explicit` protection against `extracted` claims.

use std::collections::HashSet;

use proto::event::Part;
use proto::oracle::InferenceGenerateRequest;
use sdk::CancelToken;
use serde::Deserialize;
use tracing::debug;

use crate::backend::{ForgetMemoryInput, MemoryBackend};
use crate::contract::{MemoryError, MemoryOrigin, MemoryRecord, Result};
use crate::dream::race_cancel;
use crate::observer::TextGenerator;
use crate::util::{extract_outermost_json_object, format_utc_date};

pub(crate) const META_KEY_LAST_CONFLICT_MS: &str = "dream_last_conflict_ms";
const MAX_NEW_MEMORIES_PER_CYCLE: usize = 48;
const MAX_CANDIDATES_PER_MEMORY: usize = 6;

/// Semantic relation determined by reasoning-first bi-temporal conflict comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictRelation {
    /// Newer memory confirms or reinforces the older memory.
    Confirm,
    /// Newer memory clearly updates, replaces, or contradicts the older memory's current truth.
    Supersede,
    /// Memories cover distinct or non-contradictory aspects.
    Unrelated,
}

/// Parsed reasoning-first conflict verdict for one `(old, new)` memory pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictVerdict {
    /// Model reasoning justifying the verdict.
    pub reasoning: String,
    /// `true` when the newer statement is a hypothetical, question, joke, or tentative musing.
    pub is_hypothetical_or_question: bool,
    /// Classified relationship between the older and newer memories.
    pub relation: ConflictRelation,
}

/// Counters produced by Stage 1 conflict resolution.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConflictStageStats {
    /// Number of `(old, new)` pairs evaluated by the model.
    pub evaluated: u64,
    /// Number of older active memories bi-temporally superseded (`valid_to_ms` set).
    pub superseded: u64,
}

/// Builds a deterministic zero-temperature reasoning-first conflict comparison prompt.
#[must_use]
pub fn build_conflict_request(
    older: &MemoryRecord,
    newer: &MemoryRecord,
    model_override: Option<&str>,
) -> InferenceGenerateRequest {
    let system = "You are evaluating bi-temporal memory conflicts for a personal AI agent.\n\
         Compare OLDER_MEMORY against NEWER_MEMORY carefully and reply with ONLY a JSON object:\n\
         {\"reasoning\":\"step-by-step comparison\",\"is_hypothetical_or_question\":false,\"relation\":\"confirm|supersede|unrelated\"}\n\
         Rules:\n\
         1. Always write concise step-by-step `reasoning` BEFORE choosing `relation`.\n\
         2. Set `is_hypothetical_or_question` to `true` if NEWER_MEMORY is a joke, hypothetical (\"what if...\"), question, or temporary counterfactual — in that case NEVER choose `supersede`.\n\
         3. Choose `supersede` ONLY when NEWER_MEMORY clearly replaces, reverses, or updates a mutually exclusive current state/preference/decision stated in OLDER_MEMORY.\n\
         4. Choose `confirm` when NEWER_MEMORY agrees with OLDER_MEMORY, or `unrelated` when both can remain true simultaneously.";

    let old_date = format_utc_date(older.valid_from_ms.unwrap_or(older.ingested_at_ms));
    let new_date = format_utc_date(newer.valid_from_ms.unwrap_or(newer.ingested_at_ms));
    let user = format!(
        "BANK: {}\n\
         OLDER_MEMORY [date={old_date}, origin={}]: {}\n\
         NEWER_MEMORY [date={new_date}, origin={}]: {}",
        older.bank, older.origin, older.content, newer.origin, newer.content
    );

    InferenceGenerateRequest {
        model: model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        system: vec![Part::text(system)],
        parts: vec![Part::text(user)],
        temperature: Some(0.0),
        max_tokens: None,
        reasoning_effort: None,
        extra: None,
    }
}

/// Parses a reasoning-first conflict verdict JSON response (tolerating markdown fences).
pub fn parse_conflict_response(raw_text: &str) -> Result<ConflictVerdict> {
    let slice = extract_outermost_json_object(raw_text).ok_or_else(|| {
        MemoryError::InvalidArgument(
            "conflict resolution response did not contain a JSON object".to_owned(),
        )
    })?;
    let raw: RawConflictVerdict = serde_json::from_str(slice).map_err(|err| {
        MemoryError::InvalidArgument(format!("parse conflict verdict JSON: {err}"))
    })?;

    let relation = match raw.relation.trim().to_ascii_lowercase().as_str() {
        "supersede" | "supersedes" | "contradict" => ConflictRelation::Supersede,
        "confirm" | "confirms" => ConflictRelation::Confirm,
        _ => ConflictRelation::Unrelated,
    };

    Ok(ConflictVerdict {
        reasoning: raw.reasoning.trim().to_owned(),
        is_hypothetical_or_question: raw.is_hypothetical_or_question,
        relation,
    })
}

/// Parses a composite conflict watermark (`"<ingested_at_ms>:<memory_id>"`, or legacy `"<ms>"`).
pub(crate) fn parse_conflict_cursor(raw: Option<&str>) -> (i64, &str) {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (0, "");
    };
    if let Some((ms_part, id_part)) = trimmed.split_once(':') {
        (ms_part.parse::<i64>().unwrap_or(0), id_part)
    } else {
        (trimmed.parse::<i64>().unwrap_or(0), "")
    }
}

/// Executes Stage 1 reasoning-first conflict resolution over newly ingested active memories,
/// advancing the composite `(ingested_at_ms, id)` watermark strictly after successful completion
/// so transient provider failures retry cleanly without skipping same-millisecond records.
pub async fn run_conflict_resolution(
    backend: &dyn MemoryBackend,
    generator: &dyn TextGenerator,
    model_override: Option<&str>,
    now_ms: i64,
    cancel: &CancelToken,
) -> Result<ConflictStageStats> {
    if cancel.is_cancelled() {
        return Err(MemoryError::Cancelled);
    }
    let raw_cursor = backend.get_meta(META_KEY_LAST_CONFLICT_MS).await?;
    let (since_ms, since_id) = parse_conflict_cursor(raw_cursor.as_deref());

    let new_memories = backend
        .list_recent_memories_since(since_ms, since_id, MAX_NEW_MEMORIES_PER_CYCLE)
        .await?;
    if new_memories.is_empty() {
        return Ok(ConflictStageStats::default());
    }

    let mut stats = ConflictStageStats::default();
    let mut watermark_ms = since_ms;
    let mut watermark_id = since_id.to_owned();
    let mut superseded_ids: HashSet<String> = HashSet::new();

    for newer in &new_memories {
        if cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        if !superseded_ids.contains(&newer.id) {
            let candidates = backend
                .find_conflict_candidates(newer, MAX_CANDIDATES_PER_MEMORY)
                .await?;

            for older in candidates {
                if superseded_ids.contains(&older.id) {
                    continue;
                }
                // Hard Rust defense-in-depth: extracted claims NEVER supersede explicit truth.
                if newer.origin == MemoryOrigin::Extracted && older.origin == MemoryOrigin::Explicit
                {
                    continue;
                }
                let req = build_conflict_request(&older, newer, model_override);
                let raw = race_cancel(cancel, generator.generate(req)).await?;
                let verdict = match parse_conflict_response(&raw) {
                    Ok(v) => v,
                    Err(err) => {
                        debug!(error = %err, older_id = %older.id, newer_id = %newer.id, "skipping malformed conflict verdict");
                        continue;
                    }
                };
                stats.evaluated += 1;

                if !verdict.is_hypothetical_or_question
                    && verdict.relation == ConflictRelation::Supersede
                {
                    let effective_valid_to = newer.valid_from_ms.unwrap_or(now_ms);
                    let outcome = backend
                        .forget(ForgetMemoryInput {
                            memory_id: older.id.clone(),
                            now_ms: effective_valid_to,
                            superseded_by: Some(newer.id.clone()),
                        })
                        .await?;
                    if outcome.invalidated {
                        superseded_ids.insert(older.id);
                        stats.superseded += 1;
                    }
                }
            }
        }
        if newer.ingested_at_ms > watermark_ms
            || (newer.ingested_at_ms == watermark_ms && newer.id.as_str() > watermark_id.as_str())
        {
            watermark_ms = newer.ingested_at_ms;
            watermark_id.clone_from(&newer.id);
        }
    }

    let cursor_value = format!("{watermark_ms}:{watermark_id}");
    backend
        .set_meta(META_KEY_LAST_CONFLICT_MS, &cursor_value)
        .await?;
    Ok(stats)
}

#[derive(Debug, Deserialize)]
struct RawConflictVerdict {
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    is_hypothetical_or_question: bool,
    #[serde(default)]
    relation: String,
}
