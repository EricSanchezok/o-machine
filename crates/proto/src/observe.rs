// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable contracts for Upcall #3 (`Observe`): asynchronous, out-of-path,
//! non-blocking read-only observation of committed tape facts and live telemetry streams.

use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::event::{Event, EventStream};
use crate::id::BotId;
use crate::store::BotStatus;
use crate::wire::StreamFrame;

/// Logical delivery channel inside `ObserveBus` separating durable low-frequency facts from
/// high-frequency ephemeral streaming deltas.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserveChannel {
    /// Durable post-commit milestones (`Events`, `Turns`, `Bots`, `Usage`).
    #[default]
    Fact,
    /// High-frequency ephemeral agent mind-telemetry slices (`Stream`).
    Stream,
}

impl ObserveChannel {
    /// Stable lowercase label matching serde wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Stream => "stream",
        }
    }
}

impl std::fmt::Display for ObserveChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-level event topic selectable in an [`ObserveFilter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserveTopic {
    /// Committed tape events appended across Foreground, Bot, or Channel streams.
    Events,
    /// Turn completion or abort milestones across Foreground and Bots.
    Turns,
    /// Specialist Bot status transitions (`Running`, `Idle`, `Failed`, `Cancelled`, `Closed`).
    Bots,
    /// Metered LLM inference usage and cost records.
    Usage,
    /// Cloud or remote `Skill` catalog mutations (`SkillsChanged`).
    Skills,
    /// Coarse-grained runtime topology, config, slot, or oracle mutations (`RuntimeChanged`).
    Runtime,
    /// Ephemeral live agent mind-telemetry stream frames (`Foreground` and specialist `Bot`s).
    Stream,
}

/// Domain category identifying which runtime view changed in [`ObserveEvent::RuntimeChanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeChangeKind {
    /// Online capability groups changed (register, unregister, sync, or disconnect).
    Capabilities,
    /// Hot-reloadable runtime configuration changed (`config.patch`).
    Config,
    /// Online Control Plane namespaces changed (host or extension register/unregister).
    ControlNamespaces,
    /// Live Oracle providers, routes, or model catalog changed (`oracle.*`).
    Oracle,
    /// `Zone 0C` / `Zone B0D` static prompt slots changed (`slot.*`).
    Slots,
}

impl ObserveTopic {
    /// Returns the [`ObserveChannel`] carrying events of this topic.
    #[inline]
    #[must_use]
    pub const fn channel(self) -> ObserveChannel {
        match self {
            Self::Stream => ObserveChannel::Stream,
            Self::Events
            | Self::Turns
            | Self::Bots
            | Self::Usage
            | Self::Skills
            | Self::Runtime => ObserveChannel::Fact,
        }
    }

    /// Returns `true` when this topic belongs to the ephemeral [`ObserveChannel::Stream`] ring.
    #[inline]
    #[must_use]
    pub const fn is_stream(self) -> bool {
        matches!(self, Self::Stream)
    }
}

/// Declarative filter applied to an `ObserveSubscription`.
///
/// - An empty `topics` list matches all topics.
/// - When `channel_prefix` is set, [`ObserveEvent::EventAppended`] events on [`EventStream::Channel`]
///   are matched only if their `SourceId` starts with that prefix (non-channel events are excluded).
/// - When `bot_ids` is non-empty, all matched topics (`Events`, `Turns`, `Bots`, `Usage`, `Stream`)
///   are scoped strictly to those specialist [`BotId`]s.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveFilter {
    /// Allowed topics (`[]` subscribes to all topics).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<ObserveTopic>,
    /// Optional channel `SourceId` prefix scope (e.g. `"feishu:"` for a Feishu channel bridge).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_prefix: Option<String>,
    /// Optional specialist `BotId` allowlist scoping all matched topics strictly to those Bots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_ids: Vec<BotId>,
}

impl ObserveFilter {
    /// Matches all topics without channel or bot filtering.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            topics: Vec::new(),
            channel_prefix: None,
            bot_ids: Vec::new(),
        }
    }

    /// Matches only the specified topics.
    #[must_use]
    pub fn topics(topics: impl Into<Vec<ObserveTopic>>) -> Self {
        Self {
            topics: topics.into(),
            channel_prefix: None,
            bot_ids: Vec::new(),
        }
    }

    /// Restricts `EventAppended` delivery to `EventStream::Channel` entries matching `prefix`.
    #[must_use]
    pub fn with_channel_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.channel_prefix = Some(prefix.into());
        self
    }

    /// Restricts all matched topics strictly to the specified specialist [`BotId`]s.
    #[must_use]
    pub fn with_bot_ids(mut self, bot_ids: impl IntoIterator<Item = BotId>) -> Self {
        self.bot_ids = bot_ids.into_iter().collect();
        self
    }

    /// Returns `true` when this filter can match at least one [`ObserveChannel::Fact`] topic.
    #[must_use]
    pub fn wants_facts(&self) -> bool {
        if self.channel_prefix.is_some() && !self.bot_ids.is_empty() {
            return false;
        }
        if self.channel_prefix.is_some() {
            return self.topics.is_empty() || self.topics.contains(&ObserveTopic::Events);
        }
        self.topics.is_empty() || self.topics.iter().any(|t| !t.is_stream())
    }

    /// Returns `true` when this filter can match ephemeral [`ObserveChannel::Stream`] frames.
    #[must_use]
    pub fn wants_stream(&self) -> bool {
        if self.channel_prefix.is_some() {
            return false;
        }
        self.topics.is_empty() || self.topics.contains(&ObserveTopic::Stream)
    }

    /// Returns `true` if `event` satisfies this subscription filter.
    #[must_use]
    pub fn matches(&self, event: &ObserveEvent) -> bool {
        if !self.topics.is_empty() && !self.topics.contains(&event.topic()) {
            return false;
        }
        if let Some(prefix) = &self.channel_prefix {
            let channel_ok = match event {
                ObserveEvent::EventAppended { event: tape_event } => matches!(
                    &tape_event.stream,
                    EventStream::Channel(src) if src.as_str().starts_with(prefix.as_str())
                ),
                _ => false,
            };
            if !channel_ok {
                return false;
            }
        }
        if !self.bot_ids.is_empty() {
            let Some(got_bot_id) = event.bot_id() else {
                return false;
            };
            if !self.bot_ids.iter().any(|want| want.as_str() == got_bot_id) {
                return false;
            }
        }
        true
    }
}

/// Read-only post-commit fact or live stream frame published asynchronously by `ObserveBus`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ObserveEvent {
    /// Authoritative tape event committed to `EventStore`.
    EventAppended {
        /// Persisted immutable event record.
        event: Event,
    },
    /// Foreground or specialist `Bot` turn completed or aborted.
    TurnFinished {
        /// Agent that finished the turn.
        actor: Actor,
        /// Monotonic per-pool turn identifier (`ForegroundDriver` or `BotPool` sequence).
        turn_id: u64,
        /// `true` when terminated via cancellation/stop/shutdown rather than natural completion.
        aborted: bool,
        /// Final committed event ID on the actor's timeline, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        final_event_id: Option<u64>,
    },
    /// Specialist `Bot` transitioned lifecycle status.
    BotStatusChanged {
        /// Persistent `Bot` identifier.
        bot_id: BotId,
        /// Human-readable `Bot` handle.
        name: String,
        /// New typed lifecycle status (`Idle`, `Running`, `Failed`, `Cancelled`, `Closed`).
        status: BotStatus,
        /// Optional distilled status summary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_note: Option<String>,
    },
    /// Metered LLM inference attempt recorded.
    UsageRecorded {
        /// Attribution actor tag (`"foreground"`, `"bot:<id>"`, `"ext:<id>"`, etc.).
        actor: String,
        /// Concrete model identifier.
        model: String,
        /// Concrete vendor identifier.
        vendor: String,
        /// Uncached prompt tokens.
        input_tokens: u64,
        /// Prompt tokens read from provider KV cache.
        cached_read_tokens: u64,
        /// Prompt tokens written into provider KV cache.
        cached_write_tokens: u64,
        /// Visible completion/tool tokens.
        output_tokens: u64,
        /// Internal reasoning tokens.
        reasoning_tokens: u64,
        /// Optional USD cost estimate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        /// End-to-end latency in milliseconds.
        latency_ms: u64,
    },
    /// Cloud or remote `Skill` catalog changed (add, update, delete, or remote mount/unmount).
    SkillsChanged {
        /// Canonical `"sha256:<64-hex>"` digest over the sorted `(name, tree_sha256)` skill catalog.
        root_sha256: String,
    },
    /// Coarse-grained invalidation signal notifying dashboards that a runtime domain changed.
    RuntimeChanged {
        /// Domain whose snapshot should be refreshed (`capabilities`, `config`, `control_namespaces`, `oracle`, or `slots`).
        kind: RuntimeChangeKind,
    },
    /// Ephemeral live agent mind-telemetry slice (`Foreground` or specialist `Bot`).
    Stream {
        /// Agent emitting this live stream slice (`Actor::Foreground` or `Actor::Bot`).
        actor: Actor,
        /// Monotonic per-pool turn identifier (`ForegroundDriver` or `BotPool` sequence).
        turn_id: u64,
        /// Live incremental telemetry frame.
        frame: StreamFrame,
    },
}

impl ObserveEvent {
    /// Returns the [`ObserveTopic`] classifying this event.
    #[inline]
    #[must_use]
    pub const fn topic(&self) -> ObserveTopic {
        match self {
            Self::EventAppended { .. } => ObserveTopic::Events,
            Self::TurnFinished { .. } => ObserveTopic::Turns,
            Self::BotStatusChanged { .. } => ObserveTopic::Bots,
            Self::UsageRecorded { .. } => ObserveTopic::Usage,
            Self::SkillsChanged { .. } => ObserveTopic::Skills,
            Self::RuntimeChanged { .. } => ObserveTopic::Runtime,
            Self::Stream { .. } => ObserveTopic::Stream,
        }
    }

    /// Returns the owning specialist [`BotId`] string when this event originates from a `Bot`.
    #[must_use]
    pub fn bot_id(&self) -> Option<&str> {
        match self {
            Self::EventAppended { event } => match &event.stream {
                EventStream::Bot(id) => Some(id.as_str()),
                EventStream::Foreground | EventStream::Channel(_) => None,
            },
            Self::TurnFinished { actor, .. } | Self::Stream { actor, .. } => match actor {
                Actor::Bot { id, .. } => Some(id.as_str()),
                Actor::Foreground | Actor::Extension { .. } | Actor::Control { .. } => None,
            },
            Self::BotStatusChanged { bot_id, .. } => Some(bot_id.as_str()),
            Self::UsageRecorded { actor, .. } => actor.strip_prefix("bot:"),
            Self::SkillsChanged { .. } | Self::RuntimeChanged { .. } => None,
        }
    }
}
