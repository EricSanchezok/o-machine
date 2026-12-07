// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Entity-pre-blocked structured Warm Path LLM extraction (`inference.generate`), resilient JSON
//! parsing, temporal anchoring, and strict Bot ACL write bank clamping.

use std::collections::HashSet;

use async_trait::async_trait;
use proto::BotId;
use proto::event::Part;
use proto::oracle::InferenceGenerateRequest;
use sdk::OMachineClient;
use serde::Deserialize;

use crate::acl::EffectiveBankAccess;
use crate::bank::{bot_private_bank, is_bot_bank, is_self_bank, validate_bank_path};
use crate::contract::{
    BANK_SELF_PRIVATE, EntitySummary, MAX_MEMORY_CONTENT_BYTES, MemoryError, MemoryKind, Result,
};
use crate::observer::tape::{FormattedTapeChunk, TapeRenderMode};
use crate::util::{parse_iso_date_to_ms, truncate_utf8_bytes};

const MAX_PREBLOCKED_ENTITIES: usize = 30;
const MAX_TAGS_PER_ITEM: usize = 12;
const MAX_ENTITIES_PER_ITEM: usize = 12;
const DEFAULT_CONFIDENCE: f32 = 0.85;
const MIN_CONFIDENCE: f32 = 0.1;
const MAX_CONFIDENCE: f32 = 1.0;

/// Async text-generation boundary abstracting `inference.generate` for production & offline tests.
#[async_trait]
pub trait TextGenerator: Send + Sync {
    /// Executes one non-streaming structured text generation call.
    async fn generate(&self, req: InferenceGenerateRequest) -> Result<String>;
}

/// Production [`TextGenerator`] backed by `OMachineClient::inference().generate(...)`.
#[derive(Clone)]
pub struct GatewayTextGenerator {
    omachine: OMachineClient,
}

impl std::fmt::Debug for GatewayTextGenerator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayTextGenerator")
            .finish_non_exhaustive()
    }
}

impl GatewayTextGenerator {
    /// Wraps an authenticated [`OMachineClient`] for `inference.generate` syscalls.
    #[must_use]
    pub const fn new(omachine: OMachineClient) -> Self {
        Self { omachine }
    }
}

#[async_trait]
impl TextGenerator for GatewayTextGenerator {
    async fn generate(&self, req: InferenceGenerateRequest) -> Result<String> {
        let res = self
            .omachine
            .inference()
            .generate(&req)
            .await
            .map_err(|err| MemoryError::Transport(format!("inference.generate: {err}")))?;
        Ok(res.text)
    }
}

/// Actor timeline target governing hard ACL bank clamping during Warm Path ingestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractionTarget {
    /// Foreground consciousness timeline (may write any valid non-`bot/*` bank, fallback `self/private`).
    Foreground,
    /// Specialist Bot timeline (strictly clamped to `!is_self_bank && access.can_write`, else `bot/<id>`).
    Bot(BotId),
}

/// One structured memory item extracted from a formatted tape chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedMemoryCandidate {
    /// Self-contained narrative fact or experience.
    pub content: String,
    /// Classified cognitive kind (`World` or `Experience`; Warm Path never creates `Observation`).
    pub kind: MemoryKind,
    /// Proposed memory bank path before hard ACL clamping.
    pub bank: String,
    /// Normalized lowercase topic tags.
    pub tags: Vec<String>,
    /// Canonical entity names referenced by this memory.
    pub entities: Vec<String>,
    /// Model confidence clamped to `[0.1, 1.0]`.
    pub confidence: f32,
    /// Event validity start time (`valid_from_iso` anchored to `Event::created_at` when present).
    pub valid_from_ms: Option<i64>,
    /// Zero-based indices into `ExtractionOutput::memories` representing causal predecessors.
    pub causal_links: Vec<usize>,
}

/// Parsed structured output returned by the Warm Path extraction model for one chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractionOutput {
    /// Concise 1–2 sentence objective summary stored on the L2 `episodes` row.
    pub episode_summary: String,
    /// Episode-level topic tags.
    pub episode_tags: Vec<String>,
    /// Validated candidate memories ready for bank clamping, embedding, and dedup write.
    pub memories: Vec<ExtractedMemoryCandidate>,
}

/// Builds a deterministic low-temperature `InferenceGenerateRequest` with transcript-scoped entity
/// pre-blocking (`<= 30` entities) and allowed bank guidance.
///
/// Leaves `max_tokens: None` so the host server's configured `ExtensionInferenceGuardrails`
/// applies automatically without risking guardrail rejections.
#[must_use]
pub fn build_extraction_request(
    chunk: &FormattedTapeChunk,
    mode: &TapeRenderMode,
    allowed_write_banks: &[String],
    known_entities: &[EntitySummary],
    model_override: Option<&str>,
) -> InferenceGenerateRequest {
    let scope_note = match mode {
        TapeRenderMode::Foreground => {
            "You are extracting long-term memories from the user's Foreground assistant timeline."
        }
        TapeRenderMode::Bot { .. } => {
            "You are extracting long-term memories from a specialist Bot's milestone timeline. Focus on task outcomes, decisions, domain findings, and resolved errors; ignore transient tool chatter."
        }
    };

    let system = format!(
        "{scope_note}\n\
         Rules:\n\
         1. Extract durable facts (`world`) and decisions/preferences/experiences (`experience`) ONLY from `[NEW EVENTS - EXTRACT FROM BELOW]`. NEVER re-extract items from `[PRIOR CONTEXT - DO NOT RE-EXTRACT]`.\n\
         2. Every `content` MUST be self-contained narrative prose: resolve pronouns to canonical names and resolve relative dates (e.g. yesterday, next Friday) using the `[YYYY-MM-DD Day HH:MM]` UTC timestamps.\n\
         3. Skip greetings, acknowledgements, or transient one-off tool chatter; return `\"memories\": []` if nothing durable happened.\n\
         4. Reuse exact canonical names from `[KNOWN ENTITIES]` when referring to existing people, projects, or tools.\n\
         5. Set `bank` strictly within `[ALLOWED WRITE BANKS]` using lowercase `[a-z0-9_.-]` `/`-separated paths.\n\
         6. Optionally set `valid_from_iso` (`YYYY-MM-DD`) when a fact anchors to a specific date, and `causal_links` (array of 0-based indices into `memories`) when one item caused or explains another.\n\
         7. Reply with ONLY a single JSON object (no surrounding prose):\n\
         {{\"episode_summary\":\"...\",\"episode_tags\":[\"...\"],\"memories\":[{{\"content\":\"...\",\"kind\":\"world|experience\",\"bank\":\"...\",\"tags\":[\"...\"],\"entities\":[\"...\"],\"confidence\":0.9,\"valid_from_iso\":\"YYYY-MM-DD\",\"causal_links\":[0]}}]}}"
    );

    let mut user_sections = Vec::new();
    let banks_block = if allowed_write_banks.is_empty() {
        format!("- {BANK_SELF_PRIVATE}")
    } else {
        allowed_write_banks
            .iter()
            .map(|b| format!("- {b}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    user_sections.push(format!("[ALLOWED WRITE BANKS]\n{banks_block}"));

    if !known_entities.is_empty() {
        let entities_block = known_entities
            .iter()
            .take(MAX_PREBLOCKED_ENTITIES)
            .map(|ent| {
                if ent.aliases.is_empty() {
                    format!("- {} ({})", ent.canonical_name, ent.kind)
                } else {
                    format!(
                        "- {} ({}) [aliases: {}]",
                        ent.canonical_name,
                        ent.kind,
                        ent.aliases.join(", ")
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        user_sections.push(format!("[KNOWN ENTITIES]\n{entities_block}"));
    }

    user_sections.push(chunk.rendered_text.clone());

    InferenceGenerateRequest {
        model: model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        system: vec![Part::text(system)],
        parts: vec![Part::text(user_sections.join("\n\n"))],
        temperature: Some(0.1),
        max_tokens: None,
        reasoning_effort: None,
        extra: None,
    }
}

/// Parses a structured extraction LLM response (tolerating markdown code fences and surrounding
/// whitespace), coercing Warm Path kinds to `World`/`Experience`, anchoring `valid_from_iso`,
/// clamping confidences, and remapping `causal_links` safely across skipped items.
pub fn parse_extraction_response(
    raw_text: &str,
    default_valid_from_ms: i64,
) -> Result<ExtractionOutput> {
    let json_slice = extract_outermost_json_object(raw_text).ok_or_else(|| {
        MemoryError::InvalidArgument(
            "extraction response did not contain a valid JSON object".to_owned(),
        )
    })?;

    let raw: RawExtractionResponse = serde_json::from_str(json_slice).map_err(|err| {
        MemoryError::InvalidArgument(format!("failed to parse extraction JSON: {err}"))
    })?;

    let mut index_map: Vec<Option<usize>> = Vec::with_capacity(raw.memories.len());
    let mut kept_raw_links: Vec<Vec<usize>> = Vec::new();
    let mut memories = Vec::new();

    for item in raw.memories {
        let trimmed = item.content.trim();
        if trimmed.is_empty() {
            index_map.push(None);
            continue;
        }
        let content = truncate_utf8_bytes(trimmed, MAX_MEMORY_CONTENT_BYTES).to_owned();
        let kind = match item.kind.trim().to_ascii_lowercase().as_str() {
            "world" => MemoryKind::World,
            // Warm Path emits only World and Experience (Observation is reserved for Cold Dreamer).
            _ => MemoryKind::Experience,
        };
        let confidence = match item.confidence {
            Some(c) if c.is_finite() => c.clamp(MIN_CONFIDENCE, MAX_CONFIDENCE),
            _ => DEFAULT_CONFIDENCE,
        };
        let valid_from_ms = item
            .valid_from_iso
            .as_deref()
            .and_then(parse_iso_date_to_ms)
            .or(Some(default_valid_from_ms));

        let new_idx = memories.len();
        index_map.push(Some(new_idx));
        kept_raw_links.push(item.causal_links);

        memories.push(ExtractedMemoryCandidate {
            content,
            kind,
            bank: item.bank.trim().to_ascii_lowercase(),
            tags: sanitize_string_list(item.tags, MAX_TAGS_PER_ITEM, true),
            entities: sanitize_string_list(item.entities, MAX_ENTITIES_PER_ITEM, false),
            confidence,
            valid_from_ms,
            causal_links: Vec::new(),
        });
    }

    // Remap and deduplicate `causal_links` using the surviving index map.
    for (idx, raw_links) in kept_raw_links.into_iter().enumerate() {
        let mut seen = HashSet::new();
        let mut remapped = Vec::new();
        for old_target in raw_links {
            if let Some(Some(new_target)) = index_map.get(old_target)
                && *new_target != idx
                && seen.insert(*new_target)
            {
                remapped.push(*new_target);
            }
        }
        memories[idx].causal_links = remapped;
    }

    let episode_summary = truncate_utf8_bytes(raw.episode_summary.trim(), 1_024).to_owned();
    let episode_tags = sanitize_string_list(raw.episode_tags, MAX_TAGS_PER_ITEM, true);

    Ok(ExtractionOutput {
        episode_summary,
        episode_tags,
        memories,
    })
}

/// Hard-clamps a model-proposed bank path against `target` and resolved `EffectiveBankAccess`.
///
/// - **Foreground**: accepts any valid non-`bot/*` bank writable by Foreground, else `self/private`.
/// - **Bot(`bot_id`)**: accepts a valid bank **only if** `!is_self_bank(bank) && access.can_write(bank)`;
///   otherwise clamps strictly to `bot/<bot_id>`.
#[must_use]
pub fn clamp_extracted_bank(
    proposed: &str,
    target: &ExtractionTarget,
    access: &EffectiveBankAccess,
) -> String {
    let candidate = proposed.trim().to_ascii_lowercase();
    match target {
        ExtractionTarget::Foreground => {
            if validate_bank_path(&candidate).is_ok()
                && !is_bot_bank(&candidate)
                && access.can_write(&candidate)
            {
                candidate
            } else {
                BANK_SELF_PRIVATE.to_owned()
            }
        }
        ExtractionTarget::Bot(bot_id) => {
            if validate_bank_path(&candidate).is_ok()
                && !is_self_bank(&candidate)
                && access.can_write(&candidate)
            {
                candidate
            } else {
                bot_private_bank(bot_id)
            }
        }
    }
}

/// Derives concise prompt-safe allowed write bank hints from `target` and `access`.
#[must_use]
pub fn prompt_allowed_write_banks(
    target: &ExtractionTarget,
    access: &EffectiveBankAccess,
) -> Vec<String> {
    match target {
        ExtractionTarget::Foreground => vec![
            "self/private".to_owned(),
            "self/prefs".to_owned(),
            "work/<project>".to_owned(),
            "share/<topic>".to_owned(),
            "peer/<person>".to_owned(),
        ],
        ExtractionTarget::Bot(bot_id) => {
            let mut banks: Vec<String> = access
                .write_patterns
                .iter()
                .filter(|pat| *pat != "*" && !is_self_bank(pat))
                .cloned()
                .collect();
            let own = bot_private_bank(bot_id);
            if !banks.iter().any(|b| b == &own) {
                banks.insert(0, own);
            }
            banks
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawExtractionResponse {
    #[serde(default)]
    episode_summary: String,
    #[serde(default)]
    episode_tags: Vec<String>,
    #[serde(default)]
    memories: Vec<RawExtractedMemory>,
}

#[derive(Debug, Deserialize)]
struct RawExtractedMemory {
    #[serde(default)]
    content: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    bank: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    entities: Vec<String>,
    #[serde(default)]
    confidence: Option<f32>,
    #[serde(default)]
    valid_from_iso: Option<String>,
    #[serde(default)]
    causal_links: Vec<usize>,
}

fn sanitize_string_list(items: Vec<String>, limit: usize, lowercase: bool) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = if lowercase {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_owned()
        };
        let key = normalized.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(normalized);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Extracts the first balanced outermost `{ ... }` JSON object slice from `raw`, handling
/// markdown fences and escaped quotes inside JSON strings.
fn extract_outermost_json_object(raw: &str) -> Option<&str> {
    let trimmed = strip_markdown_fence(raw.trim());
    let start = trimmed.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (offset, ch) in trimmed[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let end = start + offset + ch.len_utf8();
                    return Some(&trimmed[start..end]);
                }
            }
            _ => {}
        }
    }
    None
}

fn strip_markdown_fence(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("```")
        && let Some(newline_pos) = rest.find('\n')
    {
        let body = &rest[newline_pos + 1..];
        if let Some(closing) = body.rfind("```") {
            return body[..closing].trim();
        }
        return body.trim();
    }
    s
}
