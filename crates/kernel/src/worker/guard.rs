// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Long-horizon execution guardrails: lazy sliding `Heartbeat` idle watchdogs, optional per-job
//! `JobBudget` ceilings, and two-stage behavioral `StuckDetector` doom-loop protection.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use proto::capability::CapabilityCall;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::telemetry::Usage;

#[derive(Debug)]
struct HeartbeatInner {
    origin: Instant,
    last_beat_ns: AtomicU64,
}

/// Cheaply cloneable liveness handle resetting `capability_idle_timeout` on progress.
// Source: Netty `IdleStateHandler` lazy deadline pattern —
// https://github.com/netty/netty/blob/4.1/handler/src/main/java/io/netty/handler/timeout/IdleStateHandler.java
// Derived: recording monotonic elapsed nanoseconds in an AtomicU64 on hot-path `touch()` avoids
// resetting timer-wheel entries on every stdout/progress packet; the timer wakes only once per window.
#[derive(Debug, Clone)]
pub struct Heartbeat(Arc<HeartbeatInner>);

impl Default for Heartbeat {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Heartbeat {
    /// Creates a fresh [`Heartbeat`] anchored at the current monotonic instant.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(HeartbeatInner {
            origin: Instant::now(),
            last_beat_ns: AtomicU64::new(0),
        }))
    }

    /// Signals live progress in `O(1)` (~5ns lock-free store), extending the idle watchdog window.
    #[inline]
    pub fn touch(&self) {
        let elapsed_ns = u64::try_from(self.0.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.0.last_beat_ns.fetch_max(elapsed_ns, Ordering::Release);
    }

    /// Returns the monotonic duration elapsed since the most recent [`Heartbeat::touch`].
    #[inline]
    pub(super) fn idle_duration(&self) -> Duration {
        let now_ns = u64::try_from(self.0.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let last_ns = self.0.last_beat_ns.load(Ordering::Acquire);
        Duration::from_nanos(now_ns.saturating_sub(last_ns))
    }
}

/// Marker returned when [`run_with_idle_timeout`] observes no [`Heartbeat::touch`] for an entire window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct IdleTimedOut;

/// Polls `fut` under a sliding `idle_timeout` window (`Duration::ZERO` disables the watchdog).
///
/// Whenever `heartbeat.touch()` is called, the deadline slides forward lazily without interrupting `fut`.
pub(super) async fn run_with_idle_timeout<F>(
    idle_timeout: Duration,
    heartbeat: &Heartbeat,
    fut: F,
) -> Result<F::Output, IdleTimedOut>
where
    F: Future,
{
    if idle_timeout.is_zero() {
        return Ok(fut.await);
    }

    heartbeat.touch();
    tokio::pin!(fut);

    loop {
        let idle = heartbeat.idle_duration();
        let Some(remaining) = idle_timeout.checked_sub(idle) else {
            return Err(IdleTimedOut);
        };
        if remaining.is_zero() {
            return Err(IdleTimedOut);
        }

        tokio::select! {
            biased;
            output = &mut fut => return Ok(output),
            () = tokio::time::sleep(remaining) => {}
        }
    }
}

/// Optional resource ceilings for an autonomous `SubTask`.
///
/// All fields default to `None` so multi-hour coding or autonomous research jobs are governed by
/// [`Heartbeat`] liveness and [`StuckDetector`] rather than arbitrary low step/time cliffs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobBudget {
    /// Optional upper bound on inference-and-capability steps (`None` = no step ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Optional wall-clock execution limit in milliseconds (`None` = no wall-clock ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_ms: Option<u64>,
    /// Optional cumulative token budget (`total_input_tokens + total_output_tokens`) across steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Optional cumulative USD cost ceiling across steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
}

impl JobBudget {
    /// Overlays explicit `Some(...)` fields from `self` onto `fallback` defaults.
    #[must_use]
    pub fn merged_with(&self, fallback: &Self) -> Self {
        Self {
            max_steps: self.max_steps.or(fallback.max_steps),
            max_duration_ms: self.max_duration_ms.or(fallback.max_duration_ms),
            max_tokens: self.max_tokens.or(fallback.max_tokens),
            max_cost_usd: self.max_cost_usd.or(fallback.max_cost_usd),
        }
    }
}

/// Live step, duration, token, and USD spend tracker enforcing [`JobBudget`].
#[derive(Debug)]
pub(super) struct BudgetTracker {
    budget: JobBudget,
    started_at: Instant,
    tokens_used: u64,
    cost_usd_used: f64,
}

impl BudgetTracker {
    pub(super) fn new(budget: JobBudget) -> Self {
        Self {
            budget,
            started_at: Instant::now(),
            tokens_used: 0,
            cost_usd_used: 0.0,
        }
    }

    /// Remaining wall-clock allowance if `max_duration_ms` is configured.
    pub(super) fn remaining_duration(&self) -> Option<Duration> {
        let max_ms = self.budget.max_duration_ms?;
        let limit = Duration::from_millis(max_ms);
        Some(limit.saturating_sub(self.started_at.elapsed()))
    }

    /// Checks step and wall-clock ceilings prior to launching `step_index` (`0`-based).
    pub(super) fn check_before_step(&self, step_index: usize) -> Option<String> {
        if let Some(max_steps) = self.budget.max_steps
            && step_index >= max_steps
        {
            return Some(format!("exceeded max_steps ({max_steps})"));
        }
        if let Some(max_ms) = self.budget.max_duration_ms
            && self.started_at.elapsed() >= Duration::from_millis(max_ms)
        {
            return Some(format!("exceeded max_duration_ms ({max_ms}ms)"));
        }
        None
    }

    /// Records `usage` from a completed inference attempt and returns a breach message if exceeded.
    pub(super) fn record_and_check_usage(&mut self, usage: &Usage) -> Option<String> {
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

/// Behavioral decision emitted by [`StuckDetector`] after inspecting a tool-call step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StuckVerdict {
    /// Agent trajectory is making varied progress.
    Healthy,
    /// Repetitive pattern detected; inject a soft corrective warning into `Context`.
    Warn(String),
    /// Agent ignored corrective warning and persisted in the same loop; abort turn.
    Abort(String),
}

/// Stateful doom-loop detector catching consecutive identical calls (`A -> A -> A`) and
/// 2-cycle ping-pong oscillations (`A -> B -> A -> B`).
// Source: OpenHands `StuckDetector` — https://github.com/All-Hands-AI/OpenHands/blob/main/openhands/controller/stuck.py
// Derived: pattern-matching trailing action fingerprints to distinguish productive long-horizon runs
// from repetitive loops, paired with warn-before-abort intervention.
#[derive(Debug)]
pub(super) struct StuckDetector {
    warn_threshold: usize,
    abort_threshold: usize,
    history: Vec<u64>,
    warned_in_current_loop: bool,
}

impl StuckDetector {
    pub(super) fn new(warn_threshold: usize, abort_threshold: usize) -> Self {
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

    pub(super) fn observe(&mut self, calls: &[CapabilityCall], all_errored: bool) -> StuckVerdict {
        if self.warn_threshold == 0 || calls.is_empty() {
            return StuckVerdict::Healthy;
        }

        let fp = fingerprint_calls(calls, all_errored);
        self.history.push(fp);
        if self.history.len() > 32 {
            self.history.drain(0..self.history.len() - 32);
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
                "[kernel guardrail] Detected {effective_repeats} consecutive identical or oscillating capability calls without progress. Do not repeat the exact same call again; change strategy, inspect intermediate state, or report the blocker."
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

fn fingerprint_calls(calls: &[CapabilityCall], all_errored: bool) -> u64 {
    let mut signatures: Vec<String> = calls
        .iter()
        .map(|c| {
            let scope = c.target.as_ref().map_or("", proto::SourceId::as_str);
            let args_json = serde_json::to_string(&c.args).unwrap_or_default();
            format!("{scope}:{}:{args_json}", c.name)
        })
        .collect();
    signatures.sort();

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash ^= u64::from(all_errored);
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    for sig in signatures {
        for byte in sig.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
