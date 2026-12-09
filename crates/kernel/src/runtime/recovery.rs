// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative step-level inference recovery (`RecoveryClass::ContextHealing`) decoupled from
//! [`super::turn::run_turn`].
//!
//! All transient transport retries and failover live strictly inside `crates/oracle`; this module
//! owns bounded context-mutation healing so `turn.rs` stays pure step control flow and future
//! healing stages (such as historical media pruning) plug into [`ContextHealingStage`] directly.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use crate::cancel::CancelToken;
use crate::capability::BudgetTracker;
use crate::error::{KernelError, RecoveryClass, Result};
use crate::oracle::{Context, InferDelta, InferOutcome, InferRequest};
use crate::runtime::align::trim_context_for_overflow;
use crate::runtime::media_prune::prune_historical_media_for_overflow;
use crate::runtime::turn::{TurnDeps, TurnHost};
use crate::telemetry::TelemetryEntry;

const MAX_CONTEXT_TRIM_ATTEMPTS: usize = 2;

/// Ordered, bounded stages executed when an inference step fails with
/// [`RecoveryClass::ContextHealing`] before any output delta was emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextHealingStage {
    /// Stage 0: Zero-LLM-cost pruning of older `Part::Blob` references (`prune_historical_media_for_overflow`).
    PruneHistoricalMedia,
    /// Stage 1: Same-model emergency compaction (`TurnHost::emergency_compact`).
    EmergencyCompact,
    /// Stage 2: Deterministic atomic step/group trimming (`trim_context_for_overflow`).
    DeterministicTrim,
}

impl ContextHealingStage {
    #[inline]
    const fn as_str(self) -> &'static str {
        match self {
            Self::PruneHistoricalMedia => "prune_historical_media",
            Self::EmergencyCompact => "emergency_compact",
            Self::DeterministicTrim => "deterministic_trim",
        }
    }
}

#[derive(Default)]
struct ContextHealingState {
    pruned_media: bool,
    compacted: bool,
    trim_attempts: usize,
}

impl ContextHealingState {
    async fn try_heal<H: TurnHost>(
        &mut self,
        host: &mut H,
        ctx: &mut Context,
        step_cancel: &CancelToken,
    ) -> Result<Option<(ContextHealingStage, usize)>> {
        if !self.pruned_media {
            self.pruned_media = true;
            if prune_historical_media_for_overflow(ctx) {
                return Ok(Some((ContextHealingStage::PruneHistoricalMedia, 1)));
            }
        }

        if !self.compacted {
            self.compacted = true;
            match host.emergency_compact(ctx, step_cancel).await {
                Ok(true) => {
                    // Re-strip historical blobs so reloading remaining events from `EventStore`
                    // after compaction never resurrects media already shed by Stage-0.
                    let _ = prune_historical_media_for_overflow(ctx);
                    return Ok(Some((ContextHealingStage::EmergencyCompact, 1)));
                }
                Err(KernelError::Cancelled) => return Err(KernelError::Cancelled),
                Ok(false) | Err(_) => {}
            }
        }

        if self.trim_attempts < MAX_CONTEXT_TRIM_ATTEMPTS && trim_context_for_overflow(ctx) {
            self.trim_attempts += 1;
            return Ok(Some((
                ContextHealingStage::DeterministicTrim,
                self.trim_attempts,
            )));
        }

        Ok(None)
    }
}

/// Runs a single model inference step guarded by [`BudgetTracker::remaining_duration`] and
/// bounded [`RecoveryClass::ContextHealing`] recovery.
pub(crate) async fn infer_with_recovery<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &mut H,
    ctx: &mut Context,
    budget_tracker: &BudgetTracker,
    step_cancel: &CancelToken,
) -> Result<InferOutcome> {
    let mut healing = ContextHealingState::default();

    loop {
        let emitted_delta = AtomicBool::new(false);
        let res =
            run_single_infer_attempt(deps, host, ctx, budget_tracker, step_cancel, &emitted_delta)
                .await;

        let Err(err) = res else {
            return res;
        };
        if emitted_delta.load(Ordering::Acquire) {
            return Err(err);
        }

        match err.oracle_recovery_class() {
            Some(RecoveryClass::ContextHealing) => {
                if let Some((stage, attempt)) = healing.try_heal(host, ctx, step_cancel).await? {
                    deps.telemetry.record(TelemetryEntry::Trace {
                        kind: "runtime.recovery".to_owned(),
                        payload: json!({
                            "actor": host.actor_id(),
                            "class": RecoveryClass::ContextHealing.as_str(),
                            "stage": stage.as_str(),
                            "attempt": attempt,
                            "remaining_items": ctx.items.len(),
                        }),
                        created_at: deps.clock.now_ms(),
                    });
                    continue;
                }
                return Err(err);
            }
            Some(RecoveryClass::Transient | RecoveryClass::Terminal) | None => return Err(err),
        }
    }
}

async fn run_single_infer_attempt<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &H,
    ctx: &Context,
    budget_tracker: &BudgetTracker,
    step_cancel: &CancelToken,
    emitted_delta: &AtomicBool,
) -> Result<InferOutcome> {
    let on_delta = |delta: InferDelta<'_>| {
        emitted_delta.store(true, Ordering::Release);
        host.on_delta(delta);
    };
    let req = InferRequest {
        model: deps.model,
        context: ctx,
        capabilities: deps.capability_specs,
        temperature: None,
        max_tokens: None,
        reasoning_effort: deps.reasoning_effort,
        extra: None,
    };

    let fut = deps
        .infer
        .infer_step(host.actor_id(), req, step_cancel, &on_delta);
    if let Some(remaining) = budget_tracker.remaining_duration() {
        if let Ok(inner) = tokio::time::timeout(remaining, fut).await {
            inner
        } else {
            step_cancel.cancel();
            let max_ms = deps.budget.max_duration_ms.unwrap_or(0);
            Err(KernelError::GuardrailExceeded {
                actor: host.actor_id().to_owned(),
                reason: format!("exceeded max_duration_ms ({max_ms}ms)"),
            })
        }
    } else {
        fut.await
    }
}
