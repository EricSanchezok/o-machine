// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Surgical per-open-Bot `WS /v1/signal` subscription loop (`[SignalTopic::Events, SignalTopic::Stream]`
//! scoped strictly to `bot_ids: [active_bot_id]`) with automatic blob presign hydration and
//! zero-cost teardown whenever no Bot thread is open.

use std::sync::Arc;
use std::time::Duration;

use proto::actor::Actor;
use proto::cancel::CancelToken;
use proto::control::BlobDisposition;
use proto::event::{EventStream, StreamFrame};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::SignalServerFrame;
use proto::{BlobId, BotId};
use sdk::{OMachineClient, SignalStreamEvent};
use tokio::sync::watch;

use crate::contract::HomieEvent;
use crate::runtime::SharedRuntime;
use crate::runtime::blob::DEFAULT_PRESIGN_TTL_SECS;

const RECONNECT_REHYDRATE_LIMIT: usize = 60;
const BOT_STREAM_COALESCE_INTERVAL: Duration = Duration::from_millis(33);

/// Managed handle to the single reusable session-scoped Bot Signal Bus subscription task.
///
/// Switching between open specialist Bots hot-swaps the server-side `SignalFilter` over the same
/// `WS /v1/signal` socket via `conn.subscribe(...)` instead of tearing down and reconnecting.
#[derive(Debug)]
pub(crate) struct ActiveBotStream {
    pub(crate) session_gen: u64,
    pub(crate) cancel: CancelToken,
    target_tx: watch::Sender<BotId>,
}

impl ActiveBotStream {
    pub(crate) fn cancel(&self) {
        self.cancel.cancel();
    }

    pub(crate) fn set_target(&self, bot_id: BotId) {
        let _ = self.target_tx.send_if_modified(|cur| {
            if *cur == bot_id {
                false
            } else {
                *cur = bot_id;
                true
            }
        });
    }

    pub(crate) fn is_targeting(&self, bot_id: &BotId) -> bool {
        *self.target_tx.borrow() == *bot_id
    }
}

fn bot_signal_filter(bot_id: &BotId) -> SignalFilter {
    SignalFilter::topics([SignalTopic::Events, SignalTopic::Stream]).with_bot_ids([bot_id.clone()])
}

/// Spawns a reusable session-linked `WS /v1/signal` stream for specialist Bot `Events` + `Stream`.
pub(crate) fn spawn_bot_stream(
    shared: Arc<SharedRuntime>,
    client: OMachineClient,
    session_gen: u64,
    session_cancel: &CancelToken,
    initial_bot_id: BotId,
) -> ActiveBotStream {
    let cancel = session_cancel.child();
    let task_cancel = cancel.clone();
    let (target_tx, mut target_rx) = watch::channel(initial_bot_id.clone());

    tokio::spawn(async move {
        let mut current_bot_id = initial_bot_id;
        let mut conn = client.connect_signals_resilient(bot_signal_filter(&current_bot_id));
        let mut pending_flush = false;
        let flush_timer = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(flush_timer);

        loop {
            tokio::select! {
                biased;
                () = task_cancel.cancelled() => {
                    conn.close();
                    break;
                }
                changed = target_rx.changed() => {
                    if changed.is_err() {
                        conn.close();
                        break;
                    }
                    let next_bot_id = target_rx.borrow_and_update().clone();
                    if next_bot_id != current_bot_id {
                        current_bot_id = next_bot_id;
                        pending_flush = false;
                        if let Err(err) = conn.subscribe(bot_signal_filter(&current_bot_id)).await {
                            tracing::warn!(
                                bot_id = %current_bot_id,
                                error = %err,
                                "failed to hot-swap per-bot signal subscription filter"
                            );
                        }
                    }
                }
                () = &mut flush_timer, if pending_flush => {
                    pending_flush = false;
                    if shared.is_current_session(session_gen) {
                        let maybe_snap = shared
                            .read_state()
                            .bots
                            .open_thread(current_bot_id.as_str())
                            .map(super::thread::BotThreadState::snapshot);
                        if let Some(snap) = maybe_snap {
                            shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(snap))));
                        }
                    }
                }
                maybe_event = conn.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    if !shared.is_current_session(session_gen) || task_cancel.is_cancelled() {
                        conn.close();
                        break;
                    }
                    let outcome = handle_bot_signal_event(
                        &shared,
                        &client,
                        session_gen,
                        &current_bot_id,
                        &task_cancel,
                        event,
                    );
                    match outcome {
                        BotSignalOutcome::Idle => {}
                        BotSignalOutcome::FlushedImmediately => {
                            pending_flush = false;
                        }
                        BotSignalOutcome::DeferFlush => {
                            if !pending_flush {
                                pending_flush = true;
                                flush_timer
                                    .as_mut()
                                    .reset(tokio::time::Instant::now() + BOT_STREAM_COALESCE_INTERVAL);
                            }
                        }
                    }
                }
            }
        }
    });

    ActiveBotStream {
        session_gen,
        cancel,
        target_tx,
    }
}

enum BotSignalOutcome {
    Idle,
    DeferFlush,
    FlushedImmediately,
}

fn handle_bot_signal_event(
    shared: &Arc<SharedRuntime>,
    client: &OMachineClient,
    session_gen: u64,
    bot_id: &BotId,
    cancel: &CancelToken,
    event: SignalStreamEvent,
) -> BotSignalOutcome {
    match event {
        SignalStreamEvent::Subscribed { filter, .. }
        | SignalStreamEvent::Frame(SignalServerFrame::Subscribed { filter })
            if filter.bot_ids.contains(bot_id) =>
        {
            // Rehydrate on initial subscribe, reconnect, and hot-swap so any Bot event
            // committed between HTTP `events_before` and WS subscribe is never silently missed.
            spawn_bot_rehydrate(
                Arc::clone(shared),
                client.clone(),
                session_gen,
                bot_id.clone(),
                cancel.clone(),
            );
            BotSignalOutcome::FlushedImmediately
        }
        SignalStreamEvent::Frame(SignalServerFrame::Lagged { .. }) => {
            spawn_bot_rehydrate(
                Arc::clone(shared),
                client.clone(),
                session_gen,
                bot_id.clone(),
                cancel.clone(),
            );
            BotSignalOutcome::FlushedImmediately
        }
        SignalStreamEvent::Frame(SignalServerFrame::Signal { signal }) => match signal {
            Signal::Stream {
                actor: Actor::Bot { ref id, .. },
                turn_id,
                frame,
            } if id == bot_id => {
                let coalescable = matches!(
                    frame,
                    StreamFrame::Reasoning { .. } | StreamFrame::Text { .. }
                );
                let (changed, immediate_snap) = {
                    let mut guard = shared.write_state();
                    if let Some(thread) = guard.bots.open_thread_mut(bot_id.as_str())
                        && thread.apply_stream_frame(turn_id, &frame)
                    {
                        let snap = (!coalescable).then(|| thread.snapshot());
                        (true, snap)
                    } else {
                        (false, None)
                    }
                };
                if let Some(snap) = immediate_snap {
                    shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(snap))));
                    BotSignalOutcome::FlushedImmediately
                } else if changed {
                    BotSignalOutcome::DeferFlush
                } else {
                    BotSignalOutcome::Idle
                }
            }
            Signal::EventAppended { event, .. } if matches!(event.stream, EventStream::Bot(ref id) if id == bot_id) =>
            {
                let (maybe_snap, uncached) = {
                    let mut guard = shared.write_state();
                    if let Some(thread) = guard.bots.open_thread_mut(bot_id.as_str()) {
                        let uncached = thread.ingest_live_event(&event);
                        (Some(thread.snapshot()), uncached)
                    } else {
                        (None, Vec::new())
                    }
                };
                if let Some(snap) = maybe_snap {
                    shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(snap))));
                }
                spawn_bot_blob_hydration(
                    Arc::clone(shared),
                    client.clone(),
                    session_gen,
                    bot_id.as_str().to_owned(),
                    uncached,
                    cancel.clone(),
                );
                BotSignalOutcome::FlushedImmediately
            }
            _ => BotSignalOutcome::Idle,
        },
        SignalStreamEvent::Frame(SignalServerFrame::Error { code, message }) => {
            tracing::warn!(%code, %message, bot_id = %bot_id, "per-bot signal stream error");
            BotSignalOutcome::Idle
        }
        SignalStreamEvent::Disconnected { error, will_retry } => {
            tracing::warn!(%error, will_retry, bot_id = %bot_id, "per-bot signal stream disconnected");
            BotSignalOutcome::Idle
        }
        SignalStreamEvent::Closed => {
            if !cancel.is_cancelled() {
                tracing::info!(bot_id = %bot_id, "per-bot signal stream closed");
            }
            BotSignalOutcome::Idle
        }
        SignalStreamEvent::Subscribed { .. }
        | SignalStreamEvent::Frame(SignalServerFrame::Subscribed { .. }) => BotSignalOutcome::Idle,
    }
}

fn spawn_bot_rehydrate(
    shared: Arc<SharedRuntime>,
    client: OMachineClient,
    session_gen: u64,
    bot_id: BotId,
    cancel: CancelToken,
) {
    tokio::spawn(async move {
        let timeline = format!("bot:{bot_id}");
        let Some(Ok(page)) = cancel
            .run_until_cancelled(client.timeline().events_before(
                &timeline,
                None,
                Some(RECONNECT_REHYDRATE_LIMIT),
            ))
            .await
        else {
            return;
        };
        if !shared.is_current_session(session_gen) {
            return;
        }
        let (maybe_snap, uncached) = {
            let mut guard = shared.write_state();
            if let Some(thread) = guard.bots.open_thread_mut(bot_id.as_str()) {
                let uncached = thread.refresh_recent_events(&page.events, page.has_more);
                (Some(thread.snapshot()), uncached)
            } else {
                (None, Vec::new())
            }
        };
        if let Some(snap) = maybe_snap {
            shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(snap))));
        }
        spawn_bot_blob_hydration(
            shared,
            client,
            session_gen,
            bot_id.as_str().to_owned(),
            uncached,
            cancel,
        );
    });
}

/// Asynchronously mints short-lived `blob.presign` URLs for attachments inside the open Bot thread.
pub(crate) fn spawn_bot_blob_hydration(
    shared: Arc<SharedRuntime>,
    client: OMachineClient,
    session_gen: u64,
    bot_id: String,
    blobs: Vec<BlobId>,
    cancel: CancelToken,
) {
    if blobs.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let _ = cancel
            .run_until_cancelled(async {
                let mut hydrated_any = false;
                for blob_id in blobs {
                    if !shared.is_current_session(session_gen) {
                        return;
                    }
                    match client
                        .blobs()
                        .presign(
                            &blob_id,
                            Some(DEFAULT_PRESIGN_TTL_SECS),
                            BlobDisposition::Inline,
                        )
                        .await
                    {
                        Ok(receipt) => {
                            let Ok(full_url) = shared.attachment_url(session_gen, &receipt) else {
                                return;
                            };
                            let mut guard = shared.write_state();
                            if !shared.is_current_session(session_gen) {
                                return;
                            }
                            if let Some(thread) = guard.bots.open_thread_mut(&bot_id) {
                                thread.record_presigned_url(
                                    blob_id.as_str(),
                                    &full_url,
                                    receipt.expires_at_ms,
                                );
                                hydrated_any = true;
                            } else {
                                return;
                            }
                        }
                        Err(err) => {
                            tracing::debug!(
                                blob_id = %blob_id,
                                bot_id = %bot_id,
                                error = %err,
                                "failed to presign bot attachment"
                            );
                        }
                    }
                }
                if hydrated_any && shared.is_current_session(session_gen) {
                    let maybe_snap = shared
                        .read_state()
                        .bots
                        .open_thread(&bot_id)
                        .map(super::thread::BotThreadState::snapshot);
                    if let Some(snap) = maybe_snap {
                        shared.emit(HomieEvent::BotThreadChanged(Some(Box::new(snap))));
                    }
                }
            })
            .await;
    });
}
