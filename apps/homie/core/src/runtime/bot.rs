// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live specialist `Bot` roster tracker fed by `bot.roster` and `Signal::{BotStatusChanged, BotUpdated}`.

use std::collections::BTreeMap;

use proto::control::BotTalkRequest;
use proto::event::{Part, Priority};
use proto::store::{BotStatus, BotSummary as ProtoBotSummary};
use proto::{BotId, Value};

use crate::contract::{BotRunState, BotSummary, BotTalkInput, BotsSnapshot};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::runtime::chat::{generate_idempotency_key, now_epoch_ms};
use crate::runtime::session::refresh_bots_roster;

/// In-memory projection of specialist Bots mirrored from `oms`.
#[derive(Debug, Default)]
pub struct BotState {
    bots: BTreeMap<String, BotSummary>,
}

impl BotState {
    /// Clears all tracked Bots (e.g. when switching paired machines).
    pub fn reset(&mut self) {
        self.bots.clear();
    }

    /// Replaces the entire roster from a fresh `bots().roster()` snapshot.
    pub fn replace_roster(&mut self, summaries: &[ProtoBotSummary]) {
        self.bots.clear();
        for summary in summaries {
            let mapped = map_proto_summary(summary);
            self.bots.insert(mapped.id.clone(), mapped);
        }
    }

    /// Applies an incremental `Signal::BotUpdated` delta (removing permanently `Closed` Bots to
    /// match `bot.roster` semantics).
    pub fn apply_updated(&mut self, summary: &ProtoBotSummary) {
        if summary.status == BotStatus::Closed {
            self.bots.remove(summary.id.as_str());
            return;
        }
        let mapped = map_proto_summary(summary);
        self.bots.insert(mapped.id.clone(), mapped);
    }

    /// Applies an incremental `Signal::BotStatusChanged` transition (removing permanently `Closed`
    /// Bots to match `bot.roster` semantics) and returns the previous [`BotRunState`] if known.
    pub fn apply_status_changed(
        &mut self,
        bot_id: &str,
        name: &str,
        status: BotStatus,
        status_note: Option<&str>,
    ) -> Option<BotRunState> {
        let prev = self.bots.get(bot_id).map(|b| b.status);
        if status == BotStatus::Closed {
            self.bots.remove(bot_id);
            return prev;
        }
        let run_state = map_bot_status(status);
        let now_ms = now_epoch_ms();
        let entry = self
            .bots
            .entry(bot_id.to_owned())
            .or_insert_with(|| BotSummary {
                id: bot_id.to_owned(),
                name: name.to_owned(),
                role: None,
                status: run_state,
                status_note: None,
                updated_at_ms: now_ms,
            });
        name.clone_into(&mut entry.name);
        entry.status = run_state;
        if let Some(note) = status_note {
            entry.status_note = Some(note.to_owned());
        }
        entry.updated_at_ms = now_ms;
        prev
    }

    /// Builds an ordered [`BotsSnapshot`] (running Bots first, then most recently updated).
    pub fn snapshot(&self) -> BotsSnapshot {
        let mut bots: Vec<BotSummary> = self.bots.values().cloned().collect();
        bots.sort_by(|a, b| {
            let a_rank = status_sort_rank(a.status);
            let b_rank = status_sort_rank(b.status);
            a_rank
                .cmp(&b_rank)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.name.cmp(&b.name))
        });
        let running_count = u32::try_from(
            bots.iter()
                .filter(|b| b.status == BotRunState::Running)
                .count(),
        )
        .unwrap_or(u32::MAX);
        BotsSnapshot {
            bots,
            running_count,
        }
    }
}

const fn status_sort_rank(status: BotRunState) -> u8 {
    match status {
        BotRunState::Running => 0,
        BotRunState::Failed => 1,
        BotRunState::Idle => 2,
        BotRunState::Cancelled => 3,
        BotRunState::Closed => 4,
    }
}

fn map_proto_summary(summary: &ProtoBotSummary) -> BotSummary {
    let role = summary.role.trim();
    BotSummary {
        id: summary.id.as_str().to_owned(),
        name: summary.name.clone(),
        role: (!role.is_empty()).then(|| role.to_owned()),
        status: map_bot_status(summary.status),
        status_note: summary.status_note.clone(),
        updated_at_ms: summary.updated_at,
    }
}

const fn map_bot_status(status: BotStatus) -> BotRunState {
    match status {
        BotStatus::Idle => BotRunState::Idle,
        BotStatus::Running => BotRunState::Running,
        BotStatus::Failed => BotRunState::Failed,
        BotStatus::Cancelled => BotRunState::Cancelled,
        BotStatus::Closed => BotRunState::Closed,
    }
}

impl HomieRuntime {
    /// Returns the current [`BotsSnapshot`].
    pub fn bot_snapshot(&self) -> BotsSnapshot {
        self.shared.read_state().bots.snapshot()
    }

    /// Delivers an asynchronous message directly to a specialist Bot via `bot.talk`.
    pub async fn talk_bot(&self, input: &BotTalkInput) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let bot_id = parse_bot_id(&input.bot_id)?;
        let text = input.text.trim();
        if text.is_empty() {
            return Err(HomieError::InvalidArgument(
                "bot message text must not be empty".to_owned(),
            ));
        }
        let req = BotTalkRequest {
            bot_id,
            parts: vec![Part::Text {
                text: input.text.clone(),
            }],
            priority: if input.urgent {
                Priority::Urgent
            } else {
                Priority::Normal
            },
            idempotency_key: Some(generate_idempotency_key()),
        };
        let _ = session.client.bots().talk(&req).await?;
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }

    /// Stops an actively running specialist Bot via `bot.stop` and returns the refreshed roster.
    pub async fn stop_bot(&self, bot_id: &str) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(bot_id)?;
        let _ = session.client.bots().stop(&parsed).await?;
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }

    /// Permanently closes/archives a specialist Bot via `bot.close`.
    pub async fn close_bot(&self, bot_id: &str) -> Result<BotsSnapshot> {
        let session = self.active_session()?;
        let parsed = parse_bot_id(bot_id)?;
        let _ = session.client.bots().close(&parsed).await?;
        let _ = refresh_bots_roster(&self.shared, &session.client, session.generation).await;
        Ok(self.bot_snapshot())
    }
}

fn parse_bot_id(raw: &str) -> Result<BotId> {
    let trimmed = raw.trim();
    BotId::new(trimmed)
        .map_err(|err| HomieError::InvalidArgument(format!("invalid bot_id '{raw}': {err}")))
}

const MAX_ARGS_SUMMARY_CHARS: usize = 72;
const MAX_OUTPUT_SUMMARY_CHARS: usize = 80;
const MAX_ARGS_JSON_CHARS: usize = 4_096;
const MAX_OUTPUT_TEXT_CHARS: usize = 6_144;

const PRIORITY_ARG_KEYS: &[&str] = &[
    "command", "cmd", "path", "file", "query", "q", "name", "to", "bot_id", "title", "content",
    "text", "url", "action", "op", "id",
];

/// Extracts a concise single-line preview of the primary argument(s) from a Bot tool-call JSON object.
pub fn summarize_tool_args(args: &Value) -> String {
    let Some(obj) = args.as_object() else {
        return scalar_arg_value(args).unwrap_or_default();
    };
    if obj.is_empty() {
        return String::new();
    }
    for key in PRIORITY_ARG_KEYS {
        if let Some(val) = obj.get(*key)
            && let Some(preview) = scalar_arg_value(val)
        {
            return preview;
        }
    }
    for (key, val) in obj {
        if let Some(preview) = scalar_arg_value(val) {
            return truncate_chars(&format!("{key}: {preview}"), MAX_ARGS_SUMMARY_CHARS);
        }
    }
    truncate_chars(&args.to_string(), MAX_ARGS_SUMMARY_CHARS)
}

/// Formats bounded pretty-printed JSON arguments for expandable Bot tool-trace inspection.
pub fn format_tool_args_json(args: &Value) -> String {
    let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    truncate_chars(&pretty, MAX_ARGS_JSON_CHARS)
}

/// Formats a Bot capability result into `(single_line_summary, bounded_full_output)`.
pub fn format_tool_output(parts: &[Part]) -> (Option<String>, Option<String>) {
    let mut chunks = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } if !text.trim().is_empty() => chunks.push(text.trim().to_owned()),
            Part::Data { kind, payload } => {
                let pretty =
                    serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string());
                chunks.push(format!("{kind}\n{pretty}"));
            }
            Part::Blob { name, mime, id } => {
                let label = name.as_deref().unwrap_or(id.as_str());
                chunks.push(format!("[{mime}] {label}"));
            }
            Part::Text { .. } => {}
        }
    }
    if chunks.is_empty() {
        return (None, None);
    }
    let full = truncate_chars(&chunks.join("\n\n"), MAX_OUTPUT_TEXT_CHARS);
    let summary = single_line_preview(&full, MAX_OUTPUT_SUMMARY_CHARS);
    (
        (!summary.is_empty()).then_some(summary),
        (!full.is_empty()).then_some(full),
    )
}

fn scalar_arg_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| single_line_preview(trimmed, MAX_ARGS_SUMMARY_CHARS))
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn single_line_preview(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&compact, max_chars)
}
