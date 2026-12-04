// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Dual-channel (`Fact` / `Stream`) bounded FIFO `ObserveQueue` with overflow folding into
//! `on_observe_lagged` and panic isolation per event delivery.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use proto::cancel::CancelToken;
use proto::observe::{ObserveChannel, ObserveEvent};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};

use super::ExtensionHandler;

enum ObserveItem {
    Event(ObserveEvent),
    Lagged {
        channel: ObserveChannel,
        skipped: u64,
    },
}

struct ChannelPipe {
    tx: Option<mpsc::Sender<ObserveItem>>,
    dropped: Arc<AtomicU64>,
    channel: ObserveChannel,
}

impl ChannelPipe {
    fn enqueue_event(&self, event: ObserveEvent) {
        let Some(tx) = &self.tx else {
            return;
        };
        let overflow = self.dropped.swap(0, Ordering::AcqRel);
        if overflow > 0 {
            let lagged = ObserveItem::Lagged {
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
            tx.try_send(ObserveItem::Event(event)),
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
        let lagged = ObserveItem::Lagged {
            channel: self.channel,
            skipped: total,
        };
        if matches!(tx.try_send(lagged), Err(TrySendError::Full(_))) {
            self.dropped.fetch_add(total, Ordering::AcqRel);
        }
    }
}

pub(super) struct ObserveQueue {
    fact: ChannelPipe,
    stream: ChannelPipe,
    worker: tokio::task::JoinHandle<()>,
}

impl ObserveQueue {
    pub(super) fn spawn<H: ExtensionHandler>(
        handler: Arc<H>,
        capacity: usize,
        shutdown: CancelToken,
    ) -> Self {
        let (fact_tx, mut fact_rx) = mpsc::channel::<ObserveItem>(capacity.max(16));
        let (stream_tx, mut stream_rx) = mpsc::channel::<ObserveItem>(capacity.max(16));
        let fact_dropped = Arc::new(AtomicU64::new(0));
        let stream_dropped = Arc::new(AtomicU64::new(0));
        let worker_fact_dropped = Arc::clone(&fact_dropped);
        let worker_stream_dropped = Arc::clone(&stream_dropped);

        let worker = tokio::spawn(async move {
            let mut fact_open = true;
            let mut stream_open = true;
            while fact_open || stream_open {
                let Some(item) = next_observe_item(
                    &mut fact_rx,
                    &mut stream_rx,
                    &mut fact_open,
                    &mut stream_open,
                    &worker_fact_dropped,
                    &worker_stream_dropped,
                    &shutdown,
                )
                .await
                else {
                    break;
                };
                // Isolate handler panics while preserving strict sequential FIFO delivery.
                let h = Arc::clone(&handler);
                if let Err(err) = tokio::spawn(async move {
                    match item {
                        ObserveItem::Event(ev) => h.on_observe(ev).await,
                        ObserveItem::Lagged { channel, skipped } => {
                            h.on_observe_lagged(channel, skipped).await;
                        }
                    }
                })
                .await
                {
                    tracing::error!(error = %err, "extension observe handler panicked");
                }
            }
        });
        Self {
            fact: ChannelPipe {
                tx: Some(fact_tx),
                dropped: fact_dropped,
                channel: ObserveChannel::Fact,
            },
            stream: ChannelPipe {
                tx: Some(stream_tx),
                dropped: stream_dropped,
                channel: ObserveChannel::Stream,
            },
            worker,
        }
    }

    pub(super) fn enqueue_event(&self, event: ObserveEvent) {
        match event.topic().channel() {
            ObserveChannel::Fact => self.fact.enqueue_event(event),
            ObserveChannel::Stream => self.stream.enqueue_event(event),
        }
    }

    pub(super) fn enqueue_lagged(&self, channel: ObserveChannel, skipped: u64) {
        match channel {
            ObserveChannel::Fact => self.fact.enqueue_lagged(skipped),
            ObserveChannel::Stream => self.stream.enqueue_lagged(skipped),
        }
    }

    pub(super) async fn shutdown(mut self) {
        drop(self.fact.tx.take());
        drop(self.stream.tx.take());
        let _ = self.worker.await;
    }
}

fn try_pop_channel(
    rx: &mut mpsc::Receiver<ObserveItem>,
    open: &mut bool,
    dropped: &AtomicU64,
    channel: ObserveChannel,
) -> Option<ObserveItem> {
    if !*open {
        return None;
    }
    match rx.try_recv() {
        Ok(item) => Some(item),
        Err(TryRecvError::Empty) => {
            let trailing = dropped.swap(0, Ordering::AcqRel);
            (trailing > 0).then_some(ObserveItem::Lagged {
                channel,
                skipped: trailing,
            })
        }
        Err(TryRecvError::Disconnected) => {
            *open = false;
            let trailing = dropped.swap(0, Ordering::AcqRel);
            (trailing > 0).then_some(ObserveItem::Lagged {
                channel,
                skipped: trailing,
            })
        }
    }
}

async fn next_observe_item(
    fact_rx: &mut mpsc::Receiver<ObserveItem>,
    stream_rx: &mut mpsc::Receiver<ObserveItem>,
    fact_open: &mut bool,
    stream_open: &mut bool,
    fact_dropped: &AtomicU64,
    stream_dropped: &AtomicU64,
    shutdown: &CancelToken,
) -> Option<ObserveItem> {
    loop {
        // Biased priority: always drain durable facts before ephemeral stream slices.
        if let Some(item) = try_pop_channel(fact_rx, fact_open, fact_dropped, ObserveChannel::Fact)
        {
            return Some(item);
        }
        if let Some(item) = try_pop_channel(
            stream_rx,
            stream_open,
            stream_dropped,
            ObserveChannel::Stream,
        ) {
            return Some(item);
        }
        if !*fact_open && !*stream_open {
            return None;
        }
        let recv_fut = async {
            tokio::select! {
                biased;
                res = fact_rx.recv(), if *fact_open => (ObserveChannel::Fact, res),
                res = stream_rx.recv(), if *stream_open => (ObserveChannel::Stream, res),
            }
        };
        let (ch, maybe_item) = shutdown.run_until_cancelled(recv_fut).await?;
        match maybe_item {
            Some(item) => return Some(item),
            None => match ch {
                ObserveChannel::Fact => *fact_open = false,
                ObserveChannel::Stream => *stream_open = false,
            },
        }
    }
}
