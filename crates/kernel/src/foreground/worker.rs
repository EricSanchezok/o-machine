// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-trajectory Foreground execution worker driving unified [`crate::runtime::run_turn`],
//! Early Semantic Barrier (`Immediate`), `TryCommit` validation + FIFO leased flush + bounded
//! partial-flush recovery, atomic `commit_foreground`, and starvation-free rebase retries.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use proto::capability::CapabilityCall;
use proto::event::{Event, EventKind, Part, StreamFrame};
use proto::signal::Signal;
use proto::{Actor, ModelSlot};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::capability::{
    BatchDeps, Caller, ExecutionMode, ResourceAccess, RunBudget, StagedAction,
    execute_staged_action,
};
use crate::error::{KernelError, Result, StoreErrorKind};
use crate::foreground::commutativity::{TrajectoryFootprint, ValidationVerdict};
use crate::foreground::context::{
    ForegroundContextBuild, ForegroundItemsProjection, build_foreground_context,
    capture_foreground_snapshot, project_foreground_items,
};
use crate::foreground::coordinator::{ActiveTrajectory, CoordinatorCore, LeaseGuard};
use crate::foreground::trajectory::{SpeculativeTrajectory, envelopes_to_triggers};
use crate::oracle::{Context, InferDelta, ModelSpec};
use crate::runtime::{
    BarrierDecision, Envelope, LiveConfigSnapshot, TurnDeps, TurnHost, TurnOutcome, TurnSurface,
    run_turn,
};
use crate::store::{
    ForegroundCommitOutcome, flatten_parts_preview, pending_channel_key, pin_event_blobs,
};
use crate::telemetry::{TelemetryEntry, Usage};

const MAX_FLUSH_ERROR_PREVIEW_BYTES: usize = 240;

/// Terminal outcome reported by a spawned trajectory worker back to [`super::TrajectoryCoordinator`].
pub(crate) enum WorkerExit {
    Completed(Option<Event>),
    Aborted(Option<Event>),
    Coalesced,
    Error(KernelError),
}

struct FlushedActionOutcome {
    call_id: String,
    tool: String,
    is_error: bool,
    error_preview: Option<String>,
}

#[derive(Default)]
struct FlushReport {
    outcomes: Vec<FlushedActionOutcome>,
}

impl FlushReport {
    fn has_failures(&self) -> bool {
        self.outcomes.iter().any(|o| o.is_error)
    }
}

enum CommitAttempt {
    Done(Box<WorkerExit>),
    ResumeTurn,
    Rebase {
        next_retry: u32,
        keep_lease: Option<LeaseGuard>,
    },
}

/// Executes one Foreground trajectory across optional rebases until commit, coalescing, cancel, or error.
pub(crate) async fn run_trajectory_worker(
    core: Arc<CoordinatorCore>,
    handle: Arc<ActiveTrajectory>,
    start_leased: bool,
) -> WorkerExit {
    let mut held_lease: Option<LeaseGuard> = None;
    let mut next_leased = start_leased;
    let mut retry_count: u32 = 0;
    let mut announced_envelopes: usize = 0;

    loop {
        if next_leased && held_lease.is_none() {
            match core
                .acquire_lease(handle.turn_id, retry_count > 0, &handle.turn_abort)
                .await
            {
                Ok(lease) => held_lease = Some(lease),
                Err(KernelError::Cancelled) => {
                    return finish_cancelled_before_run(&core, &handle);
                }
                Err(err) => {
                    let ch_ids = collect_envelope_channel_ids(&handle.current_envelopes());
                    return finish_error(&core, &handle, &ch_ids, err).await;
                }
            }
        } else if !next_leased
            && let Err(KernelError::Cancelled) = core
                .wait_until_lease_free_or_held(handle.turn_id, &handle.turn_abort)
                .await
        {
            return finish_cancelled_before_run(&core, &handle);
        }

        let cfg = core.live_config.snapshot();
        let (mut host, mut ctx, surface) = match prepare_attempt(
            &core,
            &handle,
            &cfg,
            held_lease.take(),
            retry_count,
            announced_envelopes,
        )
        .await
        {
            Ok(ready) => ready,
            Err(KernelError::Cancelled) => return finish_cancelled_before_run(&core, &handle),
            Err(err) => {
                let ch_ids = collect_envelope_channel_ids(&handle.current_envelopes());
                return finish_error(&core, &handle, &ch_ids, err).await;
            }
        };

        let (default_model, default_effort) = cfg.resolve_slot(ModelSlot::Default);
        let deps = TurnDeps {
            model: default_model,
            reasoning_effort: default_effort,
            capability_specs: &surface.capabilities,
            bot_policy: None,
            bot_labels: None,
            budget: RunBudget::default(),
            capability_idle_timeout: cfg.capability_idle_timeout,
            stuck_warn_threshold: cfg.stuck_warn_threshold,
            stuck_abort_threshold: cfg.stuck_abort_threshold,
            max_inline_bytes: cfg.max_inline_result_bytes,
            infer: &core.infer,
            registry: &core.capabilities,
            hooks: &core.hooks,
            blobs: &core.blobs,
            telemetry: &core.telemetry,
            clock: &core.clock,
            metrics: &core.metrics,
        };

        // Inner loop handles late-arriving coalesced inputs before lease grant and the single-pass
        // leased recovery step on partial external flush failure without rebuilding `ctx`.
        loop {
            if !handle.inbox.is_empty() {
                let late = handle.inbox.drain_ready();
                if let Err(err) = host.record_envelopes(&mut ctx, late).await {
                    let ch_ids = host.trajectory.channel_event_ids();
                    host.trajectory.discard_staged_actions();
                    host.held_lease = None;
                    return finish_error(&core, &handle, &ch_ids, err).await;
                }
            }

            let turn_outcome = run_turn(
                &deps,
                &mut host,
                &handle.inbox,
                &mut ctx,
                &handle.turn_abort,
            )
            .await;
            match handle_turn_outcome(&mut host, &mut ctx, retry_count, turn_outcome).await {
                CommitAttempt::Done(exit) => return *exit,
                CommitAttempt::ResumeTurn => {}
                CommitAttempt::Rebase {
                    next_retry,
                    keep_lease,
                } => {
                    retry_count = next_retry;
                    next_leased = keep_lease.is_some();
                    held_lease = keep_lease;
                    announced_envelopes = host.announced_envelopes;
                    break;
                }
            }
        }
    }
}

async fn prepare_attempt(
    core: &Arc<CoordinatorCore>,
    handle: &Arc<ActiveTrajectory>,
    cfg: &Arc<LiveConfigSnapshot>,
    held_lease: Option<LeaseGuard>,
    retry_count: u32,
    previously_announced: usize,
) -> Result<(ForegroundTurnHost, Context, TurnSurface)> {
    let model_spec = core
        .oracle
        .model(&cfg.default_model)
        .unwrap_or_else(|| ModelSpec::fallback(&cfg.default_model));
    let snapshot = capture_foreground_snapshot(core.events.as_ref(), &core.compactor).await?;
    let base_version = snapshot.version;
    let initial_envelopes = handle.snapshot_for_attempt();
    let announced_envelopes = initial_envelopes.len();
    let new_triggers = if retry_count == 0 {
        envelopes_to_triggers(&initial_envelopes)
    } else if initial_envelopes.len() > previously_announced {
        envelopes_to_triggers(&initial_envelopes[previously_announced..])
    } else {
        Vec::new()
    };

    let trajectory = SpeculativeTrajectory::new(snapshot, held_lease.is_some(), initial_envelopes);
    handle.update_footprint(TrajectoryFootprint::from_trajectory(&trajectory));

    if retry_count == 0 {
        core.data_plane.broadcast_stream(
            handle.turn_id,
            &StreamFrame::TrajectoryBound {
                triggers: new_triggers,
                base_version,
            },
        );
    } else {
        core.data_plane.broadcast_stream(
            handle.turn_id,
            &StreamFrame::TrajectoryRebased {
                base_version,
                retry: retry_count,
            },
        );
        if !new_triggers.is_empty() {
            core.data_plane.broadcast_stream(
                handle.turn_id,
                &StreamFrame::TrajectoryBound {
                    triggers: new_triggers,
                    base_version,
                },
            );
        }
    }

    let surface =
        TurnSurface::for_foreground(&core.capabilities, &core.skills, core.oracle.as_ref(), cfg);
    let active_sources = core.data_plane.active_sources();
    let bots_roster = core.bots.roster_snapshot();
    let media_cache_ttl_ms = i64::try_from(cfg.media_cache_ttl.as_millis()).unwrap_or(i64::MAX);
    let pending_items = trajectory.context_items();

    let (ctx, next_media_watermark) = build_foreground_context(ForegroundContextBuild {
        model: &model_spec,
        surface: &surface,
        snapshot: trajectory.snapshot(),
        media_pruned_through_id: core.media_pruned_through_id.load(Ordering::Acquire),
        media_cache_ttl_ms,
        media_keep_recent_turns: cfg.media_keep_recent_turns,
        turn_id: handle.turn_id,
        trigger_parts: trajectory.trigger_parts(),
        trigger_sources: trajectory.trigger_sources(),
        pending_items: &pending_items,
        hooks: core.hooks.as_ref(),
        max_dynamic_bytes: cfg.max_dynamic_hook_bytes,
        active_sources: &active_sources,
        bots_roster: &bots_roster,
        now_ms: core.clock.now_ms(),
        cancel: &handle.turn_abort,
        events: core.events.as_ref(),
        telemetry: core.telemetry.as_ref(),
        clock: core.clock.as_ref(),
    })
    .await?;
    core.media_pruned_through_id
        .fetch_max(next_media_watermark, Ordering::AcqRel);

    let host = ForegroundTurnHost {
        core: Arc::clone(core),
        handle: Arc::clone(handle),
        cfg: Arc::clone(cfg),
        actor_id: "foreground".to_owned(),
        turn_id: handle.turn_id,
        max_context_tokens: model_spec.max_context_tokens,
        last_used_tokens: 0,
        media_pruned_through_id: next_media_watermark,
        announced_envelopes,
        trajectory,
        held_lease,
    };
    Ok((host, ctx, surface))
}

async fn handle_turn_outcome(
    host: &mut ForegroundTurnHost,
    ctx: &mut Context,
    retry_count: u32,
    turn_outcome: Result<TurnOutcome>,
) -> CommitAttempt {
    match turn_outcome {
        Ok(TurnOutcome::Completed { .. }) => try_commit(host, ctx, retry_count).await,
        Ok(TurnOutcome::NeedsRebase) => prepare_rebase(host, retry_count),
        Ok(TurnOutcome::Aborted { .. }) | Err(KernelError::Cancelled) => {
            CommitAttempt::Done(Box::new(finish_aborted_turn(host).await))
        }
        Err(err) => {
            host.trajectory.discard_staged_actions();
            host.held_lease = None;
            let ch_ids = host.trajectory.channel_event_ids();
            CommitAttempt::Done(Box::new(
                finish_error(&host.core, &host.handle, &ch_ids, err).await,
            ))
        }
    }
}

fn prepare_rebase(host: &mut ForegroundTurnHost, retry_count: u32) -> CommitAttempt {
    host.trajectory.discard_staged_actions();
    let next_retry = retry_count.saturating_add(1);
    let escalate = next_retry >= host.cfg.foreground_concurrency.max_rebase_retries;
    let keep_lease = if escalate {
        host.held_lease.take()
    } else {
        host.held_lease = None;
        None
    };
    CommitAttempt::Rebase {
        next_retry,
        keep_lease,
    }
}

async fn try_commit(
    host: &mut ForegroundTurnHost,
    ctx: &mut Context,
    retry_count: u32,
) -> CommitAttempt {
    let was_leased_before_commit = host.held_lease.is_some();
    if !was_leased_before_commit {
        match host
            .core
            .acquire_lease(host.handle.turn_id, false, &host.handle.turn_abort)
            .await
        {
            Ok(lease) => host.held_lease = Some(lease),
            Err(KernelError::Cancelled) => {
                return CommitAttempt::Done(Box::new(finish_aborted_turn(host).await));
            }
            Err(err) => {
                host.trajectory.discard_staged_actions();
                let ch_ids = host.trajectory.channel_event_ids();
                return CommitAttempt::Done(Box::new(
                    finish_error(&host.core, &host.handle, &ch_ids, err).await,
                ));
            }
        }
    }

    // Re-check coalesced/aborted state immediately after acquiring lease `L` so a trajectory
    // superseded by `MergeMultiple` or cancelled in flight can never double-commit.
    if host.handle.coalesced_into().is_some() || host.handle.turn_abort.is_cancelled() {
        return CommitAttempt::Done(Box::new(finish_aborted_turn(host).await));
    }

    // Close the microsecond race where a single-conflict coalesced arrival entered `handle.inbox`
    // right before lease `L` was granted: absorb it with intact KV prefix instead of committing early.
    if !host.handle.inbox.is_empty() {
        let late = host.handle.inbox.drain_ready();
        if let Err(err) = host.record_envelopes(ctx, late).await {
            host.trajectory.discard_staged_actions();
            host.held_lease = None;
            let ch_ids = host.trajectory.channel_event_ids();
            return CommitAttempt::Done(Box::new(
                finish_error(&host.core, &host.handle, &ch_ids, err).await,
            ));
        }
        if !was_leased_before_commit {
            host.held_lease = None;
        }
        return CommitAttempt::ResumeTurn;
    }

    let head = match validate_before_commit(host, was_leased_before_commit).await {
        Ok(Some(head_version)) => head_version,
        Ok(None) => return prepare_rebase(host, retry_count),
        Err(KernelError::Cancelled) => {
            return CommitAttempt::Done(Box::new(finish_aborted_turn(host).await));
        }
        Err(err) => {
            host.trajectory.discard_staged_actions();
            host.held_lease = None;
            let ch_ids = host.trajectory.channel_event_ids();
            return CommitAttempt::Done(Box::new(
                finish_error(&host.core, &host.handle, &ch_ids, err).await,
            ));
        }
    };

    // Flush private staged `Deferrable` actions strictly once FIFO under exclusive lease `L`.
    let core = Arc::clone(&host.core);
    let cfg = Arc::clone(&host.cfg);
    let cancel = host.handle.turn_abort.clone();
    let flush_report = flush_staged_actions(&core, host, &cfg, &cancel).await;
    if host.handle.turn_abort.is_cancelled() {
        return CommitAttempt::Done(Box::new(finish_aborted_turn(host).await));
    }
    if flush_report.has_failures() {
        host.trajectory.mark_leased();
        let note = format_partial_flush_recovery_note(&flush_report);
        let note_kind = EventKind::User {
            parts: vec![Part::text(note)],
        };
        host.trajectory.record_event(None, note_kind.clone(), false);
        ctx.items.push(note_kind);
        host.refresh_footprint();
        return CommitAttempt::ResumeTurn;
    }

    finish_committed_turn(host, head).await
}

/// Reads the authoritative `foreground_head` under lease `L` and runs Tier-1 + Tier-2 `D_val`
/// when the trajectory was unleased and history advanced since `v_u`.
///
/// Returns `Ok(Some(head_version))` when safe to flush and commit, or `Ok(None)` on conflict.
async fn validate_before_commit(
    host: &ForegroundTurnHost,
    was_leased_before_commit: bool,
) -> Result<Option<u64>> {
    let head = host.core.events.foreground_head().await?;
    if was_leased_before_commit || host.trajectory.snapshot().version >= head.version {
        return Ok(Some(head.version));
    }
    let intervening = host
        .core
        .events
        .list_foreground_commits_since(host.trajectory.snapshot().version)
        .await?;
    let footprint = TrajectoryFootprint::from_trajectory(&host.trajectory);
    let (arbiter_model, arbiter_effort) = host.cfg.resolve_slot(ModelSlot::Arbiter);
    match host
        .core
        .arbiter
        .check_validation(
            arbiter_model,
            arbiter_effort,
            &host.cfg.foreground_concurrency,
            &intervening,
            &footprint,
            &host.handle.turn_abort,
        )
        .await?
    {
        ValidationVerdict::Commute => Ok(Some(head.version)),
        ValidationVerdict::Conflict => Ok(None),
    }
}

async fn finish_committed_turn(
    host: &mut ForegroundTurnHost,
    expected_version: u64,
) -> CommitAttempt {
    let committed = match commit_trajectory(
        &host.core,
        host.handle.turn_id,
        expected_version,
        &host.trajectory,
    )
    .await
    {
        Ok(events) => events,
        Err(err) => {
            host.held_lease = None;
            let ch_ids = host.trajectory.channel_event_ids();
            return CommitAttempt::Done(Box::new(
                finish_error(&host.core, &host.handle, &ch_ids, err).await,
            ));
        }
    };
    // Release lease `L` + `foreground_tape_lock` before emitting completion signals and compaction.
    host.held_lease = None;

    let final_event = committed.last().cloned();
    let final_event_id = final_event.as_ref().map(|e| e.id);
    host.core.data_plane.broadcast_stream(
        host.handle.turn_id,
        &StreamFrame::End {
            event_id: final_event_id,
        },
    );
    host.core.signals.publish(Signal::TurnFinished {
        actor: Actor::Foreground,
        turn_id: host.handle.turn_id,
        aborted: false,
        final_event_id,
    });
    host.core
        .compactor
        .maybe_spawn(host.last_used_tokens, host.max_context_tokens);
    CommitAttempt::Done(Box::new(WorkerExit::Completed(final_event)))
}

async fn flush_staged_actions(
    core: &CoordinatorCore,
    host: &mut ForegroundTurnHost,
    cfg: &LiveConfigSnapshot,
    cancel: &CancelToken,
) -> FlushReport {
    let actions = host.trajectory.take_staged_actions();
    if actions.is_empty() {
        return FlushReport::default();
    }
    let batch_deps = BatchDeps {
        registry: &core.capabilities,
        hooks: &core.hooks,
        blobs: &core.blobs,
        telemetry: &core.telemetry,
        clock: &core.clock,
        metrics: &core.metrics,
        bot_policy: None,
        bot_labels: None,
        idle_timeout: cfg.capability_idle_timeout,
        max_inline_bytes: cfg.max_inline_result_bytes,
    };

    let mut report = FlushReport {
        outcomes: Vec::with_capacity(actions.len()),
    };
    for action in actions {
        let outcome = execute_staged_action(batch_deps, &action, &Caller::Foreground, cancel).await;
        host.trajectory.record_access(&outcome.access);
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } = outcome.result
        {
            let error_preview = is_error.then(|| {
                let compact = crate::text::collapse_whitespace(&flatten_parts_preview(&parts));
                crate::text::excerpt_head_tail(&compact, MAX_FLUSH_ERROR_PREVIEW_BYTES, " ... ")
            });
            host.on_capability_result(&call_id, &action.name, &parts, is_error, false);
            host.trajectory
                .record_flushed_result(&call_id, parts, is_error);
            report.outcomes.push(FlushedActionOutcome {
                call_id,
                tool: action.name,
                is_error,
                error_preview,
            });
        }
    }
    host.refresh_footprint();
    report
}

async fn commit_trajectory(
    core: &CoordinatorCore,
    turn_id: u64,
    expected_version: u64,
    trajectory: &SpeculativeTrajectory,
) -> Result<Vec<Event>> {
    let batch = trajectory.normalize_for_commit();
    if batch.events.is_empty() {
        clear_pending_channels(core, &batch.channel_event_ids).await;
        return Ok(Vec::new());
    }
    for ev in &batch.events {
        pin_event_blobs(core.blobs.as_ref(), &ev.kind).await?;
    }
    match core
        .events
        .commit_foreground(
            expected_version,
            Some(turn_id),
            batch.events,
            batch.footprint,
        )
        .await?
    {
        ForegroundCommitOutcome::Committed { events, .. } => {
            clear_pending_channels(core, &batch.channel_event_ids).await;
            for ev in &events {
                core.signals.publish_fact_with(|| Signal::EventAppended {
                    event: ev.clone(),
                    standalone: false,
                });
            }
            Ok(events)
        }
        ForegroundCommitOutcome::VersionConflict { current_version } => Err(KernelError::store(
            StoreErrorKind::Conflict,
            format!(
                "foreground commit version conflict: expected {expected_version}, current {current_version}"
            ),
        )),
    }
}

async fn clear_pending_channels(core: &CoordinatorCore, channel_event_ids: &[u64]) {
    for &ch_id in channel_event_ids {
        let _ = core.state_store.delete(&pending_channel_key(ch_id)).await;
    }
}

fn finish_cancelled_before_run(core: &CoordinatorCore, handle: &ActiveTrajectory) -> WorkerExit {
    if let Some(into_turn_id) = handle.coalesced_into() {
        core.data_plane.broadcast_stream(
            handle.turn_id,
            &StreamFrame::TrajectoryCoalesced { into_turn_id },
        );
        core.data_plane
            .broadcast_stream(handle.turn_id, &StreamFrame::End { event_id: None });
        core.signals.publish(Signal::TurnFinished {
            actor: Actor::Foreground,
            turn_id: handle.turn_id,
            aborted: true,
            final_event_id: None,
        });
        return WorkerExit::Coalesced;
    }
    core.data_plane
        .broadcast_stream(handle.turn_id, &StreamFrame::End { event_id: None });
    core.signals.publish(Signal::TurnFinished {
        actor: Actor::Foreground,
        turn_id: handle.turn_id,
        aborted: true,
        final_event_id: None,
    });
    WorkerExit::Aborted(None)
}

async fn finish_aborted_turn(host: &mut ForegroundTurnHost) -> WorkerExit {
    let core = Arc::clone(&host.core);
    let handle = Arc::clone(&host.handle);
    host.trajectory.discard_staged_actions();

    if let Some(into_turn_id) = handle.coalesced_into() {
        host.held_lease = None;
        core.data_plane.broadcast_stream(
            handle.turn_id,
            &StreamFrame::TrajectoryCoalesced { into_turn_id },
        );
        core.data_plane
            .broadcast_stream(handle.turn_id, &StreamFrame::End { event_id: None });
        core.signals.publish(Signal::TurnFinished {
            actor: Actor::Foreground,
            turn_id: handle.turn_id,
            aborted: true,
            final_event_id: None,
        });
        return WorkerExit::Coalesced;
    }

    // On process shutdown, drop uncommitted speculative RAM state immediately without clearing
    // `PendingChannelInput` so cold-boot crash recovery re-enqueues unfinished user inputs cleanly.
    if core.shutdown.is_cancelled() {
        host.held_lease = None;
        return finish_cancelled_before_run(&core, &handle);
    }

    // Explicit user/extension `Cancel`: persist partial interrupted output (if any) atomically.
    let _cancel_tape_guard = if host.held_lease.is_none() {
        match core
            .shutdown
            .run_until_cancelled(Arc::clone(&core.tape_lock).lock_owned())
            .await
        {
            Some(guard) => Some(guard),
            None => return finish_cancelled_before_run(&core, &handle),
        }
    } else {
        None
    };

    let partial_event = match core.events.foreground_head().await {
        Ok(head) => {
            match commit_trajectory(&core, handle.turn_id, head.version, &host.trajectory).await {
                Ok(committed) => committed
                    .into_iter()
                    .rev()
                    .find(|ev| !matches!(ev.kind, EventKind::User { .. })),
                Err(_) => None,
            }
        }
        Err(_) => None,
    };
    host.held_lease = None;

    let final_event_id = partial_event.as_ref().map(|e| e.id);
    core.data_plane.broadcast_stream(
        handle.turn_id,
        &StreamFrame::End {
            event_id: final_event_id,
        },
    );
    core.signals.publish(Signal::TurnFinished {
        actor: Actor::Foreground,
        turn_id: handle.turn_id,
        aborted: true,
        final_event_id,
    });
    WorkerExit::Aborted(partial_event)
}

async fn finish_error(
    core: &CoordinatorCore,
    handle: &ActiveTrajectory,
    channel_event_ids: &[u64],
    err: KernelError,
) -> WorkerExit {
    if !matches!(err, KernelError::Store { .. }) {
        clear_pending_channels(core, channel_event_ids).await;
    }
    core.data_plane.broadcast_stream(
        handle.turn_id,
        &StreamFrame::Error {
            code: err.code().to_owned(),
            message: err.to_string(),
            retryable: err.is_retryable(),
        },
    );
    core.data_plane
        .broadcast_stream(handle.turn_id, &StreamFrame::End { event_id: None });
    core.signals.publish(Signal::TurnFinished {
        actor: Actor::Foreground,
        turn_id: handle.turn_id,
        aborted: true,
        final_event_id: None,
    });
    WorkerExit::Error(err)
}

fn collect_envelope_channel_ids(envelopes: &[Envelope]) -> Vec<u64> {
    envelopes
        .iter()
        .filter_map(|e| e.channel_event_id)
        .collect()
}

fn format_partial_flush_recovery_note(report: &FlushReport) -> String {
    let mut note = String::from(
        "<action_flush_report>\nQueued actions were executed in order and one or more failed:\n",
    );
    for item in &report.outcomes {
        if item.is_error {
            let detail = item
                .error_preview
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("execution failed");
            let _ = writeln!(
                note,
                "- {} (call_id={}): FAILED — {detail}",
                item.tool, item.call_id
            );
        } else {
            let _ = writeln!(
                note,
                "- {} (call_id={}): SUCCEEDED",
                item.tool, item.call_id
            );
        }
    }
    note.push_str(
        "Succeeded actions have already taken effect externally and must not be repeated. Address only the failed action(s) or inform the user accurately.\n</action_flush_report>",
    );
    note
}

struct ForegroundTurnHost {
    core: Arc<CoordinatorCore>,
    handle: Arc<ActiveTrajectory>,
    cfg: Arc<LiveConfigSnapshot>,
    actor_id: String,
    turn_id: u64,
    max_context_tokens: usize,
    last_used_tokens: u64,
    media_pruned_through_id: u64,
    announced_envelopes: usize,
    trajectory: SpeculativeTrajectory,
    held_lease: Option<LeaseGuard>,
}

impl ForegroundTurnHost {
    fn refresh_footprint(&self) {
        self.handle
            .update_footprint(TrajectoryFootprint::from_trajectory(&self.trajectory));
    }
}

#[async_trait]
impl TurnHost for ForegroundTurnHost {
    fn actor_id(&self) -> &str {
        &self.actor_id
    }

    fn caller(&self) -> Caller {
        Caller::Foreground
    }

    fn execution_mode(&self) -> ExecutionMode {
        self.trajectory.execution_mode()
    }

    fn on_delta(&self, delta: InferDelta<'_>) {
        match delta {
            InferDelta::Text(t) if !t.is_empty() => {
                self.core
                    .data_plane
                    .broadcast_stream(self.turn_id, &StreamFrame::Text { text: t.to_owned() });
            }
            InferDelta::Reasoning(r) if !r.is_empty() => {
                self.core
                    .data_plane
                    .broadcast_stream(self.turn_id, &StreamFrame::Reasoning { text: r.to_owned() });
            }
            InferDelta::Text(_) | InferDelta::Reasoning(_) => {}
        }
    }

    fn on_capability_calls(&self, calls: &[CapabilityCall]) {
        for call in calls {
            self.core.data_plane.broadcast_stream(
                self.turn_id,
                &StreamFrame::CapabilityCall {
                    call_id: call.call_id.clone(),
                    name: call.name.clone(),
                    args: call.args.clone(),
                },
            );
        }
    }

    fn on_capability_result(
        &self,
        call_id: &str,
        name: &str,
        parts: &[Part],
        is_error: bool,
        staged: bool,
    ) {
        self.core.data_plane.broadcast_stream(
            self.turn_id,
            &StreamFrame::CapabilityResult {
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                parts: parts.to_vec(),
                is_error,
                staged,
            },
        );
    }

    fn record_call_effect(&mut self, access: &ResourceAccess, staged_action: Option<StagedAction>) {
        if let Some(action) = staged_action {
            self.trajectory.stage_action(action);
        } else {
            self.trajectory.record_access(access);
        }
        self.refresh_footprint();
    }

    async fn before_step(&mut self, cancel: &CancelToken) -> Result<()> {
        if self.held_lease.is_some() {
            return Ok(());
        }
        self.core
            .wait_until_lease_free_or_held(self.turn_id, cancel)
            .await
    }

    async fn on_immediate_barrier(
        &mut self,
        _immediate_names: &[String],
        cancel: &CancelToken,
    ) -> Result<BarrierDecision> {
        if self.trajectory.is_leased() {
            return Ok(BarrierDecision::ExecuteDirect);
        }

        let lease = match self.core.acquire_lease(self.turn_id, false, cancel).await {
            Ok(lease) => lease,
            Err(KernelError::Cancelled) => {
                if self.handle.turn_abort.is_cancelled() {
                    return Err(KernelError::Cancelled);
                }
                return Ok(BarrierDecision::CancelBatch {
                    reason: "[cancelled before execution due to new input]".to_owned(),
                    follow_up_note: None,
                });
            }
            Err(err) => return Err(err),
        };
        self.held_lease = Some(lease);

        if !self.handle.inbox.is_empty() {
            self.held_lease = None;
            return Ok(BarrierDecision::CancelBatch {
                reason: "[cancelled before execution due to new input]".to_owned(),
                follow_up_note: None,
            });
        }

        let head = self.core.events.foreground_head().await?;
        if self.trajectory.snapshot().version < head.version {
            let intervening = self
                .core
                .events
                .list_foreground_commits_since(self.trajectory.snapshot().version)
                .await?;
            let footprint = TrajectoryFootprint::from_trajectory(&self.trajectory);
            let (arbiter_model, arbiter_effort) = self.cfg.resolve_slot(ModelSlot::Arbiter);
            let verdict = match self
                .core
                .arbiter
                .check_validation(
                    arbiter_model,
                    arbiter_effort,
                    &self.cfg.foreground_concurrency,
                    &intervening,
                    &footprint,
                    cancel,
                )
                .await
            {
                Ok(v) => v,
                Err(KernelError::Cancelled) => {
                    self.held_lease = None;
                    if self.handle.turn_abort.is_cancelled() {
                        return Err(KernelError::Cancelled);
                    }
                    return Ok(BarrierDecision::CancelBatch {
                        reason: "[cancelled before execution due to new input]".to_owned(),
                        follow_up_note: None,
                    });
                }
                Err(err) => {
                    self.held_lease = None;
                    return Err(err);
                }
            };
            if verdict == ValidationVerdict::Conflict {
                return Ok(BarrierDecision::Rebase);
            }
        }

        // Validation passed: promote into leased direct execution and flush prior staged `B_u`
        // FIFO strictly before executing the `Immediate` batch directly.
        self.trajectory.mark_leased();
        let core = Arc::clone(&self.core);
        let cfg = Arc::clone(&self.cfg);
        let flush_report = flush_staged_actions(&core, self, &cfg, cancel).await;
        if flush_report.has_failures() {
            return Ok(BarrierDecision::CancelBatch {
                reason: "[skipped: an earlier queued action failed before this step; review the action report before retrying]".to_owned(),
                follow_up_note: Some(format_partial_flush_recovery_note(&flush_report)),
            });
        }

        Ok(BarrierDecision::ExecuteDirect)
    }

    async fn record_step_event(
        &mut self,
        kind: EventKind,
        interrupted: bool,
    ) -> Result<Option<Event>> {
        self.trajectory.record_event(None, kind, interrupted);
        self.refresh_footprint();
        Ok(None)
    }

    async fn record_envelopes(
        &mut self,
        ctx: &mut Context,
        envelopes: Vec<Envelope>,
    ) -> Result<()> {
        let triggers = envelopes_to_triggers(&envelopes);
        self.announced_envelopes = self.announced_envelopes.saturating_add(envelopes.len());
        let revoked_ids = self.handle.take_pending_revocations();
        if revoked_ids.is_empty() {
            let items = self.trajectory.record_envelopes(envelopes);
            ctx.items.extend(items);
        } else {
            let coalesced = self
                .trajectory
                .append_coalesced_arrival(&revoked_ids, envelopes);
            ctx.items.extend(coalesced.appended_items);
        }
        if !triggers.is_empty() {
            self.core.data_plane.broadcast_stream(
                self.turn_id,
                &StreamFrame::TrajectoryBound {
                    triggers,
                    base_version: self.trajectory.snapshot().version,
                },
            );
        }
        self.refresh_footprint();
        Ok(())
    }

    async fn record_step_usage(&mut self, usage: &Usage) -> Result<()> {
        self.last_used_tokens = usage.total_context_tokens();
        let max_context_u64 = u64::try_from(self.max_context_tokens).unwrap_or(u64::MAX);
        self.core
            .metrics
            .set_foreground_context(self.last_used_tokens, max_context_u64);
        Ok(())
    }

    async fn emergency_compact(&mut self, ctx: &mut Context, cancel: &CancelToken) -> Result<bool> {
        let head_event_id = self.trajectory.snapshot().head_event_id;
        match self
            .core
            .compactor
            .compact_now(
                &self.cfg.default_model,
                self.max_context_tokens,
                head_event_id,
                cancel,
            )
            .await
        {
            Ok(Some((compaction, remaining))) => {
                self.trajectory.update_compaction(compaction.clone());
                let active_sources = self.core.data_plane.active_sources();
                let bots_roster = self.core.bots.roster_snapshot();
                let pending_items = self.trajectory.context_items();
                ctx.items = project_foreground_items(ForegroundItemsProjection {
                    compaction: Some(&compaction),
                    model_id: &self.cfg.default_model,
                    committed_events: &remaining,
                    turn_id: self.turn_id,
                    trigger_parts: self.trajectory.trigger_parts(),
                    trigger_sources: self.trajectory.trigger_sources(),
                    pending_items: &pending_items,
                    media_pruned_through_id: self.media_pruned_through_id,
                    max_dynamic_bytes: self.cfg.max_dynamic_hook_bytes,
                    active_sources: &active_sources,
                    bots_roster: &bots_roster,
                    now_ms: self.core.clock.now_ms(),
                    cancel,
                    hooks: self.core.hooks.as_ref(),
                    telemetry: self.core.telemetry.as_ref(),
                    clock: self.core.clock.as_ref(),
                })
                .await;
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(KernelError::Cancelled) => Err(KernelError::Cancelled),
            Err(err) => {
                self.core.telemetry.record(TelemetryEntry::Trace {
                    kind: "foreground.emergency_compaction_error".to_owned(),
                    payload: json!({
                        "code": err.code(),
                        "message": err.to_string(),
                    }),
                    created_at: self.core.clock.now_ms(),
                });
                Ok(false)
            }
        }
    }
}
