// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-agnostic System-2 Brain activity coalescer (`SignalTopic::Stream` -> `body.activity`).
//!
//! Translates high-frequency token/tool stream frames into compact, deduplicated phase transitions
//! (`thinking`, `tool_running`, `responding`, `idle`) with strictly allowlisted, credential-free
//! `tool_hint` metadata. Never forwards raw `Reasoning` or `Text` transcript payloads.

use proto::Value;
use proto::event::StreamFrame;

use crate::contract::{BodyActivityEvent, BodyActivityPhase, MAX_ACTIVITY_TOOL_HINT_CHARS};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveTool {
    call_id: String,
    name: String,
    hint: Option<String>,
}

/// Per-session in-memory tracker that coalesces noisy `Signal::Stream` bursts into minimal
/// `body.activity` transitions.
#[derive(Debug, Default)]
pub(crate) struct ActivityTracker {
    active_turn_id: Option<u64>,
    turn_started_at_ms: Option<i64>,
    active_tools: Vec<ActiveTool>,
    last_phase: Option<BodyActivityPhase>,
    last_tool_name: Option<String>,
    last_tool_hint: Option<String>,
}

impl ActivityTracker {
    /// Marks a specialist Bot inference turn as started (`BotStatus::Running`).
    pub(crate) fn on_turn_started(&mut self, now_ms: i64) -> Option<BodyActivityEvent> {
        if self.turn_started_at_ms.is_none() {
            self.turn_started_at_ms = Some(now_ms);
        }
        self.active_tools.clear();
        self.transition(BodyActivityPhase::Thinking, None, None, now_ms)
    }

    /// Processes one `Signal::Stream` frame belonging to the bound specialist Bot.
    pub(crate) fn on_stream_frame(
        &mut self,
        turn_id: u64,
        frame: &StreamFrame,
        now_ms: i64,
    ) -> Option<BodyActivityEvent> {
        match frame {
            StreamFrame::TrajectoryBound { .. } => {
                if self.active_turn_id != Some(turn_id) {
                    self.active_turn_id = Some(turn_id);
                    self.turn_started_at_ms = Some(now_ms);
                    self.active_tools.clear();
                }
                self.transition(BodyActivityPhase::Thinking, None, None, now_ms)
            }
            StreamFrame::TrajectoryRebased { .. } => {
                self.active_turn_id = Some(turn_id);
                if self.turn_started_at_ms.is_none() {
                    self.turn_started_at_ms = Some(now_ms);
                }
                self.active_tools.clear();
                self.transition(BodyActivityPhase::Thinking, None, None, now_ms)
            }
            StreamFrame::TrajectoryCoalesced { into_turn_id } => {
                if self.active_turn_id == Some(turn_id) {
                    self.active_turn_id = Some(*into_turn_id);
                    self.active_tools.clear();
                }
                None
            }
            StreamFrame::Reasoning { .. } => {
                self.adopt_turn(turn_id, now_ms);
                if self.active_tools.is_empty() {
                    self.transition(BodyActivityPhase::Thinking, None, None, now_ms)
                } else {
                    None
                }
            }
            StreamFrame::CapabilityCall {
                call_id,
                name,
                args,
            } => {
                self.adopt_turn(turn_id, now_ms);
                if is_reply_tool(name) {
                    return self.transition(BodyActivityPhase::Responding, None, None, now_ms);
                }
                let hint = extract_safe_tool_hint(name, args);
                if let Some(existing) = self.active_tools.iter_mut().find(|t| t.call_id == *call_id)
                {
                    existing.name.clone_from(name);
                    existing.hint.clone_from(&hint);
                } else {
                    self.active_tools.push(ActiveTool {
                        call_id: call_id.clone(),
                        name: name.clone(),
                        hint: hint.clone(),
                    });
                }
                self.transition(
                    BodyActivityPhase::ToolRunning,
                    Some(name.clone()),
                    hint,
                    now_ms,
                )
            }
            StreamFrame::CapabilityResult { call_id, .. } => {
                self.active_tools.retain(|t| t.call_id != *call_id);
                if let Some(top) = self.active_tools.last().cloned() {
                    self.transition(
                        BodyActivityPhase::ToolRunning,
                        Some(top.name),
                        top.hint,
                        now_ms,
                    )
                } else if self.turn_started_at_ms.is_some()
                    && self.last_phase != Some(BodyActivityPhase::Idle)
                {
                    self.transition(BodyActivityPhase::Thinking, None, None, now_ms)
                } else {
                    None
                }
            }
            StreamFrame::Text { text } => {
                self.adopt_turn(turn_id, now_ms);
                if !text.trim().is_empty() && self.active_tools.is_empty() {
                    self.transition(BodyActivityPhase::Responding, None, None, now_ms)
                } else {
                    None
                }
            }
            StreamFrame::Error { .. } => None,
            StreamFrame::End { .. } => {
                if self.active_turn_id.is_some_and(|cur| cur != turn_id) {
                    return None;
                }
                self.reset_to_idle(now_ms)
            }
        }
    }

    /// Marks the bound specialist Bot turn or lease as finished (`Idle`).
    pub(crate) fn on_turn_ended(&mut self, now_ms: i64) -> Option<BodyActivityEvent> {
        self.reset_to_idle(now_ms)
    }

    /// Clears local tracker state on Body transport reset without emitting on a closed channel.
    pub(crate) fn reset_silent(&mut self) {
        *self = Self::default();
    }

    fn adopt_turn(&mut self, turn_id: u64, now_ms: i64) {
        if self.active_turn_id != Some(turn_id) {
            self.active_turn_id = Some(turn_id);
            if self.turn_started_at_ms.is_none() {
                self.turn_started_at_ms = Some(now_ms);
            }
        }
    }

    fn reset_to_idle(&mut self, now_ms: i64) -> Option<BodyActivityEvent> {
        self.active_turn_id = None;
        self.turn_started_at_ms = None;
        self.active_tools.clear();
        if self.last_phase.is_none() || self.last_phase == Some(BodyActivityPhase::Idle) {
            self.last_phase = Some(BodyActivityPhase::Idle);
            self.last_tool_name = None;
            self.last_tool_hint = None;
            return None;
        }
        self.last_phase = Some(BodyActivityPhase::Idle);
        self.last_tool_name = None;
        self.last_tool_hint = None;
        Some(BodyActivityEvent {
            phase: BodyActivityPhase::Idle,
            turn_id: None,
            tool_name: None,
            tool_hint: None,
            started_at_ms: None,
            timestamp_ms: now_ms,
        })
    }

    fn transition(
        &mut self,
        phase: BodyActivityPhase,
        tool_name: Option<String>,
        tool_hint: Option<String>,
        now_ms: i64,
    ) -> Option<BodyActivityEvent> {
        if self.last_phase == Some(phase)
            && self.last_tool_name == tool_name
            && self.last_tool_hint == tool_hint
        {
            return None;
        }
        self.last_phase = Some(phase);
        self.last_tool_name.clone_from(&tool_name);
        self.last_tool_hint.clone_from(&tool_hint);
        Some(BodyActivityEvent {
            phase,
            turn_id: self.active_turn_id,
            tool_name,
            tool_hint,
            started_at_ms: self.turn_started_at_ms,
            timestamp_ms: now_ms,
        })
    }
}

fn is_reply_tool(name: &str) -> bool {
    name == "talk" || name.ends_with("__chat")
}

/// Strictly allowlisted, credential-free short hint extracted from a capability invocation.
///
/// Never reads passwords, tokens, raw messages, file bodies, or arbitrary JSON arguments.
fn extract_safe_tool_hint(tool_name: &str, args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    let short_name = tool_name
        .rsplit_once("__")
        .map_or(tool_name, |(_, suffix)| suffix);

    let raw = match short_name {
        "exec" => {
            let cmd = obj.get("cmd").and_then(Value::as_str)?;
            let skeleton = extract_exec_skeleton(cmd)?;
            if obj
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                format!("bg:{skeleton}")
            } else {
                skeleton
            }
        }
        "read_skill" => {
            let skill = safe_ident(obj.get("name").and_then(Value::as_str))?;
            match safe_rel_path(obj.get("path").and_then(Value::as_str)) {
                Some(path) => format!("{skill}/{path}"),
                None => skill,
            }
        }
        "query" => {
            let kind = safe_ident(obj.get("kind").and_then(Value::as_str))?;
            match safe_ident(obj.get("format").and_then(Value::as_str)) {
                Some(fmt) => format!("{kind}:{fmt}"),
                None => kind,
            }
        }
        "act" => {
            let action = safe_ident(obj.get("action").and_then(Value::as_str))?;
            match safe_ident(obj.get("mode").and_then(Value::as_str)) {
                Some(mode) => format!("{action}:{mode}"),
                None => action,
            }
        }
        "design_blueprint" => {
            if obj.get("dry_run").and_then(Value::as_bool).unwrap_or(false) {
                "dry_run".to_owned()
            } else if obj
                .get("preview_interior")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "preview_interior".to_owned()
            } else {
                "commit".to_owned()
            }
        }
        "inspect_blueprint" => {
            if obj
                .get("include_interior")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "interior".to_owned()
            } else {
                "summary".to_owned()
            }
        }
        "observe" | "materials" | "set_directive" | "stop" | "pin_waypoint" | "update_project" => {
            safe_ident(obj.get("mode").and_then(Value::as_str))
                .or_else(|| safe_ident(obj.get("kind").and_then(Value::as_str)))
                .unwrap_or_default()
        }
        _ => return None,
    };

    sanitize_hint(&raw)
}

/// Extracts only the non-secret executable + safe subcommand skeleton from a shell `exec` command.
fn extract_exec_skeleton(cmd: &str) -> Option<String> {
    let first_segment = cmd
        .split(['\n', ';', '|'])
        .flat_map(|seg| seg.split("&&"))
        .map(str::trim)
        .find(|seg| !seg.is_empty() && !is_shell_preamble(seg))?;

    let tokens: Vec<&str> = first_segment
        .split_whitespace()
        .skip_while(|tok| is_env_assignment(tok))
        .collect();
    let head = *tokens.first()?;
    let bin = basename_token(head)?;

    if bin == "om-call" {
        return Some(extract_om_call_skeleton(&tokens[1..]));
    }
    if matches!(bin, "python" | "python3" | "node" | "bash" | "sh" | "uv") {
        // Look for the first safe script filename token (e.g. `mc_toolkit.py`), ignoring inline `-c`.
        for tok in tokens.iter().skip(1) {
            if *tok == "-c" || *tok == "-e" {
                return Some(bin.to_owned());
            }
            if tok.starts_with('-') {
                continue;
            }
            if let Some(script) = basename_token(tok)
                && is_safe_token(script)
            {
                return Some(format!("{bin} {script}"));
            }
            break;
        }
        return Some(bin.to_owned());
    }

    if is_safe_token(bin) {
        Some(bin.to_owned())
    } else {
        None
    }
}

fn extract_om_call_skeleton(args: &[&str]) -> String {
    let mut parts = vec!["om-call".to_owned()];
    let mut skip_next = false;
    let mut positional_count = 0usize;
    let mut saw_dry_run = false;
    let mut kind_value: Option<String> = None;
    let mut action_value: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i];
        if skip_next {
            skip_next = false;
            i += 1;
            continue;
        }
        if matches!(tok, "-o" | "--output" | "--save-blobs" | "--blob-file") {
            skip_next = true;
            i += 1;
            continue;
        }
        if tok == "--dry-run" {
            saw_dry_run = true;
            i += 1;
            continue;
        }
        if let Some(val) = tok.strip_prefix("--kind=") {
            kind_value = safe_ident(Some(val));
            i += 1;
            continue;
        }
        if tok == "--kind" {
            kind_value = safe_ident(args.get(i + 1).copied());
            skip_next = true;
            i += 1;
            continue;
        }
        if let Some(val) = tok.strip_prefix("--action=") {
            action_value = safe_ident(Some(val));
            i += 1;
            continue;
        }
        if tok == "--action" {
            action_value = safe_ident(args.get(i + 1).copied());
            skip_next = true;
            i += 1;
            continue;
        }
        if tok.starts_with('-') {
            if !tok.contains('=') && args.get(i + 1).is_some_and(|next| !next.starts_with('-')) {
                skip_next = true;
            }
            i += 1;
            continue;
        }
        if positional_count < 2 && is_safe_token(tok) {
            parts.push(tok.to_owned());
            positional_count += 1;
        }
        i += 1;
    }

    if let Some(kind) = kind_value {
        parts.push(format!("kind={kind}"));
    }
    if let Some(action) = action_value {
        parts.push(format!("action={action}"));
    }
    if saw_dry_run {
        parts.push("dry_run".to_owned());
    }
    parts.join(" ")
}

fn is_shell_preamble(seg: &str) -> bool {
    seg.starts_with("set ")
        || seg.starts_with("cd ")
        || seg.starts_with("export ")
        || seg.starts_with("mkdir ")
        || seg.starts_with('#')
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((key, _)) = tok.split_once('=') else {
        return false;
    };
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn basename_token(raw: &str) -> Option<&str> {
    let trimmed = raw.trim_matches(['"', '\'']);
    let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if name.is_empty() || name.contains('$') {
        None
    } else {
        Some(name)
    }
}

fn is_safe_token(tok: &str) -> bool {
    !tok.is_empty()
        && tok.len() <= 48
        && tok
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

fn safe_ident(raw: Option<&str>) -> Option<String> {
    let val = raw?.trim();
    if is_safe_token(val) {
        Some(val.to_owned())
    } else {
        None
    }
}

fn safe_rel_path(raw: Option<&str>) -> Option<String> {
    let val = raw?.trim();
    if val.is_empty() || val.len() > 64 || val.contains("..") || val.starts_with('/') {
        return None;
    }
    if val
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
    {
        Some(val.to_owned())
    } else {
        None
    }
}

fn sanitize_hint(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_ACTIVITY_TOOL_HINT_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}
