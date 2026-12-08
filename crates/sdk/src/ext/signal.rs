// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-worker isolated tri-channel (`Fact`, `Custom`, `Stream`) bounded FIFO `SignalDispatcher`
//! with per-channel overflow folding into `on_signal_lagged`, cooperative shutdown cancellation,
//! and panic isolation per signal delivery.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gateway::OMachineClient;
use proto::cancel::CancelToken;
use proto::signal::{Signal, SignalChannel};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};

use super::config::LiveExtensionConfig;
use super::{ExtensionHandler, ExtensionSignalContext};

enum SignalItem {
    Signal(Box<Signal>),
    Lagged {
        channel: SignalChannel,
        skipped: u64,
    },
}

struct ChannelPipe {
    tx: Option<mpsc::Sender<SignalItem>>,
    dropped: Arc<AtomicU64>,
    channel: SignalChannel,
}

impl ChannelPipe {
    fn enqueue_signal(&self, signal: Signal) {
        let Some(tx) = &self.tx else {
            return;
        };
        let overflow = self.dropped.swap(0, Ordering::AcqRel);
        if overflow > 0 {
            let lagged = SignalItem::Lagged {
                channel: self.channel,
                skipped: overflow,
            };
            match tx.try_send(lagged) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    self.dropped
                        .fetch_add(overflow.saturating_add(1), Ordering::AcqRel);
                    return;
                }
                Err(TrySendError::Closed(_)) => return,
            }
        }
        if matches!(
            tx.try_send(SignalItem::Signal(Box::new(signal))),
            Err(TrySendError::Full(_))
        ) {
            self.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn enqueue_lagged(&self, skipped: u64) {
        let Some(tx) = &self.tx else {
            return;
        };
        let total = self
            .dropped
            .swap(0, Ordering::AcqRel)
            .saturating_add(skipped);
        if total == 0 {
            return;
        }
        let lagged = SignalItem::Lagged {
            channel: self.channel,
            skipped: total,
        };
        if matches!(tx.try_send(lagged), Err(TrySendError::Full(_))) {
            self.dropped.fetch_add(total, Ordering::AcqRel);
        }
    }
}

struct ChannelReader {
    rx: mpsc::Receiver<SignalItem>,
    open: bool,
    dropped: Arc<AtomicU64>,
    channel: SignalChannel,
}

impl ChannelReader {
    fn try_pop(&mut self) -> Option<SignalItem> {
        if !self.open {
            return None;
        }
        match self.rx.try_recv() {
            Ok(item) => Some(item),
            Err(TryRecvError::Empty) => {
                let trailing = self.dropped.swap(0, Ordering::AcqRel);
                (trailing > 0).then_some(SignalItem::Lagged {
                    channel: self.channel,
                    skipped: trailing,
                })
            }
            Err(TryRecvError::Disconnected) => {
                self.open = false;
                let trailing = self.dropped.swap(0, Ordering::AcqRel);
                (trailing > 0).then_some(SignalItem::Lagged {
                    channel: self.channel,
                    skipped: trailing,
                })
            }
        }
    }
}

/// Three-worker tri-channel signal dispatcher (`Fact`, `Custom`, `Stream`).
///
/// Each channel owns an independent FIFO worker task so slow `Custom` or `Stream` handlers can
/// never head-of-line block high-priority `Fact` delivery (`BotStatusChanged`, `SkillsChanged`,
/// `RuntimeChanged`), while preserving strict per-channel FIFO ordering.
pub(super) struct SignalDispatcher {
    fact: ChannelPipe,
    custom: ChannelPipe,
    stream: ChannelPipe,
    fact_worker: tokio::task::JoinHandle<()>,
    custom_worker: tokio::task::JoinHandle<()>,
    stream_worker: tokio::task::JoinHandle<()>,
}

impl SignalDispatcher {
    pub(super) fn spawn<H: ExtensionHandler>(
        handler: &Arc<H>,
        omachine: &OMachineClient,
        config: &LiveExtensionConfig,
        capacity: usize,
        cancel: &CancelToken,
    ) -> Self {
        let depth = capacity.max(16);
        let (fact, fact_worker) = spawn_channel_worker(
            SignalChannel::Fact,
            depth,
            handler,
            omachine,
            config,
            cancel,
        );
        let (custom, custom_worker) = spawn_channel_worker(
            SignalChannel::Custom,
            depth,
            handler,
            omachine,
            config,
            cancel,
        );
        let (stream, stream_worker) = spawn_channel_worker(
            SignalChannel::Stream,
            depth,
            handler,
            omachine,
            config,
            cancel,
        );

        Self {
            fact,
            custom,
            stream,
            fact_worker,
            custom_worker,
            stream_worker,
        }
    }

    pub(super) fn enqueue_signal(&self, signal: Signal) {
        match signal.channel() {
            SignalChannel::Fact => self.fact.enqueue_signal(signal),
            SignalChannel::Custom => self.custom.enqueue_signal(signal),
            SignalChannel::Stream => self.stream.enqueue_signal(signal),
        }
    }

    pub(super) fn enqueue_lagged(&self, channel: SignalChannel, skipped: u64) {
        match channel {
            SignalChannel::Fact => self.fact.enqueue_lagged(skipped),
            SignalChannel::Custom => self.custom.enqueue_lagged(skipped),
            SignalChannel::Stream => self.stream.enqueue_lagged(skipped),
        }
    }

    pub(super) async fn shutdown(mut self) {
        drop(self.fact.tx.take());
        drop(self.custom.tx.take());
        drop(self.stream.tx.take());
        let _ = tokio::join!(self.fact_worker, self.custom_worker, self.stream_worker);
    }
}

fn spawn_channel_worker<H: ExtensionHandler>(
    channel: SignalChannel,
    depth: usize,
    handler: &Arc<H>,
    omachine: &OMachineClient,
    config: &LiveExtensionConfig,
    cancel: &CancelToken,
) -> (ChannelPipe, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<SignalItem>(depth);
    let dropped = Arc::new(AtomicU64::new(0));
    let reader = ChannelReader {
        rx,
        open: true,
        dropped: Arc::clone(&dropped),
        channel,
    };
    let worker = tokio::spawn(run_channel_worker(
        reader,
        Arc::clone(handler),
        omachine.clone(),
        config.clone(),
        cancel.clone(),
    ));
    (
        ChannelPipe {
            tx: Some(tx),
            dropped,
            channel,
        },
        worker,
    )
}

async fn run_channel_worker<H: ExtensionHandler>(
    mut reader: ChannelReader,
    handler: Arc<H>,
    omachine: OMachineClient,
    config: LiveExtensionConfig,
    cancel: CancelToken,
) {
    while reader.open {
        // Always check cancellation BEFORE draining queued items so graceful shutdown exits
        // promptly instead of draining up to 3 * 512 queued signals past `GRACEFUL_STOP_TIMEOUT`.
        if cancel.is_cancelled() {
            break;
        }
        let item = if let Some(item) = reader.try_pop() {
            item
        } else {
            if !reader.open {
                break;
            }
            let Some(next) = cancel.run_until_cancelled(reader.rx.recv()).await else {
                break;
            };
            if let Some(item) = next {
                item
            } else {
                reader.open = false;
                break;
            }
        };
        if cancel.is_cancelled() {
            break;
        }
        let h = Arc::clone(&handler);
        let client = omachine.clone();
        let item_cancel = cancel.clone();
        let item_config = config.clone();
        if let Err(err) = tokio::spawn(async move {
            match item {
                SignalItem::Signal(sig) => {
                    let parent_id = sig.custom_id().map(str::to_owned);
                    let ctx =
                        ExtensionSignalContext::new(client, item_cancel, parent_id, item_config);
                    h.on_signal(*sig, ctx).await;
                }
                SignalItem::Lagged { channel, skipped } => {
                    h.on_signal_lagged(channel, skipped).await;
                }
            }
        })
        .await
        {
            tracing::error!(error = %err, "extension signal handler panicked");
        }
    }
}
