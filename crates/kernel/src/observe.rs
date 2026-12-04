// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Upcall #3 (`Observe`): dual-channel asynchronous, non-blocking post-commit event bus
//! ([`ObserveBus`]) and filtered subscription stream ([`ObserveSubscription`]).
//!
//! Durable low-frequency facts (`Events`, `Turns`, `Bots`, `Usage`) and high-frequency ephemeral
//! stream slices (`Stream`) flow through completely separate broadcast rings so token-streaming
//! bursts can never evict committed facts from fact-only observers.

use proto::observe::{ObserveChannel, ObserveEvent, ObserveFilter};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

/// Default ring capacity for durable fact topics (`Events`, `Turns`, `Bots`, `Usage`).
pub const DEFAULT_FACT_OBSERVE_CAPACITY: usize = 2_048;

/// Default ring capacity for ephemeral live `Stream` deltas.
pub const DEFAULT_STREAM_OBSERVE_CAPACITY: usize = 512;

/// Non-blocking dual-channel broadcast bus separating committed facts from live stream slices.
pub struct ObserveBus {
    fact_tx: broadcast::Sender<ObserveEvent>,
    stream_tx: broadcast::Sender<ObserveEvent>,
}

impl std::fmt::Debug for ObserveBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObserveBus")
            .field("fact_subscribers", &self.fact_tx.receiver_count())
            .field("stream_subscribers", &self.stream_tx.receiver_count())
            .finish()
    }
}

impl Default for ObserveBus {
    fn default() -> Self {
        Self::new(
            DEFAULT_FACT_OBSERVE_CAPACITY,
            DEFAULT_STREAM_OBSERVE_CAPACITY,
        )
    }
}

impl ObserveBus {
    /// Creates a dual-channel [`ObserveBus`] backed by independent bounded rings (each `>= 16`).
    #[must_use]
    pub fn new(fact_capacity: usize, stream_capacity: usize) -> Self {
        let (fact_tx, _fact_rx) = broadcast::channel(fact_capacity.max(16));
        let (stream_tx, _stream_rx) = broadcast::channel(stream_capacity.max(16));
        Self { fact_tx, stream_tx }
    }

    /// Returns `true` when at least one active [`ObserveSubscription`] is listening on either channel.
    #[inline]
    #[must_use]
    pub fn has_subscribers(&self) -> bool {
        self.fact_tx.receiver_count() > 0 || self.stream_tx.receiver_count() > 0
    }

    /// Number of active subscriptions listening to durable fact topics.
    #[inline]
    #[must_use]
    pub fn fact_subscriber_count(&self) -> usize {
        self.fact_tx.receiver_count()
    }

    /// Number of active subscriptions listening to ephemeral `Stream` frames.
    #[inline]
    #[must_use]
    pub fn stream_subscriber_count(&self) -> usize {
        self.stream_tx.receiver_count()
    }

    /// Publishes an [`ObserveEvent`] to its owning channel (`Fact` or `Stream`) without blocking.
    #[inline]
    pub fn publish(&self, event: ObserveEvent) {
        let tx = match event.topic().channel() {
            ObserveChannel::Fact => &self.fact_tx,
            ObserveChannel::Stream => &self.stream_tx,
        };
        if tx.receiver_count() > 0 {
            let _ = tx.send(event);
        }
    }

    /// Evaluates `build` and publishes to the durable `Fact` channel only when at least one fact
    /// subscriber is active (zero-allocation fast path).
    #[inline]
    pub fn publish_fact_with(&self, build: impl FnOnce() -> ObserveEvent) {
        if self.fact_tx.receiver_count() > 0 {
            let _ = self.fact_tx.send(build());
        }
    }

    /// Evaluates `build` and publishes to the ephemeral `Stream` channel only when at least one
    /// stream subscriber is active (zero-allocation fast path even when fact observers exist).
    #[inline]
    pub fn publish_stream_with(&self, build: impl FnOnce() -> ObserveEvent) {
        if self.stream_tx.receiver_count() > 0 {
            let _ = self.stream_tx.send(build());
        }
    }

    /// Subscribes only to the underlying channel(s) required by `filter`.
    /// Dropping the returned handle automatically unsubscribes.
    #[must_use]
    pub fn subscribe(&self, filter: ObserveFilter) -> ObserveSubscription {
        let fact_rx = filter.wants_facts().then(|| self.fact_tx.subscribe());
        let stream_rx = filter.wants_stream().then(|| self.stream_tx.subscribe());
        ObserveSubscription {
            fact_rx,
            stream_rx,
            filter,
        }
    }
}

/// Outcome returned by [`ObserveSubscription::recv`].
#[derive(Debug, Clone, PartialEq)]
pub enum ObserveRecv {
    /// Next event matching the subscription's [`ObserveFilter`].
    Event(ObserveEvent),
    /// Subscriber fell behind the bounded ring on `channel` and skipped `skipped` entries.
    Lagged {
        /// Which ring (`Fact` or `Stream`) experienced overflow.
        channel: ObserveChannel,
        /// Number of ring entries overwritten before the subscriber caught up.
        skipped: u64,
    },
    /// Bus closed (owning `Kernel` dropped).
    Closed,
}

/// Filtered dual-channel async receiver for [`ObserveEvent`]s. Unsubscribes automatically on `Drop`.
pub struct ObserveSubscription {
    fact_rx: Option<broadcast::Receiver<ObserveEvent>>,
    stream_rx: Option<broadcast::Receiver<ObserveEvent>>,
    filter: ObserveFilter,
}

impl std::fmt::Debug for ObserveSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObserveSubscription")
            .field("filter", &self.filter)
            .field("has_fact_rx", &self.fact_rx.is_some())
            .field("has_stream_rx", &self.stream_rx.is_some())
            .finish_non_exhaustive()
    }
}

impl ObserveSubscription {
    /// Returns the active [`ObserveFilter`] for this subscription.
    #[inline]
    #[must_use]
    pub fn filter(&self) -> &ObserveFilter {
        &self.filter
    }

    /// Awaits the next matching [`ObserveEvent`], prioritizing durable facts over ephemeral deltas
    /// when both channels are subscribed and reporting ring lag per channel explicitly.
    pub async fn recv(&mut self) -> ObserveRecv {
        loop {
            let outcome = match (&mut self.fact_rx, &mut self.stream_rx) {
                (Some(fact_rx), None) => recv_channel(fact_rx, ObserveChannel::Fact).await,
                (None, Some(stream_rx)) => recv_channel(stream_rx, ObserveChannel::Stream).await,
                (Some(fact_rx), Some(stream_rx)) => {
                    tokio::select! {
                        biased;
                        res = fact_rx.recv() => (ObserveChannel::Fact, res),
                        res = stream_rx.recv() => (ObserveChannel::Stream, res),
                    }
                }
                (None, None) => return ObserveRecv::Closed,
            };

            match outcome {
                (_, Ok(event)) if self.filter.matches(&event) => return ObserveRecv::Event(event),
                (_, Ok(_)) => {}
                (channel, Err(RecvError::Lagged(skipped))) => {
                    return ObserveRecv::Lagged { channel, skipped };
                }
                (ObserveChannel::Fact, Err(RecvError::Closed)) => {
                    self.fact_rx = None;
                    if self.stream_rx.is_none() {
                        return ObserveRecv::Closed;
                    }
                }
                (ObserveChannel::Stream, Err(RecvError::Closed)) => {
                    self.stream_rx = None;
                    if self.fact_rx.is_none() {
                        return ObserveRecv::Closed;
                    }
                }
            }
        }
    }

    /// Non-blocking poll for the next matching event already queued (checking `Fact` before `Stream`).
    pub fn try_recv(&mut self) -> Option<ObserveRecv> {
        if let Some(res) = try_recv_channel(&mut self.fact_rx, ObserveChannel::Fact, &self.filter)
            && (!matches!(res, ObserveRecv::Closed) || self.stream_rx.is_none())
        {
            return Some(res);
        }
        if let Some(res) =
            try_recv_channel(&mut self.stream_rx, ObserveChannel::Stream, &self.filter)
            && (!matches!(res, ObserveRecv::Closed) || self.fact_rx.is_none())
        {
            return Some(res);
        }
        if self.fact_rx.is_none() && self.stream_rx.is_none() {
            return Some(ObserveRecv::Closed);
        }
        None
    }
}

async fn recv_channel(
    rx: &mut broadcast::Receiver<ObserveEvent>,
    channel: ObserveChannel,
) -> (ObserveChannel, std::result::Result<ObserveEvent, RecvError>) {
    (channel, rx.recv().await)
}

fn try_recv_channel(
    slot: &mut Option<broadcast::Receiver<ObserveEvent>>,
    channel: ObserveChannel,
    filter: &ObserveFilter,
) -> Option<ObserveRecv> {
    loop {
        let rx = slot.as_mut()?;
        match rx.try_recv() {
            Ok(event) if filter.matches(&event) => return Some(ObserveRecv::Event(event)),
            Ok(_) => {}
            Err(TryRecvError::Lagged(skipped)) => {
                return Some(ObserveRecv::Lagged { channel, skipped });
            }
            Err(TryRecvError::Closed) => {
                *slot = None;
                return Some(ObserveRecv::Closed);
            }
            Err(TryRecvError::Empty) => return None,
        }
    }
}
