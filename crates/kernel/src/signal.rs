// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified three-channel asynchronous, non-blocking Signal Bus ([`SignalBus`]) and filtered
//! subscription stream ([`SignalSubscription`]).
//!
//! Durable kernel facts (`Events`, `Turns`, `Bots`, `Usage`, `Skills`, `Runtime`), custom
//! extension/operator signals (`Custom`), and high-frequency ephemeral stream slices (`Stream`)
//! flow through three physically isolated bounded `Arc<Signal>` broadcast rings
//! (`Fact > Custom > Stream`) so neither custom signal floods nor token-streaming bursts can ever
//! evict kernel facts, and non-matching subscribers perform zero JSON AST clones.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use proto::signal::{CustomSignal, Signal, SignalChannel, SignalFilter};
use proto::{Actor, PresentationFormats};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

/// Default ring capacity for durable kernel fact topics (`Events`, `Turns`, `Bots`, `Usage`, `Skills`, `Runtime`).
pub const DEFAULT_FACT_SIGNAL_CAPACITY: usize = 2_048;

/// Default ring capacity for custom extension/operator signals (`Custom`).
pub const DEFAULT_CUSTOM_SIGNAL_CAPACITY: usize = 2_048;

/// Default ring capacity for ephemeral live `Stream` deltas.
pub const DEFAULT_STREAM_SIGNAL_CAPACITY: usize = 512;

struct CustomSubscriberEntry {
    filter: SignalFilter,
    subscriber: Option<Actor>,
}

/// Lightweight registry of active `Custom`-ring subscribers enabling exact post-filter delivery
/// counting in [`SignalBus::publish_custom`] without holding any back-reference to [`SignalBus`].
#[derive(Default)]
struct CustomSubscriberRegistry {
    next_id: AtomicU64,
    entries: RwLock<HashMap<u64, CustomSubscriberEntry>>,
}

impl CustomSubscriberRegistry {
    fn register(&self, filter: SignalFilter, subscriber: Option<Actor>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, CustomSubscriberEntry { filter, subscriber });
        id
    }

    fn unregister(&self, id: u64) {
        self.entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    }

    fn count_matching(&self, signal: &Signal) -> usize {
        self.entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|entry| entry.filter.matches_for(signal, entry.subscriber.as_ref()))
            .count()
    }
}

/// Non-blocking three-channel broadcast bus isolating kernel facts, custom signals, and live streams.
pub struct SignalBus {
    fact: broadcast::Sender<Arc<Signal>>,
    custom: broadcast::Sender<Arc<Signal>>,
    stream: broadcast::Sender<Arc<Signal>>,
    custom_registry: Arc<CustomSubscriberRegistry>,
}

impl std::fmt::Debug for SignalBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalBus")
            .field("fact_subscribers", &self.fact.receiver_count())
            .field("custom_subscribers", &self.custom.receiver_count())
            .field("stream_subscribers", &self.stream.receiver_count())
            .finish_non_exhaustive()
    }
}

impl Default for SignalBus {
    fn default() -> Self {
        Self::new(
            DEFAULT_FACT_SIGNAL_CAPACITY,
            DEFAULT_CUSTOM_SIGNAL_CAPACITY,
            DEFAULT_STREAM_SIGNAL_CAPACITY,
        )
    }
}

impl SignalBus {
    /// Creates a three-channel [`SignalBus`] backed by independent bounded rings (each `>= 16`).
    #[must_use]
    pub fn new(fact_capacity: usize, custom_capacity: usize, stream_capacity: usize) -> Self {
        let (fact, _fact_rx) = broadcast::channel(fact_capacity.max(16));
        let (custom, _custom_rx) = broadcast::channel(custom_capacity.max(16));
        let (stream, _stream_rx) = broadcast::channel(stream_capacity.max(16));
        Self {
            fact,
            custom,
            stream,
            custom_registry: Arc::new(CustomSubscriberRegistry::default()),
        }
    }

    /// Number of active subscriptions listening to ephemeral `Stream` frames.
    #[inline]
    #[must_use]
    pub fn stream_subscriber_count(&self) -> usize {
        self.stream.receiver_count()
    }

    /// Publishes a [`Signal`] to its owning channel (`Fact`, `Custom`, or `Stream`) without blocking.
    #[inline]
    pub fn publish(&self, signal: Signal) {
        let tx = match signal.topic().channel() {
            SignalChannel::Fact => &self.fact,
            SignalChannel::Custom => &self.custom,
            SignalChannel::Stream => &self.stream,
        };
        if tx.receiver_count() > 0 {
            let _ = tx.send(Arc::new(signal));
        }
    }

    /// Publishes a [`CustomSignal`] onto the dedicated `Custom` ring and returns the exact count
    /// of active subscribers whose filter (including `custom_patterns` and `exclude_self`) matches.
    #[inline]
    pub fn publish_custom(&self, signal: CustomSignal) -> usize {
        if self.custom.receiver_count() == 0 {
            return 0;
        }
        let wrapped = Arc::new(Signal::Custom(Box::new(signal)));
        let matched = self.custom_registry.count_matching(&wrapped);
        if self.custom.send(wrapped).is_err() {
            return 0;
        }
        matched
    }

    /// Evaluates `build` and publishes to the durable `Fact` channel only when at least one fact
    /// subscriber is active (zero-allocation fast path).
    #[inline]
    pub fn publish_fact_with(&self, build: impl FnOnce() -> Signal) {
        if self.fact.receiver_count() > 0 {
            let _ = self.fact.send(Arc::new(build()));
        }
    }

    /// Evaluates `build` and publishes to the ephemeral `Stream` channel only when at least one
    /// stream subscriber is active (zero-allocation fast path even when fact subscribers exist).
    #[inline]
    pub fn publish_stream_with(&self, build: impl FnOnce() -> Signal) {
        if self.stream.receiver_count() > 0 {
            let _ = self.stream.send(Arc::new(build()));
        }
    }

    /// Subscribes only to the underlying channel(s) required by `filter` without subscriber identity.
    /// Dropping the returned handle automatically unsubscribes.
    #[must_use]
    pub fn subscribe(&self, filter: SignalFilter) -> SignalSubscription {
        self.subscribe_for(filter, None)
    }

    /// Subscribes only to the underlying channel(s) required by `filter`, binding `subscriber`
    /// for authoritative `exclude_self` echo suppression on [`Signal::Custom`].
    #[must_use]
    pub fn subscribe_for(
        &self,
        filter: SignalFilter,
        subscriber: Option<Actor>,
    ) -> SignalSubscription {
        let fact_rx = filter.wants_facts().then(|| self.fact.subscribe());
        let (custom_rx, custom_registration) = if filter.wants_custom() {
            let id = self
                .custom_registry
                .register(filter.clone(), subscriber.clone());
            (
                Some(self.custom.subscribe()),
                Some((Arc::clone(&self.custom_registry), id)),
            )
        } else {
            (None, None)
        };
        let stream_rx = filter.wants_stream().then(|| self.stream.subscribe());
        SignalSubscription {
            fact_rx,
            custom_rx,
            stream_rx,
            custom_registration,
            filter,
            subscriber,
            presentation_formats: None,
        }
    }
}

/// Outcome returned by [`SignalSubscription::recv`].
#[derive(Debug, Clone, PartialEq)]
pub enum SignalRecv {
    /// Next reference-counted signal matching the subscription's [`SignalFilter`].
    Signal(Arc<Signal>),
    /// Subscriber fell behind the bounded ring on `channel` and skipped `skipped` entries.
    Lagged {
        /// Which ring (`Fact`, `Custom`, or `Stream`) experienced overflow.
        channel: SignalChannel,
        /// Number of ring entries overwritten before the subscriber caught up.
        skipped: u64,
    },
    /// Bus closed (owning `Kernel` dropped).
    Closed,
}

/// Filtered three-channel async receiver for [`Signal`]s. Unsubscribes automatically on `Drop`.
pub struct SignalSubscription {
    fact_rx: Option<broadcast::Receiver<Arc<Signal>>>,
    custom_rx: Option<broadcast::Receiver<Arc<Signal>>>,
    stream_rx: Option<broadcast::Receiver<Arc<Signal>>>,
    custom_registration: Option<(Arc<CustomSubscriberRegistry>, u64)>,
    filter: SignalFilter,
    subscriber: Option<Actor>,
    presentation_formats: Option<Arc<PresentationFormats>>,
}

impl Drop for SignalSubscription {
    fn drop(&mut self) {
        if let Some((registry, id)) = self.custom_registration.take() {
            registry.unregister(id);
        }
    }
}

impl std::fmt::Debug for SignalSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalSubscription")
            .field("filter", &self.filter)
            .field("subscriber", &self.subscriber)
            .field("has_fact_rx", &self.fact_rx.is_some())
            .field("has_custom_rx", &self.custom_rx.is_some())
            .field("has_stream_rx", &self.stream_rx.is_some())
            .finish_non_exhaustive()
    }
}

impl SignalSubscription {
    /// Returns the active [`SignalFilter`] for this subscription.
    #[inline]
    #[must_use]
    pub fn filter(&self) -> &SignalFilter {
        &self.filter
    }

    /// Attaches negotiated [`PresentationFormats`] so `Signal::EventAppended` payloads are
    /// projected per subscriber while keeping internal/extension subscribers untouched.
    pub(crate) fn with_presentation_formats(mut self, formats: Arc<PresentationFormats>) -> Self {
        self.presentation_formats = Some(formats);
        self
    }

    /// Awaits the next matching [`Signal`], enforcing strict `Fact > Custom > Stream` priority
    /// when multiple channels are subscribed and reporting ring lag per channel explicitly.
    pub async fn recv(&mut self) -> SignalRecv {
        loop {
            let outcome =
                select_next_channel(&mut self.fact_rx, &mut self.custom_rx, &mut self.stream_rx)
                    .await;
            let Some((channel, res)) = outcome else {
                return SignalRecv::Closed;
            };
            match res {
                Ok(signal) if self.filter.matches_for(&signal, self.subscriber.as_ref()) => {
                    return SignalRecv::Signal(project_signal(
                        signal,
                        self.presentation_formats.as_deref(),
                    ));
                }
                Ok(_) => {}
                Err(RecvError::Lagged(skipped)) => {
                    return SignalRecv::Lagged { channel, skipped };
                }
                Err(RecvError::Closed) => {
                    match channel {
                        SignalChannel::Fact => self.fact_rx = None,
                        SignalChannel::Custom => self.custom_rx = None,
                        SignalChannel::Stream => self.stream_rx = None,
                    }
                    if self.fact_rx.is_none()
                        && self.custom_rx.is_none()
                        && self.stream_rx.is_none()
                    {
                        return SignalRecv::Closed;
                    }
                }
            }
        }
    }

    /// Non-blocking poll for the next matching signal already queued (`Fact > Custom > Stream`).
    pub fn try_recv(&mut self) -> Option<SignalRecv> {
        let formats = self.presentation_formats.as_deref();
        let has_others_after_fact = self.custom_rx.is_some() || self.stream_rx.is_some();
        if let Some(res) = try_recv_channel(
            &mut self.fact_rx,
            SignalChannel::Fact,
            &self.filter,
            self.subscriber.as_ref(),
            formats,
        ) && (!matches!(res, SignalRecv::Closed) || !has_others_after_fact)
        {
            return Some(res);
        }
        let has_others_after_custom = self.fact_rx.is_some() || self.stream_rx.is_some();
        if let Some(res) = try_recv_channel(
            &mut self.custom_rx,
            SignalChannel::Custom,
            &self.filter,
            self.subscriber.as_ref(),
            formats,
        ) && (!matches!(res, SignalRecv::Closed) || !has_others_after_custom)
        {
            return Some(res);
        }
        let has_others_after_stream = self.fact_rx.is_some() || self.custom_rx.is_some();
        if let Some(res) = try_recv_channel(
            &mut self.stream_rx,
            SignalChannel::Stream,
            &self.filter,
            self.subscriber.as_ref(),
            formats,
        ) && (!matches!(res, SignalRecv::Closed) || !has_others_after_stream)
        {
            return Some(res);
        }
        if self.fact_rx.is_none() && self.custom_rx.is_none() && self.stream_rx.is_none() {
            return Some(SignalRecv::Closed);
        }
        None
    }
}

/// Keep shared bus events borrowed unless this subscriber needs a different presentation view.
fn project_signal(mut signal: Arc<Signal>, formats: Option<&PresentationFormats>) -> Arc<Signal> {
    if let Some(formats) = formats
        && let Signal::EventAppended { event, .. } = signal.as_ref()
        && formats.needs_fallback(event.kind.message_parts())
        && let Signal::EventAppended { event, .. } = Arc::make_mut(&mut signal)
    {
        formats.project_event(event);
    }
    signal
}

async fn select_next_channel(
    fact_rx: &mut Option<broadcast::Receiver<Arc<Signal>>>,
    custom_rx: &mut Option<broadcast::Receiver<Arc<Signal>>>,
    stream_rx: &mut Option<broadcast::Receiver<Arc<Signal>>>,
) -> Option<(SignalChannel, std::result::Result<Arc<Signal>, RecvError>)> {
    if fact_rx.is_none() && custom_rx.is_none() && stream_rx.is_none() {
        return None;
    }
    Some(tokio::select! {
        biased;
        res = recv_opt(fact_rx), if fact_rx.is_some() => (SignalChannel::Fact, res),
        res = recv_opt(custom_rx), if custom_rx.is_some() => (SignalChannel::Custom, res),
        res = recv_opt(stream_rx), if stream_rx.is_some() => (SignalChannel::Stream, res),
    })
}

async fn recv_opt(
    slot: &mut Option<broadcast::Receiver<Arc<Signal>>>,
) -> std::result::Result<Arc<Signal>, RecvError> {
    match slot.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn try_recv_channel(
    slot: &mut Option<broadcast::Receiver<Arc<Signal>>>,
    channel: SignalChannel,
    filter: &SignalFilter,
    subscriber: Option<&Actor>,
    presentation_formats: Option<&PresentationFormats>,
) -> Option<SignalRecv> {
    loop {
        let rx = slot.as_mut()?;
        match rx.try_recv() {
            Ok(signal) if filter.matches_for(&signal, subscriber) => {
                return Some(SignalRecv::Signal(project_signal(
                    signal,
                    presentation_formats,
                )));
            }
            Ok(_) => {}
            Err(TryRecvError::Lagged(skipped)) => {
                return Some(SignalRecv::Lagged { channel, skipped });
            }
            Err(TryRecvError::Closed) => {
                *slot = None;
                return Some(SignalRecv::Closed);
            }
            Err(TryRecvError::Empty) => return None,
        }
    }
}
