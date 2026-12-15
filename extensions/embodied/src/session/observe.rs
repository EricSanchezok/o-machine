// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! On-demand sensory capture (`sense_body`, `observe`) and `< 1 ms` KV-cache-safe `BeforeInfer`
//! telemetry projection (`render_before_infer`) following `agent-native-surface` Laws #4 and #6.

use std::fmt::Write as _;

use proto::actor::Actor;
use proto::capability::{InvocationChannel, encode_remote_capability_name, sanitize_group_segment};
use proto::event::Part;
use proto::time::format_utc_rfc3339;
use proto::{BotId, CapabilityOutput, Value};
use sdk::CancelToken;

use crate::contract::{
    BodyPerceptionFrame, BodySenseRpcResponse, DEFAULT_EMBODIED_GROUP, EmbodiedError,
    EmbodiedSenseFrame, MAX_BEFORE_INFER_BYTES, MAX_UNTRUSTED_TEXT_BYTES, Result, TOOL_LIST_BODIES,
    sanitize_untrusted_text, validate_identifier, wrap_untrusted_body_telemetry,
};
use crate::session::SessionCoordinator;
use crate::session::state::{BrainCallGuard, bodies_bound_to_bot};

const MAX_OBSERVE_OUTPUT_BYTES: usize = 16_384;

struct CapturedBodySense {
    perception: BodyPerceptionFrame,
    frames: Vec<EmbodiedSenseFrame>,
    media_parts: Vec<Part>,
    missing_frames: Vec<String>,
}

impl SessionCoordinator {
    async fn capture_body_sense(
        &self,
        body_id: &str,
        include_media: bool,
        stream_ids: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<CapturedBodySense> {
        let perception = self
            .bodies
            .sense(body_id, include_media, stream_ids, cancel)
            .await?;

        // Update lightweight preview cache with fresh sense snapshot.
        {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(s) = sessions.get_mut(body_id) {
                s.control_revision = s.control_revision.max(perception.control_revision);
                s.last_perception_sequence = perception.sequence;
                s.last_perception_at_ms = Some(perception.timestamp_ms);
                s.last_summary_preview =
                    Some(sanitize_untrusted_text(&perception.summary_text, 240));
            }
        }

        let mut frames = Vec::new();
        let mut media_parts = Vec::new();
        let mut missing_frames = Vec::new();

        if include_media {
            for fref in &perception.frames {
                match self
                    .bodies
                    .upload_media_ref_to_blob(body_id, fref, cancel)
                    .await
                {
                    Ok((uploaded, width, height)) => {
                        frames.push(EmbodiedSenseFrame {
                            stream_id: fref.stream_id.clone(),
                            frame_id: fref.frame_id.clone(),
                            blob_id: uploaded.blob_id,
                            mime: uploaded.mime,
                            width,
                            height,
                            size_bytes: uploaded.size_bytes,
                            timestamp_ms: perception.timestamp_ms,
                        });
                        media_parts.push(uploaded.part);
                    }
                    Err(err) => {
                        missing_frames.push(fref.frame_id.clone());
                        media_parts.push(Part::text(format!(
                            "[media frame '{}' unavailable: {err}]",
                            fref.frame_id
                        )));
                    }
                }
            }
        }

        Ok(CapturedBodySense {
            perception,
            frames,
            media_parts,
            missing_frames,
        })
    }

    /// Executes an on-demand read-only `body.sense` pull for Control Plane clients and sibling
    /// extensions, returning full lossless telemetry plus uploaded `/v1/blobs` frame metadata.
    pub(crate) async fn sense_body(
        &self,
        body_id: &str,
        include_media: bool,
        stream_ids: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<BodySenseRpcResponse> {
        validate_identifier(body_id, "body")?;
        if self.bodies.get_spec(body_id).is_none() {
            return Err(EmbodiedError::NotFound(format!("unknown body '{body_id}'")));
        }
        let captured = self
            .capture_body_sense(body_id, include_media, stream_ids, cancel)
            .await?;
        let p = captured.perception;
        Ok(BodySenseRpcResponse {
            body_id: body_id.to_owned(),
            sequence: p.sequence,
            timestamp_ms: p.timestamp_ms,
            summary_text: p.summary_text,
            state: p.state,
            tensors: p.tensors,
            frames: captured.frames,
            missing_frames: captured.missing_frames,
            cues: p.cues,
            active_execution: p.active_execution,
            options: p.options,
        })
    }

    /// Executes an on-demand `body.sense` pull for `bot_id` (optionally uploading captured media
    /// frames to `/v1/blobs` as `Part::Blob`).
    ///
    /// Omits System-1 `options[]` (which the Brain cannot execute directly) and never slices JSON
    /// fields mid-value when enforcing the output byte ceiling.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn observe(
        &self,
        bot_id: &BotId,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
        include_media: bool,
        stream_ids: Vec<String>,
        invocation_channel: InvocationChannel,
        cancel: &CancelToken,
    ) -> Result<CapabilityOutput> {
        let body_id = self.resolve_target_body(Some(bot_id), explicit_body_id, label_body_id)?;
        let _call_guard = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(session) = sessions.get_mut(&body_id) {
                if let Some(ref owner) = session.bound_bot_id
                    && owner != bot_id
                {
                    return Err(EmbodiedError::Unauthorized(format!(
                        "bot '{bot_id}' does not own lease on body '{body_id}'"
                    )));
                }
                if invocation_channel == InvocationChannel::DirectTool
                    && session.bound_bot_id.as_ref() == Some(bot_id)
                {
                    let seq = session.dialogue.begin_brain_call();
                    Some(BrainCallGuard::from_entered(&self.sessions, &body_id, seq))
                } else {
                    None
                }
            } else {
                None
            }
        };
        let captured = self
            .capture_body_sense(&body_id, include_media, stream_ids, cancel)
            .await?;
        let rendered = format_observe_telemetry(&body_id, &captured.perception);

        let mut parts = vec![Part::text(rendered)];
        parts.extend(captured.media_parts);
        Ok(CapabilityOutput::ok(parts))
    }

    /// Renders `< 1 ms` KV-cache-safe `Zone 3A` `BeforeInfer` context injection:
    /// - Returns empty `Vec` for `Actor::Foreground` and unbound Bots.
    /// - Separates trusted host session metadata (`<embodied_session body="...">`) from untrusted
    ///   Body telemetry (`<untrusted_body_telemetry body="...">`).
    /// - Strictly bounds total aggregate output across all bound Bodies to `<= MAX_BEFORE_INFER_BYTES`
    ///   (`2 KiB`), regardless of how many Bodies are bound.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub(crate) fn render_before_infer(&self, actor: Option<&Actor>) -> Vec<String> {
        let Some(Actor::Bot { id: bot_id, .. }) = actor else {
            return Vec::new();
        };

        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let body_ids = bodies_bound_to_bot(&sessions, bot_id);
        if body_ids.is_empty() {
            return Vec::new();
        }
        for body_id in &body_ids {
            if let Some(session) = sessions.get_mut(body_id) {
                session.bot_turn_active = Some(true);
                session.dialogue.on_before_infer();
            }
        }

        let total_bodies = body_ids.len();
        let mut remaining = MAX_BEFORE_INFER_BYTES;
        let mut out = Vec::with_capacity(total_bodies * 2);

        for (idx, body_id) in body_ids.iter().enumerate() {
            let Some(session) = sessions.get(body_id) else {
                continue;
            };
            let bodies_left = total_bodies - idx;
            let share = remaining / bodies_left;
            if share < 64 {
                let omitted = total_bodies - idx;
                let list_tool = encode_remote_capability_name(
                    self.host.source_id(),
                    DEFAULT_EMBODIED_GROUP,
                    TOOL_LIST_BODIES,
                );
                let note = format!(
                    "<embodied_session summary=\"truncated\">\n{omitted} additional bound bodies omitted (call {list_tool} for details)\n</embodied_session>"
                );
                if note.len() <= remaining {
                    out.push(note);
                }
                break;
            }

            let online = self.bodies.is_online(body_id);
            let now_ms = self.now_ms();
            let safe_id = sanitize_group_segment(body_id);
            let mut session_lines = format!(
                "online={} state={} safety_locked={}",
                online,
                session.state,
                session.is_safety_locked()
            );
            if let Some(ref dir) = session.directive {
                let mode = if session.is_default_activity {
                    "default"
                } else {
                    "directive"
                };
                let _ = write!(session_lines, " directive_mode={mode}");
                if let Some(exp_ms) = dir.expires_at_ms {
                    let remaining_s = (exp_ms - now_ms).max(0) / 1_000;
                    let _ = write!(session_lines, " ttl_remaining_s={remaining_s}");
                }
                let _ = write!(
                    session_lines,
                    "\ndirective_intent={}",
                    sanitize_untrusted_text(&dir.intent, 160)
                );
            }
            if let Some(ref hold) = session.hold_reason {
                let _ = write!(
                    session_lines,
                    "\nhold_reason={}",
                    sanitize_untrusted_text(hold, 160)
                );
            }
            let session_tag_prefix = format!("<embodied_session body=\"{safe_id}\">\n");
            let session_tag_suffix = "\n</embodied_session>";
            let has_summary = session.last_summary_preview.is_some();
            let session_budget = if has_summary {
                share.min(512).min(share / 2 + 128)
            } else {
                share
            };
            let session_inner_budget =
                session_budget.saturating_sub(session_tag_prefix.len() + session_tag_suffix.len());
            let session_block = format!(
                "{session_tag_prefix}{}{session_tag_suffix}",
                sanitize_untrusted_text(&session_lines, session_inner_budget)
            );
            if session_block.len() <= remaining {
                remaining -= session_block.len();
                out.push(session_block);
            } else {
                break;
            }

            if let Some(ref summary) = session.last_summary_preview {
                let telemetry_budget = share
                    .saturating_sub(session_budget)
                    .max(remaining / bodies_left)
                    .min(remaining);
                if telemetry_budget >= 80 {
                    let telemetry_inner = format!(
                        "perception_seq={} summary={}",
                        session.last_perception_sequence,
                        sanitize_untrusted_text(summary, MAX_UNTRUSTED_TEXT_BYTES.min(360))
                    );
                    let telemetry_block =
                        wrap_untrusted_body_telemetry(body_id, &telemetry_inner, telemetry_budget);
                    if telemetry_block.len() <= remaining {
                        remaining -= telemetry_block.len();
                        out.push(telemetry_block);
                    }
                }
            }
        }

        out
    }
}

fn format_observe_telemetry(body_id: &str, perception: &BodyPerceptionFrame) -> String {
    const ENVELOPE_OVERHEAD: usize = 128;
    let content_budget = MAX_OBSERVE_OUTPUT_BYTES.saturating_sub(ENVELOPE_OVERHEAD);
    let mut rendered = format!(
        "seq={} observed_utc={} frames={} tensors={}",
        perception.sequence,
        format_utc_rfc3339(perception.timestamp_ms),
        perception.frames.len(),
        perception.tensors.len(),
    );

    if !perception.summary_text.trim().is_empty() {
        let summary_budget = content_budget.saturating_sub(rendered.len() + 1).min(2_048);
        if summary_budget > 0 {
            let safe_summary = sanitize_untrusted_text(&perception.summary_text, summary_budget);
            let _ = write!(rendered, "\n{safe_summary}");
        }
    }

    if let Some(ref active) = perception.active_execution
        && let Ok(compact) = serde_json::to_string(active)
        && rendered.len() + compact.len() + 20 <= content_budget
    {
        let _ = write!(rendered, "\nactive_execution: {compact}");
    }

    if !perception.state.is_null()
        && !perception
            .state
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
    {
        let remaining = content_budget.saturating_sub(rendered.len() + 16);
        if let Some(state_line) = format_bounded_json_field("state", &perception.state, remaining) {
            let _ = write!(rendered, "\n{state_line}");
        }
    }

    if !perception.cues.is_empty() {
        let remaining = content_budget.saturating_sub(rendered.len() + 16);
        if let Ok(cues_val) = serde_json::to_value(&perception.cues)
            && let Some(cues_line) = format_bounded_json_field("cues", &cues_val, remaining)
        {
            let _ = write!(rendered, "\n{cues_line}");
        }
    }

    wrap_untrusted_body_telemetry(body_id, &rendered, MAX_OBSERVE_OUTPUT_BYTES)
}

fn format_bounded_json_field(label: &str, value: &Value, budget: usize) -> Option<String> {
    let prefix = format!("{label}: ");
    if budget <= prefix.len() + 32 {
        return None;
    }
    let json_budget = budget - prefix.len();
    let compact = serde_json::to_string(value).ok()?;
    if compact.len() <= json_budget {
        return Some(format!("{prefix}{compact}"));
    }
    // Trim whole object keys or array entries cleanly rather than slicing mid-JSON.
    let mut trimmed = serde_json::Map::new();
    trimmed.insert("truncated".to_owned(), Value::Bool(true));
    trimmed.insert(
        "original_bytes".to_owned(),
        Value::from(compact.len() as u64),
    );
    if let Some(obj) = value.as_object() {
        let mut kept = serde_json::Map::new();
        let mut omitted = Vec::new();
        let mut used = 96_usize;
        for (k, v) in obj {
            let entry_len = serde_json::to_string(v).map_or(usize::MAX, |s| s.len() + k.len() + 6);
            if used.saturating_add(entry_len) <= json_budget {
                kept.insert(k.clone(), v.clone());
                used += entry_len;
            } else {
                omitted.push(Value::String(k.clone()));
            }
        }
        trimmed.insert("fields".to_owned(), Value::Object(kept));
        if !omitted.is_empty() {
            trimmed.insert("omitted_keys".to_owned(), Value::Array(omitted));
        }
    } else if let Some(arr) = value.as_array() {
        let mut kept = Vec::new();
        let mut used = 96_usize;
        for item in arr {
            let item_len = serde_json::to_string(item).map_or(usize::MAX, |s| s.len() + 2);
            if used.saturating_add(item_len) <= json_budget {
                kept.push(item.clone());
                used += item_len;
            } else {
                break;
            }
        }
        trimmed.insert("total_items".to_owned(), Value::from(arr.len() as u64));
        trimmed.insert("items".to_owned(), Value::Array(kept));
    }
    let safe = serde_json::to_string(&Value::Object(trimmed)).ok()?;
    if safe.len() <= json_budget {
        Some(format!("{prefix}{safe}"))
    } else {
        Some(format!(
            "{prefix}{{\"truncated\":true,\"original_bytes\":{}}}",
            compact.len()
        ))
    }
}
