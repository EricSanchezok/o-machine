// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tri-channel (`Fact` > `Custom` > `Stream`) bounded FIFO `SignalQueue` with per-channel
//! overflow folding into `on_signal_lagged` and panic isolation per signal delivery.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gateway::OMachineClient;
use proto::cancel::CancelToken;
use proto::signal::{Signal, SignalChannel};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};

use super::{ExtensionHandler, ExtensionSignalContext};

enum SignalItem {
    Signal(Signal),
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
            tx.try_send(SignalItem::Signal(signal)),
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

pub(super) struct SignalQueue {
    fact: ChannelPipe,
    custom: ChannelPipe,
    stream: ChannelPipe,
    worker: tokio::task::JoinHandle<()>,
}

impl SignalQueue {
    pub(super) fn spawn<H: ExtensionHandler>(
        handler: Arc<H>,
        omachine: OMachineClient,
        capacity: usize,
        shutdown: CancelToken,
    ) -> Self {
        let depth = capacity.max(16);
        let (fact_tx, fact_rx) = mpsc::channel::<SignalItem>(depth);
        let (custom_tx, custom_rx) = mpsc::channel::<SignalItem>(depth);
        let (stream_tx, stream_rx) = mpsc::channel::<SignalItem>(depth);

        let fact_dropped = Arc::new(AtomicU64::new(0));
        let custom_dropped = Arc::new(AtomicU64::new(0));
        let stream_dropped = Arc::new(AtomicU64::new(0));

        let mut fact_reader = ChannelReader {
            rx: fact_rx,
            open: true,
            dropped: Arc::clone(&fact_dropped),
            channel: SignalChannel::Fact,
        };
        let mut custom_reader = ChannelReader {
            rx: custom_rx,
            open: true,
            dropped: Arc::clone(&custom_dropped),
            channel: SignalChannel::Custom,
        };
        let mut stream_reader = ChannelReader {
            rx: stream_rx,
            open: true,
            dropped: Arc::clone(&stream_dropped),
            channel: SignalChannel::Stream,
        };

        let worker = tokio::spawn(async move {
            while fact_reader.open || custom_reader.open || stream_reader.open {
                let Some(item) = next_signal_item(
                    &mut fact_reader,
                    &mut custom_reader,
                    &mut stream_reader,
                    &shutdown,
                )
                .await
                else {
                    break;
                };
                // Isolate handler panics while preserving strict sequential FIFO delivery.
                let h = Arc::clone(&handler);
                let client = omachine.clone();
                if let Err(err) = tokio::spawn(async move {
                    match item {
                        SignalItem::Signal(sig) => {
                            let parent_id = sig.custom_id().map(str::to_owned);
                            let ctx = ExtensionSignalContext::new(client, parent_id);
                            h.on_signal(sig, ctx).await;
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
        });

        Self {
            fact: ChannelPipe {
                tx: Some(fact_tx),
                dropped: fact_dropped,
                channel: SignalChannel::Fact,
            },
            custom: ChannelPipe {
                tx: Some(custom_tx),
                dropped: custom_dropped,
                channel: SignalChannel::Custom,
            },
            stream: ChannelPipe {
                tx: Some(stream_tx),
                dropped: stream_dropped,
                channel: SignalChannel::Stream,
            },
            worker,
        }
    }

    pub(super) fn enqueue_signal(&self, signal: Signal) {
        match signal.topic().channel() {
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
        let _ = self.worker.await;
    }
}

async fn next_signal_item(
    fact: &mut ChannelReader,
    custom: &mut ChannelReader,
    stream: &mut ChannelReader,
    shutdown: &CancelToken,
) -> Option<SignalItem> {
    loop {
        // Strict biased priority: Fact > Custom > Stream.
        if let Some(item) = fact.try_pop() {
            return Some(item);
        }
        if let Some(item) = custom.try_pop() {
            return Some(item);
        }
        if let Some(item) = stream.try_pop() {
            return Some(item);
        }
        if !fact.open && !custom.open && !stream.open {
            return None;
        }
        let recv_fut = async {
            tokio::select! {
                biased;
                res = fact.rx.recv(), if fact.open => (SignalChannel::Fact, res),
                res = custom.rx.recv(), if custom.open => (SignalChannel::Custom, res),
                res = stream.rx.recv(), if stream.open => (SignalChannel::Stream, res),
            }
        };
        let (ch, maybe_item) = shutdown.run_until_cancelled(recv_fut).await?;
        match maybe_item {
            Some(item) => return Some(item),
            None => match ch {
                SignalChannel::Fact => fact.open = false,
                SignalChannel::Custom => custom.open = false,
                SignalChannel::Stream => stream.open = false,
            },
        }
    }
}
