// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-extension sliding-window rate, concurrency, and rolling 24-hour budget limiter backing
//! `inference.generate` guardrails with deterministic [`crate::Clock`] accounting and lazy
//! cold-start seeding from [`Telemetry`].

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use proto::ExtensionId;
use proto::runtime::ExtensionInferenceGuardrails;

use crate::error::{KernelError, Result};
use crate::telemetry::Telemetry;

const MINUTE_WINDOW_MS: i64 = 60_000;
const DAY_WINDOW_MS: i64 = 86_400_000;

#[derive(Default)]
struct ExtensionInferWindow {
    in_flight: usize,
    recent_requests: VecDeque<i64>,
    recent_tokens: VecDeque<(i64, u64)>,
    daily_records: VecDeque<(i64, u64, f64)>,
    daily_seeded: bool,
}

impl ExtensionInferWindow {
    fn prune(&mut self, now_ms: i64) {
        let min_cutoff = now_ms.saturating_sub(MINUTE_WINDOW_MS);
        while self
            .recent_requests
            .front()
            .is_some_and(|&ts| ts <= min_cutoff)
        {
            self.recent_requests.pop_front();
        }
        while self
            .recent_tokens
            .front()
            .is_some_and(|&(ts, _)| ts <= min_cutoff)
        {
            self.recent_tokens.pop_front();
        }
        let day_cutoff = now_ms.saturating_sub(DAY_WINDOW_MS);
        while self
            .daily_records
            .front()
            .is_some_and(|&(ts, _, _)| ts <= day_cutoff)
        {
            self.daily_records.pop_front();
        }
    }

    fn minute_tokens(&self) -> u64 {
        self.recent_tokens
            .iter()
            .fold(0_u64, |acc, &(_, tok)| acc.saturating_add(tok))
    }

    fn daily_totals(&self) -> (u64, f64) {
        self.daily_records
            .iter()
            .fold((0_u64, 0.0_f64), |(toks, cost), &(_, t, c)| {
                (toks.saturating_add(t), cost + c)
            })
    }
}

/// Thread-safe per-extension concurrency, RPM, TPM, and rolling 24h budget enforcer.
#[derive(Default)]
pub(crate) struct ExtensionInferenceLimiter {
    windows: Arc<Mutex<HashMap<ExtensionId, ExtensionInferWindow>>>,
}

impl std::fmt::Debug for ExtensionInferenceLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("ExtensionInferenceLimiter")
            .field("tracked_extensions", &count)
            .finish()
    }
}

/// RAII concurrency slot guard releasing an extension's `in_flight` count on completion or drop.
pub(crate) struct InFlightGuard {
    windows: Arc<Mutex<HashMap<ExtensionId, ExtensionInferWindow>>>,
    ext_id: ExtensionId,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(win) = guard.get_mut(&self.ext_id) {
            win.in_flight = win.in_flight.saturating_sub(1);
        }
    }
}

impl ExtensionInferenceLimiter {
    /// Checks all configured guardrails for `ext_id` and atomically reserves an in-flight slot.
    pub(crate) async fn acquire_permit(
        &self,
        ext_id: &ExtensionId,
        caller: &str,
        guardrails: &ExtensionInferenceGuardrails,
        now_ms: i64,
        telemetry: &dyn Telemetry,
    ) -> Result<InFlightGuard> {
        let needs_daily_seed = (guardrails.max_daily_tokens.is_some()
            || guardrails.max_daily_cost_usd.is_some())
            && !self.is_daily_seeded(ext_id);

        if needs_daily_seed {
            let start_ms = now_ms.saturating_sub(DAY_WINDOW_MS);
            if let Ok(records) = telemetry
                .query_usage(start_ms, now_ms, Some(caller), 10_000)
                .await
            {
                let mut guard = self
                    .windows
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let win = guard.entry(ext_id.clone()).or_default();
                if !win.daily_seeded {
                    win.daily_records.clear();
                    for rec in records {
                        if rec.caller != caller {
                            continue;
                        }
                        let toks = rec.usage.total_context_tokens();
                        let cost = rec.usage.sanitized_cost_usd();
                        if toks > 0 || cost > 0.0 {
                            win.daily_records.push_back((rec.created_at, toks, cost));
                        }
                    }
                    win.daily_records
                        .make_contiguous()
                        .sort_by_key(|(ts, _, _)| *ts);
                    win.daily_seeded = true;
                }
            }
        }

        let mut guard = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let win = guard.entry(ext_id.clone()).or_default();
        win.prune(now_ms);
        check_window_limits(win, caller, guardrails)?;
        win.in_flight = win.in_flight.saturating_add(1);
        win.recent_requests.push_back(now_ms);
        drop(guard);

        Ok(InFlightGuard {
            windows: Arc::clone(&self.windows),
            ext_id: ext_id.clone(),
        })
    }

    /// Records completed (or cancelled partial) token & cost usage into `ext_id`'s sliding windows.
    pub(crate) fn record_usage(
        &self,
        ext_id: &ExtensionId,
        now_ms: i64,
        total_tokens: u64,
        cost_usd: Option<f64>,
    ) {
        let cost = cost_usd
            .filter(|c| c.is_finite() && *c > 0.0)
            .unwrap_or(0.0);
        if total_tokens == 0 && cost <= 0.0 {
            return;
        }
        let mut guard = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let win = guard.entry(ext_id.clone()).or_default();
        win.prune(now_ms);
        if total_tokens > 0 {
            win.recent_tokens.push_back((now_ms, total_tokens));
        }
        if win.daily_seeded {
            win.daily_records.push_back((now_ms, total_tokens, cost));
        }
    }

    /// Clears all in-memory inference limiter state for an uninstalled extension.
    pub(crate) fn clear_extension(&self, ext_id: &ExtensionId) {
        self.windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(ext_id);
    }

    fn is_daily_seeded(&self, ext_id: &ExtensionId) -> bool {
        self.windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(ext_id)
            .is_some_and(|w| w.daily_seeded)
    }
}

fn check_window_limits(
    win: &ExtensionInferWindow,
    caller: &str,
    guardrails: &ExtensionInferenceGuardrails,
) -> Result<()> {
    if guardrails.max_concurrency > 0 && win.in_flight >= guardrails.max_concurrency {
        return Err(KernelError::GuardrailExceeded {
            actor: caller.to_owned(),
            reason: format!(
                "concurrent inference.generate calls reached limit ({})",
                guardrails.max_concurrency
            ),
        });
    }
    if guardrails.max_requests_per_minute > 0
        && win.recent_requests.len() >= guardrails.max_requests_per_minute as usize
    {
        return Err(KernelError::GuardrailExceeded {
            actor: caller.to_owned(),
            reason: format!(
                "inference.generate rate limit exceeded ({} requests/min)",
                guardrails.max_requests_per_minute
            ),
        });
    }
    if guardrails.max_tokens_per_minute > 0 {
        let used_tpm = win.minute_tokens();
        if used_tpm >= guardrails.max_tokens_per_minute {
            return Err(KernelError::GuardrailExceeded {
                actor: caller.to_owned(),
                reason: format!(
                    "inference.generate token rate limit exceeded ({used_tpm} >= {} tokens/min)",
                    guardrails.max_tokens_per_minute
                ),
            });
        }
    }
    let (daily_tokens, daily_cost) = win.daily_totals();
    if let Some(cap) = guardrails.max_daily_tokens
        && daily_tokens >= cap
    {
        return Err(KernelError::GuardrailExceeded {
            actor: caller.to_owned(),
            reason: format!(
                "inference.generate 24h token budget exceeded ({daily_tokens} >= {cap} tokens)"
            ),
        });
    }
    if let Some(cap) = guardrails.max_daily_cost_usd
        && daily_cost >= cap
    {
        return Err(KernelError::GuardrailExceeded {
            actor: caller.to_owned(),
            reason: format!(
                "inference.generate 24h cost budget exceeded (${daily_cost:.4} >= ${cap:.4})"
            ),
        });
    }
    Ok(())
}
