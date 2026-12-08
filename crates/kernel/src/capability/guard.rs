// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Long-horizon execution guardrails: lazy sliding `Heartbeat` idle watchdogs, optional per-run
//! `RunBudget` spend ceilings, and two-stage behavioral `StuckDetector` doom-loop protection.

use std::time::Duration;

use proto::Value;
use proto::capability::CapabilityCall;
use proto::event::Part;
pub use proto::runtime::RunBudget;
use tokio::time::Instant;

pub use crate::cancel::Heartbeat;
pub(crate) use crate::cancel::run_with_idle_timeout;
use crate::telemetry::Usage;

/// Live duration, token, and USD spend tracker enforcing [`RunBudget`].
#[derive(Debug)]
pub(crate) struct BudgetTracker {
    budget: RunBudget,
    started_at: Instant,
    tokens_used: u64,
    cost_usd_used: f64,
}

impl BudgetTracker {
    pub(crate) fn new(budget: RunBudget) -> Self {
        Self {
            budget,
            started_at: Instant::now(),
            tokens_used: 0,
            cost_usd_used: 0.0,
        }
    }

    /// Remaining wall-clock allowance if `max_duration_ms` is configured.
    pub(crate) fn remaining_duration(&self) -> Option<Duration> {
        let max_ms = self.budget.max_duration_ms?;
        let limit = Duration::from_millis(max_ms);
        Some(limit.saturating_sub(self.started_at.elapsed()))
    }

    /// Checks wall-clock ceiling prior to launching the next step.
    pub(crate) fn check_before_step(&self) -> Option<String> {
        if let Some(max_ms) = self.budget.max_duration_ms
            && self.started_at.elapsed() >= Duration::from_millis(max_ms)
        {
            return Some(format!("exceeded max_duration_ms ({max_ms}ms)"));
        }
        None
    }

    /// Records `usage` from a completed inference attempt and returns a breach message if exceeded.
    pub(crate) fn record_and_check_usage(&mut self, usage: &Usage) -> Option<String> {
        self.tokens_used = self
            .tokens_used
            .saturating_add(usage.total_context_tokens());
        self.cost_usd_used += usage.sanitized_cost_usd();

        if let Some(max_tokens) = self.budget.max_tokens
            && self.tokens_used > max_tokens
        {
            return Some(format!(
                "exceeded max_tokens ({} > {max_tokens})",
                self.tokens_used
            ));
        }
        if let Some(max_cost) = self.budget.max_cost_usd
            && max_cost.is_finite()
            && self.cost_usd_used > max_cost
        {
            return Some(format!(
                "exceeded max_cost_usd (${:.6} > ${max_cost:.6})",
                self.cost_usd_used
            ));
        }
        None
    }
}

/// Paired capability invocation and its committed outcome observed by [`StuckDetector`].
#[derive(Debug, Clone, Copy)]
pub struct ObservedCall<'a> {
    /// Capability invocation issued by the model.
    pub call: &'a CapabilityCall,
    /// Result parts committed for `call`.
    pub result_parts: &'a [Part],
    /// Whether `call` resolved as an error.
    pub is_error: bool,
}

/// Behavioral decision emitted by [`StuckDetector`] after inspecting a tool-call step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StuckVerdict {
    /// Agent trajectory is making varied progress.
    Healthy,
    /// Repetitive pattern detected; inject a soft corrective warning into `Context`.
    Warn(String),
    /// Agent ignored corrective warning and persisted in the same loop; abort turn.
    Abort(String),
}

/// Stateful output-aware doom-loop detector catching consecutive no-progress repeats (`A -> A -> A`)
/// and 2-cycle ping-pong oscillations (`A -> B -> A -> B`) while permitting healthy incremental
/// polling whose normalized tool output changes across steps.
// Source: OpenHands `StuckDetector` — https://github.com/All-Hands-AI/OpenHands/blob/main/openhands/controller/stuck.py
// Derived: pattern-matching trailing `(action, normalized_result)` fingerprints to distinguish
// productive long-horizon runs from repetitive loops, paired with warn-before-abort intervention.
#[derive(Debug)]
pub struct StuckDetector {
    warn_threshold: usize,
    abort_threshold: usize,
    history: Vec<u64>,
    warned_in_current_loop: bool,
}

impl StuckDetector {
    /// Creates a [`StuckDetector`] (`warn_threshold == 0` disables loop detection).
    #[must_use]
    pub fn new(warn_threshold: usize, abort_threshold: usize) -> Self {
        let abort = if warn_threshold == 0 {
            0
        } else {
            abort_threshold.max(warn_threshold.saturating_add(1))
        };
        Self {
            warn_threshold,
            abort_threshold: abort,
            history: Vec::new(),
            warned_in_current_loop: false,
        }
    }

    /// Observes a completed step's paired `(call, result_parts, is_error)` outcomes and returns
    /// the behavioral verdict.
    pub fn observe(&mut self, observations: &[ObservedCall<'_>]) -> StuckVerdict {
        if self.warn_threshold == 0 || observations.is_empty() {
            return StuckVerdict::Healthy;
        }

        let fp = fingerprint_step(observations);
        self.history.push(fp);
        let max_history = self.abort_threshold.saturating_mul(2).max(32);
        if self.history.len() > max_history {
            self.history.drain(0..self.history.len() - max_history);
        }

        let identical_streak = self.trailing_identical_count();
        let alternating_cycles = self.trailing_ping_pong_cycles();
        let effective_repeats = identical_streak.max(alternating_cycles);

        if effective_repeats < self.warn_threshold {
            if effective_repeats <= 1 {
                self.warned_in_current_loop = false;
            }
            return StuckVerdict::Healthy;
        }

        if effective_repeats >= self.abort_threshold {
            return StuckVerdict::Abort(format!(
                "stuck in repetitive capability loop ({effective_repeats} consecutive repeats)"
            ));
        }

        if !self.warned_in_current_loop {
            self.warned_in_current_loop = true;
            return StuckVerdict::Warn(format!(
                "<system_reminder>\nDetected {effective_repeats} consecutive identical or oscillating tool calls without progress. Do not repeat the exact same call again; change strategy, inspect intermediate state, or report the blocker.\n</system_reminder>"
            ));
        }

        StuckVerdict::Healthy
    }

    fn trailing_identical_count(&self) -> usize {
        let Some(&last) = self.history.last() else {
            return 0;
        };
        self.history
            .iter()
            .rev()
            .take_while(|&&fp| fp == last)
            .count()
    }

    fn trailing_ping_pong_cycles(&self) -> usize {
        let n = self.history.len();
        if n < 4 {
            return 0;
        }
        let b = self.history[n - 1];
        let a = self.history[n - 2];
        if a == b {
            return 0;
        }
        let mut matched = 2_usize;
        while matched < n {
            let expected = if matched.is_multiple_of(2) { b } else { a };
            if self.history[n - 1 - matched] == expected {
                matched += 1;
            } else {
                break;
            }
        }
        matched / 2
    }
}

/// Monotonic wall-clock / elapsed telemetry keys ignored when normalizing structured JSON tool
/// outputs so a hung process polling with ticking `elapsed_ms`/`silent_for_ms` still hashes
/// identically across no-progress steps.
const VOLATILE_RESULT_KEYS: &[&str] = &[
    "duration_ms",
    "elapsed_ms",
    "latency_ms",
    "now_ms",
    "silent_for_ms",
    "ts_ms",
];

struct FnvHasher(u64);

impl FnvHasher {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    #[inline]
    fn write_byte(&mut self, byte: u8) {
        self.0 ^= u64::from(byte);
        self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_byte(byte);
        }
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.write_bytes(&value.to_le_bytes());
    }

    #[inline]
    fn write_len_prefixed(&mut self, bytes: &[u8]) {
        self.write_u64(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        self.write_bytes(bytes);
    }

    const fn finish(self) -> u64 {
        self.0
    }
}

fn fingerprint_step(observations: &[ObservedCall<'_>]) -> u64 {
    let mut call_hashes: Vec<u64> = observations.iter().map(fingerprint_observation).collect();
    call_hashes.sort_unstable();

    let mut hasher = FnvHasher::new();
    hasher.write_u64(u64::try_from(call_hashes.len()).unwrap_or(u64::MAX));
    for call_hash in call_hashes {
        hasher.write_u64(call_hash);
    }
    hasher.finish()
}

fn fingerprint_observation(obs: &ObservedCall<'_>) -> u64 {
    let mut hasher = FnvHasher::new();
    hasher.write_len_prefixed(obs.call.name.as_bytes());
    hash_json_value(&mut hasher, &obs.call.args, false);
    hasher.write_byte(u8::from(obs.is_error));
    hasher.write_u64(u64::try_from(obs.result_parts.len()).unwrap_or(u64::MAX));
    for part in obs.result_parts {
        hash_result_part(&mut hasher, part);
    }
    hasher.finish()
}

fn hash_result_part(hasher: &mut FnvHasher, part: &Part) {
    match part {
        Part::Text { text } => {
            let trimmed = text.trim();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            {
                hasher.write_byte(0x13);
                hash_json_value(hasher, &parsed, true);
            } else {
                hasher.write_byte(0x10);
                hash_plain_text_result(hasher, trimmed);
            }
        }
        Part::Blob { id, mime, name } => {
            hasher.write_byte(0x11);
            hasher.write_len_prefixed(id.as_str().as_bytes());
            hasher.write_len_prefixed(mime.as_bytes());
            hasher.write_len_prefixed(name.as_deref().unwrap_or("").as_bytes());
        }
        Part::Data { kind, payload } => {
            hasher.write_byte(0x12);
            hasher.write_len_prefixed(kind.as_bytes());
            hash_json_value(hasher, payload, true);
        }
    }
}

/// Hashes plain-text tool output while stripping volatile numeric `key=<digits>` timing fields
/// (`VOLATILE_RESULT_KEYS`) from the leading metadata header line so repeated silent polls of a
/// hung background process (e.g. `workspace` `proc(id)` with ticking `elapsed_ms`/`silent_for_ms`)
/// still hash identically while any new body output produces a distinct fingerprint.
fn hash_plain_text_result(hasher: &mut FnvHasher, trimmed: &str) {
    let (header, body) = match trimmed.split_once('\n') {
        Some((first, rest)) => (first, Some(rest)),
        None => (trimmed, None),
    };
    let mut kept_tokens = 0_u64;
    for token in header.split_ascii_whitespace() {
        let stripped = token.trim_matches(|c| c == '[' || c == ']');
        if let Some((key, val)) = stripped.split_once('=')
            && VOLATILE_RESULT_KEYS.contains(&key)
            && !val.is_empty()
            && val.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        hasher.write_len_prefixed(token.as_bytes());
        kept_tokens += 1;
    }
    hasher.write_u64(kept_tokens);
    match body {
        Some(rest) => {
            hasher.write_byte(0x01);
            hasher.write_len_prefixed(rest.as_bytes());
        }
        None => hasher.write_byte(0x00),
    }
}

fn hash_json_value(hasher: &mut FnvHasher, value: &Value, strip_volatile: bool) {
    match value {
        Value::Null => hasher.write_byte(0x01),
        Value::Bool(b) => {
            hasher.write_byte(0x02);
            hasher.write_byte(u8::from(*b));
        }
        Value::Number(num) => {
            hasher.write_byte(0x03);
            let repr = num.to_string();
            hasher.write_len_prefixed(repr.as_bytes());
        }
        Value::String(s) => {
            hasher.write_byte(0x04);
            hasher.write_len_prefixed(s.as_bytes());
        }
        Value::Array(items) => {
            hasher.write_byte(0x05);
            hasher.write_u64(u64::try_from(items.len()).unwrap_or(u64::MAX));
            for item in items {
                hash_json_value(hasher, item, strip_volatile);
            }
        }
        Value::Object(map) => {
            hasher.write_byte(0x06);
            let mut entries: Vec<(&str, &Value)> = map
                .iter()
                .filter(|(k, _)| !(strip_volatile && VOLATILE_RESULT_KEYS.contains(&k.as_str())))
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            entries.sort_unstable_by_key(|(k, _)| *k);
            hasher.write_u64(u64::try_from(entries.len()).unwrap_or(u64::MAX));
            for (k, v) in entries {
                hasher.write_len_prefixed(k.as_bytes());
                hash_json_value(hasher, v, strip_volatile);
            }
        }
    }
}
