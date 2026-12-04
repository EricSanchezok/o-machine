// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Upcall #3 (`Observe`): asynchronous, non-blocking post-commit event bus (`ObserveBus`) and
//! filtered subscription stream (`ObserveSubscription`).
//!
//! Publishing never awaits slow subscribers; lagged consumers receive a deterministic lag count
//! and catch up durably from `EventStore` using their last processed event cursor.

use proto::observe::{ObserveEvent, ObserveFilter};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

/// Default ring capacity of [`ObserveBus`] before slow subscribers observe lag.
pub const DEFAULT_OBSERVE_CAPACITY: usize = 512;

/// Non-blocking broadcast bus publishing committed facts and live stream slices to observers.
pub struct ObserveBus {
    tx: broadcast::Sender<ObserveEvent>,
}

impl std::fmt::Debug for ObserveBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObserveBus")
            .field("subscribers", &self.tx.receiver_count())
            .finish()
    }
}

impl Default for ObserveBus {
    fn default() -> Self {
        Self::new(DEFAULT_OBSERVE_CAPACITY)
    }
}

impl ObserveBus {
    /// Creates an [`ObserveBus`] backed by a bounded ring of `capacity` events (`>= 16`).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(16));
        Self { tx }
    }

    /// Returns `true` when at least one active [`ObserveSubscription`] is listening.
    #[inline]
    #[must_use]
    pub fn has_subscribers(&self) -> bool {
        self.tx.receiver_count() > 0
    }

    /// Number of currently active subscriptions.
    #[inline]
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Publishes an [`ObserveEvent`] without ever blocking the caller.
    #[inline]
    pub fn publish(&self, event: ObserveEvent) {
        if self.tx.receiver_count() > 0 {
            let _ = self.tx.send(event);
        }
    }

    /// Evaluates `build` and publishes only when at least one subscriber is active (zero-allocation fast path).
    #[inline]
    pub fn publish_with(&self, build: impl FnOnce() -> ObserveEvent) {
        if self.tx.receiver_count() > 0 {
            let _ = self.tx.send(build());
        }
    }

    /// Subscribes to future [`ObserveEvent`]s matching `filter`. Dropping the returned handle auto-unsubscribes.
    #[must_use]
    pub fn subscribe(&self, filter: ObserveFilter) -> ObserveSubscription {
        ObserveSubscription {
            rx: self.tx.subscribe(),
            filter,
        }
    }
}

/// Outcome returned by [`ObserveSubscription::recv`].
#[derive(Debug, Clone, PartialEq)]
pub enum ObserveRecv {
    /// Next event matching the subscription's [`ObserveFilter`].
    Event(ObserveEvent),
    /// Subscriber fell behind the bounded ring and skipped `skipped` events (resume from `EventStore` cursor).
    Lagged {
        /// Number of ring entries overwritten before the subscriber caught up.
        skipped: u64,
    },
    /// Bus closed (owning `Kernel` dropped).
    Closed,
}

/// Filtered async receiver for [`ObserveEvent`]s. Unsubscribes automatically on `Drop`.
pub struct ObserveSubscription {
    rx: broadcast::Receiver<ObserveEvent>,
    filter: ObserveFilter,
}

impl std::fmt::Debug for ObserveSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObserveSubscription")
            .field("filter", &self.filter)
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

    /// Awaits the next matching [`ObserveEvent`], reporting ring lag or bus closure explicitly.
    pub async fn recv(&mut self) -> ObserveRecv {
        loop {
            match self.rx.recv().await {
                Ok(event) if self.filter.matches(&event) => return ObserveRecv::Event(event),
                Ok(_) => {}
                Err(RecvError::Lagged(skipped)) => return ObserveRecv::Lagged { skipped },
                Err(RecvError::Closed) => return ObserveRecv::Closed,
            }
        }
    }

    /// Non-blocking poll for the next matching event already queued in the ring.
    pub fn try_recv(&mut self) -> Option<ObserveRecv> {
        loop {
            match self.rx.try_recv() {
                Ok(event) if self.filter.matches(&event) => return Some(ObserveRecv::Event(event)),
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                    return Some(ObserveRecv::Lagged { skipped });
                }
                Err(broadcast::error::TryRecvError::Closed) => return Some(ObserveRecv::Closed),
                Err(broadcast::error::TryRecvError::Empty) => return None,
            }
        }
    }
}
