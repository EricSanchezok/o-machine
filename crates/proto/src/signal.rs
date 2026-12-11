// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable contracts for the unified asynchronous Signal Bus (`UpcallKind::Signal`,
//! `WS /v1/signal`, `signal.emit`, and `signal.list`): three physically isolated delivery channels
//! separating durable kernel facts, custom extension/operator signals, and live LLM telemetry streams.

use serde::{Deserialize, Serialize};

use crate::Value;
use crate::actor::Actor;
use crate::contract::SignalContract;
use crate::event::{Event, EventStream, StreamFrame};
use crate::id::{BotId, SourceId};
use crate::permissions::{
    ExtensionPermissions, UpcallKind, is_valid_signal_pattern, signal_pattern_matches,
};
use crate::store::{BotStatus, BotSummary};

/// Default maximum serialized JSON byte length for a single [`Signal::Custom`] payload (`64 KiB`).
///
/// Larger binary payloads should be uploaded to `BlobStore` and referenced via `BlobId`.
pub const DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES: usize = 65_536;

/// Maximum number of `custom_patterns` entries allowed in a single [`SignalFilter`].
pub const MAX_SIGNAL_FILTER_PATTERNS: usize = 64;

/// Maximum number of `bot_ids` entries allowed in a single [`SignalFilter`].
pub const MAX_SIGNAL_FILTER_BOT_IDS: usize = 64;

/// Maximum UTF-8 byte length of [`SignalFilter::channel_prefix`].
pub const MAX_SIGNAL_CHANNEL_PREFIX_LEN: usize = 128;

/// Maximum number of declarative [`SignalSpec`] entries one extension may register simultaneously.
pub const MAX_SIGNAL_SPECS_PER_EXTENSION: usize = 128;

/// Maximum UTF-8 byte length of [`SignalSpec::description`].
pub const MAX_SIGNAL_DESCRIPTION_BYTES: usize = 512;

/// Maximum serialized JSON byte length of [`SignalSpec::payload_schema`] (`16 KiB`).
pub const MAX_SIGNAL_SCHEMA_BYTES: usize = 16_384;

/// Logical delivery channel inside `SignalBus` physically isolating kernel facts, custom
/// extension/operator signals, and high-frequency ephemeral streaming deltas (`Fact > Custom > Stream`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalChannel {
    /// Durable post-commit kernel milestones (`Events`, `Turns`, `Bots`, `Usage`, `Skills`, `Runtime`).
    #[default]
    Fact,
    /// Asynchronous custom signals emitted by extensions and operators (`Custom`).
    Custom,
    /// High-frequency ephemeral agent mind-telemetry slices (`Stream`).
    Stream,
}

impl SignalChannel {
    /// Stable lowercase label matching serde wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Custom => "custom",
            Self::Stream => "stream",
        }
    }
}

impl std::fmt::Display for SignalChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-level signal topic selectable in a [`SignalFilter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalTopic {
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
    /// Coarse-grained runtime topology, config, slot, signal-catalog, or oracle mutations (`RuntimeChanged`).
    Runtime,
    /// Security-critical authentication lifecycle facts (`TokenRevoked`).
    Auth,
    /// Custom domain signals emitted via `signal.emit` (`Signal::Custom`).
    Custom,
    /// Ephemeral live agent mind-telemetry stream frames (`Foreground` and specialist `Bot`s).
    Stream,
}

/// Structured reason why a bearer token was invalidated in [`Signal::TokenRevoked`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenRevocationReason {
    /// Explicitly revoked via `token.revoke` or `Gateway::revoke_memory_token`.
    Revoked,
    /// Immediately superseded by `token.rotate` (`grace_secs == 0`).
    Rotated,
    /// Overwritten in-place via `token.put` or `Gateway::set_memory_token`.
    Replaced,
    /// Purged after passing its `expires_at` timestamp (including rotation grace expiry).
    Expired,
}

impl TokenRevocationReason {
    /// Stable lowercase label matching serde wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Revoked => "revoked",
            Self::Rotated => "rotated",
            Self::Replaced => "replaced",
            Self::Expired => "expired",
        }
    }
}

impl std::fmt::Display for TokenRevocationReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Domain category identifying which runtime view changed in [`Signal::RuntimeChanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeChangeKind {
    /// Online capability groups changed (register, unregister, sync, or disconnect).
    Capabilities,
    /// Hot-reloadable runtime configuration changed (`config.patch`).
    Config,
    /// Online Control Plane namespaces changed (host or extension register/unregister).
    ControlNamespaces,
    /// Online declared custom signal catalog changed (`signal.list`).
    Signals,
    /// Live Oracle providers, routes, or model catalog changed (`oracle.*`).
    Oracle,
    /// `Zone 0C` / `Zone B0D` static prompt slots changed (`slot.*`).
    Slots,
    /// Installed host-supervised extensions or their managed configuration changed (`ext.*`).
    Extensions,
}

impl SignalTopic {
    /// Returns the [`SignalChannel`] carrying signals of this topic.
    #[inline]
    #[must_use]
    pub const fn channel(self) -> SignalChannel {
        match self {
            Self::Stream => SignalChannel::Stream,
            Self::Custom => SignalChannel::Custom,
            Self::Events
            | Self::Turns
            | Self::Bots
            | Self::Usage
            | Self::Skills
            | Self::Runtime
            | Self::Auth => SignalChannel::Fact,
        }
    }

    /// Returns `true` when this topic belongs to the ephemeral [`SignalChannel::Stream`] ring.
    #[inline]
    #[must_use]
    pub const fn is_stream(self) -> bool {
        matches!(self, Self::Stream)
    }

    /// Returns `true` when this topic belongs to the [`SignalChannel::Custom`] ring.
    #[inline]
    #[must_use]
    pub const fn is_custom(self) -> bool {
        matches!(self, Self::Custom)
    }

    /// Returns `true` when signals of this topic can carry a specialist [`BotId`] for `bot_ids` filtering.
    #[inline]
    #[must_use]
    pub const fn supports_bot_filter(self) -> bool {
        matches!(
            self,
            Self::Events | Self::Turns | Self::Bots | Self::Usage | Self::Stream
        )
    }
}

/// Declarative custom signal descriptor registered by an extension on `WS /v1/extension`
/// and surfaced via public read-only Control Plane `"signal.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalSpec {
    /// Non-reserved `<namespace>.<event>` signal name (e.g. `"memory.entry.created"`).
    pub name: String,
    /// Optional versioned signal schema contract orthogonal to mount prefix
    /// (e.g. `"signal:realtime.session@1.0"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<SignalContract>,
    /// Concise human-readable description of when this signal is emitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional JSON Schema describing the `payload` object emitted with this signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_schema: Option<Value>,
}

impl SignalSpec {
    /// Creates a minimal [`SignalSpec`] for `name` with an empty description and no schema.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            contract: None,
            description: String::new(),
            payload_schema: None,
        }
    }

    /// Attaches a versioned [`SignalContract`] schema identifier decoupled from instance prefixes.
    #[must_use]
    pub fn with_contract(mut self, contract: SignalContract) -> Self {
        self.contract = Some(contract);
        self
    }

    /// Attaches a concise description for `signal.list` introspection.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Attaches an optional JSON Schema describing the signal payload.
    #[must_use]
    pub fn with_payload_schema(mut self, schema: Value) -> Self {
        self.payload_schema = Some(schema);
        self
    }
}

/// Live entry returned by public read-only Control Plane `"signal.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalSummary {
    /// Non-reserved `<namespace>.<event>` custom signal name.
    pub name: String,
    /// Optional versioned signal schema contract orthogonal to mount prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<SignalContract>,
    /// Owning extension `SourceId` (`None` for host-local signal declarations).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
    /// Concise human-readable description of when this signal is emitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional JSON Schema describing the `payload` object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_schema: Option<Value>,
}

/// Request payload for Control Plane `"signal.emit"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalEmitRequest {
    /// Non-reserved `<namespace>.<event>` custom signal name (e.g. `"memory.entry.created"`).
    pub name: String,
    /// Structured JSON payload (`<= DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES`).
    #[serde(default)]
    pub payload: Value,
    /// Optional parent custom signal ID propagated across causal reaction chains for hop enforcement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_signal_id: Option<String>,
}

impl SignalEmitRequest {
    /// Creates a root [`SignalEmitRequest`] with `name` and JSON `payload`.
    #[must_use]
    pub fn new(name: impl Into<String>, payload: Value) -> Self {
        Self {
            name: name.into(),
            payload,
            parent_signal_id: None,
        }
    }

    /// Attaches a parent signal ID for causal chain attribution and `signal_max_hops` enforcement.
    #[must_use]
    pub fn with_parent_signal_id(mut self, parent_signal_id: impl Into<String>) -> Self {
        self.parent_signal_id = Some(parent_signal_id.into());
        self
    }
}

/// Structured payload of a [`Signal::Custom`] emitted via `"signal.emit"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomSignal {
    /// Server-assigned monotonic signal identifier (e.g. `"sig_42"`).
    pub id: String,
    /// Hierarchical non-reserved `<namespace>.<event>` signal name.
    pub name: String,
    /// Unforgeable authenticated publisher (`Actor::Extension` or `Actor::Control`).
    pub source: Actor,
    /// Server-stamped Unix epoch timestamp in milliseconds.
    pub ts_ms: i64,
    /// Structured JSON payload (`<= DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES`).
    pub payload: Value,
    /// Causal relay hop depth (`0` for root signals).
    #[serde(default)]
    pub hop: u8,
    /// Immediate parent custom signal ID when emitted in reaction to another signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_signal_id: Option<String>,
    /// Root signal ID tying together an entire causal reaction chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
}

/// Receipt returned by Control Plane `"signal.emit"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalEmitReceipt {
    /// Server-assigned monotonic signal identifier (e.g. `"sig_1"`).
    pub id: String,
    /// Emitted custom signal name.
    pub name: String,
    /// Server-stamped Unix epoch timestamp in milliseconds.
    pub ts_ms: i64,
    /// Causal relay hop count (`0` for root signals).
    pub hop: u8,
    /// Root signal ID correlating the entire causal reaction chain.
    pub correlation_id: String,
    /// Number of active custom-ring subscribers at publish time.
    pub delivered_subscribers: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

/// Declarative filter applied to a `SignalSubscription`.
///
/// - When `topics` is non-empty, only signals whose [`Signal::topic`] is listed are matched;
///   `custom_patterns` further narrows [`SignalTopic::Custom`] entries without excluding other
///   explicitly listed topics.
/// - When `topics` is empty:
///   - Non-empty `custom_patterns` alone narrows strictly to [`SignalTopic::Custom`].
///   - `channel_prefix` alone narrows strictly to [`SignalTopic::Events`] on `EventStream::Channel`.
///   - Otherwise all topics across all three channels match.
/// - When `bot_ids` is non-empty, all matched signals must originate from one of those [`BotId`]s.
/// - When `exclude_self` is `true`, [`Signal::Custom`] entries whose `source` matches the
///   subscriber's authenticated [`Actor`] are suppressed to prevent self-echo loops.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalFilter {
    /// Allowed topics (`[]` matches all topics unless narrowed by `channel_prefix` or `custom_patterns`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<SignalTopic>,
    /// Optional channel `SourceId` prefix scope (e.g. `"feishu:"` for a Feishu channel bridge).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_prefix: Option<String>,
    /// Optional specialist `BotId` allowlist scoping all matched topics strictly to those Bots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_ids: Vec<BotId>,
    /// Optional custom signal patterns (`"*"`, `"<prefix>.*"`, or `"<namespace>.<event>"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_patterns: Vec<String>,
    /// Suppresses [`Signal::Custom`] signals emitted by the subscriber itself.
    #[serde(default, skip_serializing_if = "is_false")]
    pub exclude_self: bool,
}

impl SignalFilter {
    /// Matches all topics without channel, bot, or custom-pattern filtering.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            topics: Vec::new(),
            channel_prefix: None,
            bot_ids: Vec::new(),
            custom_patterns: Vec::new(),
            exclude_self: false,
        }
    }

    /// Matches only the specified topics.
    #[must_use]
    pub fn topics(topics: impl Into<Vec<SignalTopic>>) -> Self {
        Self {
            topics: topics.into(),
            channel_prefix: None,
            bot_ids: Vec::new(),
            custom_patterns: Vec::new(),
            exclude_self: false,
        }
    }

    /// Matches strictly [`SignalTopic::Custom`] signals satisfying any pattern in `patterns`.
    ///
    /// Pass `["*"]` or use [`Self::custom_all`] to match every custom signal.
    #[must_use]
    pub fn custom<I, S>(patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            topics: vec![SignalTopic::Custom],
            channel_prefix: None,
            bot_ids: Vec::new(),
            custom_patterns: patterns.into_iter().map(Into::into).collect(),
            exclude_self: false,
        }
    }

    /// Matches every [`SignalTopic::Custom`] signal across all namespaces (`"*"`).
    #[must_use]
    pub fn custom_all() -> Self {
        Self::custom(["*"])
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

    /// Restricts [`Signal::Custom`] delivery to names matching any pattern in `patterns`.
    #[must_use]
    pub fn with_custom_patterns<I, S>(mut self, patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.custom_patterns = patterns.into_iter().map(Into::into).collect();
        self
    }

    /// Enables or disables self-echo suppression for [`Signal::Custom`].
    #[must_use]
    pub const fn with_exclude_self(mut self, exclude_self: bool) -> Self {
        self.exclude_self = exclude_self;
        self
    }

    /// Validates syntax, cardinality limits, and logical satisfiability of this [`SignalFilter`].
    pub fn validate(&self) -> Result<(), String> {
        if self.custom_patterns.len() > MAX_SIGNAL_FILTER_PATTERNS {
            return Err(format!(
                "signal filter custom_patterns exceeds maximum of {MAX_SIGNAL_FILTER_PATTERNS} entries"
            ));
        }
        if self.bot_ids.len() > MAX_SIGNAL_FILTER_BOT_IDS {
            return Err(format!(
                "signal filter bot_ids exceeds maximum of {MAX_SIGNAL_FILTER_BOT_IDS} entries"
            ));
        }
        if let Some(prefix) = &self.channel_prefix {
            let trimmed = prefix.trim();
            if trimmed.is_empty()
                || trimmed != prefix
                || prefix.len() > MAX_SIGNAL_CHANNEL_PREFIX_LEN
            {
                return Err(format!(
                    "invalid signal filter channel_prefix '{prefix}' (must be 1..={MAX_SIGNAL_CHANNEL_PREFIX_LEN} trimmed bytes)"
                ));
            }
        }
        for pattern in &self.custom_patterns {
            if !is_valid_signal_pattern(pattern) {
                return Err(format!(
                    "invalid custom signal pattern '{pattern}' (expected '*', '<ns>.*', '<ns>.<prefix>.*', or '<ns>.<event>' on non-reserved namespaces)"
                ));
            }
        }
        if self.channel_prefix.is_some() && !self.bot_ids.is_empty() {
            return Err(
                "signal filter cannot combine 'channel_prefix' with 'bot_ids' (channel events never carry a bot_id)"
                    .to_owned(),
            );
        }
        if self.channel_prefix.is_some() && !self.custom_patterns.is_empty() {
            return Err(
                "signal filter cannot combine 'channel_prefix' with 'custom_patterns' (custom signals never belong to a channel)"
                    .to_owned(),
            );
        }
        if self.channel_prefix.is_some()
            && !self.topics.is_empty()
            && !self.topics.contains(&SignalTopic::Events)
        {
            return Err(
                "signal filter 'channel_prefix' requires topic 'events' (or empty 'topics')"
                    .to_owned(),
            );
        }
        if !self.custom_patterns.is_empty() && !self.bot_ids.is_empty() {
            return Err(
                "signal filter cannot combine 'custom_patterns' with 'bot_ids' (custom signals never carry a bot_id)"
                    .to_owned(),
            );
        }
        if !self.custom_patterns.is_empty()
            && !self.topics.is_empty()
            && !self.topics.contains(&SignalTopic::Custom)
        {
            return Err(
                "signal filter 'custom_patterns' requires topic 'custom' (or empty 'topics')"
                    .to_owned(),
            );
        }
        if !self.bot_ids.is_empty()
            && !self.topics.is_empty()
            && !self.topics.iter().any(|t| t.supports_bot_filter())
        {
            return Err(
                "signal filter 'bot_ids' matches none of the selected topics (bot_ids applies only to events, turns, bots, usage, or stream)"
                    .to_owned(),
            );
        }
        if !self.wants_facts() && !self.wants_custom() && !self.wants_stream() {
            return Err(
                "signal filter matches no topics (unsatisfiable filter combination)".to_owned(),
            );
        }
        Ok(())
    }

    /// Returns `true` when this filter can match at least one [`SignalChannel::Fact`] topic.
    #[must_use]
    pub fn wants_facts(&self) -> bool {
        if self.channel_prefix.is_some() && !self.bot_ids.is_empty() {
            return false;
        }
        if self.channel_prefix.is_some() {
            if self.topics.is_empty() && !self.custom_patterns.is_empty() {
                return false;
            }
            return self.topics.is_empty() || self.topics.contains(&SignalTopic::Events);
        }
        if self.topics.is_empty() {
            return self.custom_patterns.is_empty();
        }
        self.topics.iter().any(|t| {
            t.channel() == SignalChannel::Fact
                && (self.bot_ids.is_empty() || t.supports_bot_filter())
        })
    }

    /// Returns `true` when this filter can match [`SignalTopic::Events`] signals.
    #[must_use]
    pub fn wants_events(&self) -> bool {
        if self.channel_prefix.is_some() && !self.bot_ids.is_empty() {
            return false;
        }
        if self.topics.is_empty() {
            return self.custom_patterns.is_empty();
        }
        self.topics.contains(&SignalTopic::Events)
    }

    /// Returns `true` when this filter can match [`SignalChannel::Custom`] signals.
    #[must_use]
    pub fn wants_custom(&self) -> bool {
        if self.channel_prefix.is_some() || !self.bot_ids.is_empty() {
            return false;
        }
        self.topics.is_empty() || self.topics.contains(&SignalTopic::Custom)
    }

    /// Returns `true` when this filter can match ephemeral [`SignalChannel::Stream`] frames.
    #[must_use]
    pub fn wants_stream(&self) -> bool {
        if self.channel_prefix.is_some() {
            return false;
        }
        if self.topics.is_empty() {
            return self.custom_patterns.is_empty();
        }
        self.topics.contains(&SignalTopic::Stream)
    }

    /// Returns `true` when this filter can deliver raw conversation transcript content
    /// ([`SignalTopic::Events`] or [`SignalTopic::Stream`]).
    #[must_use]
    pub fn wants_transcript_content(&self) -> bool {
        self.wants_events() || self.wants_stream()
    }

    /// Authorizes this [`SignalFilter`] against a least-privilege extension's permissions.
    ///
    /// - Always requires [`UpcallKind::Signal`].
    /// - Subscribing to transcript-carrying topics (`Events`, `Stream`, or wildcard `SignalFilter::all()`)
    ///   additionally requires [`crate::SyscallScope::TimelineRead`].
    pub fn authorize_for_extension(&self, perms: &ExtensionPermissions) -> Result<(), String> {
        if !perms.allows_upcall(UpcallKind::Signal) {
            return Err(format!(
                "extension '{}' lacks 'signal' upcall permission",
                perms.extension_id
            ));
        }
        if self.wants_transcript_content() && !perms.allows_signal_transcript() {
            return Err(format!(
                "extension '{}' requires 'timeline_read' syscall permission to subscribe to 'events' or 'stream' signal topics (narrow 'topics' or grant 'timeline_read')",
                perms.extension_id
            ));
        }
        Ok(())
    }

    /// Returns `true` if `signal` satisfies this subscription filter (without subscriber identity).
    #[must_use]
    pub fn matches(&self, signal: &Signal) -> bool {
        self.matches_for(signal, None)
    }

    /// Returns `true` if `signal` satisfies this subscription filter for `subscriber`.
    #[must_use]
    pub fn matches_for(&self, signal: &Signal, subscriber: Option<&Actor>) -> bool {
        if self.topics.is_empty() {
            if !self.custom_patterns.is_empty() && !matches!(signal, Signal::Custom { .. }) {
                return false;
            }
        } else if !self.topics.contains(&signal.topic()) {
            return false;
        }
        if let Some(prefix) = &self.channel_prefix {
            let channel_ok = match signal {
                Signal::EventAppended {
                    event: tape_event, ..
                } => matches!(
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
            let Some(got_bot_id) = signal.bot_id() else {
                return false;
            };
            if !self.bot_ids.iter().any(|want| want.as_str() == got_bot_id) {
                return false;
            }
        }
        if let Signal::Custom(custom) = signal {
            if self.exclude_self && subscriber.is_some_and(|sub| sub == &custom.source) {
                return false;
            }
            if !self.custom_patterns.is_empty()
                && !self
                    .custom_patterns
                    .iter()
                    .any(|pat| signal_pattern_matches(pat, &custom.name))
            {
                return false;
            }
        }
        true
    }
}

/// Asynchronous post-commit kernel fact, custom extension/operator signal, or live stream frame
/// published without blocking over `SignalBus`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Signal {
    /// Authoritative tape event committed to `EventStore`.
    EventAppended {
        /// Persisted immutable event record.
        event: Event,
        /// `true` when committed standalone outside any active agent turn (`event.append`).
        #[serde(default, skip_serializing_if = "is_false")]
        standalone: bool,
    },
    /// Foreground or specialist `Bot` turn completed or aborted.
    TurnFinished {
        /// Agent that finished the turn.
        actor: Actor,
        /// Monotonic per-pool turn identifier (`TrajectoryCoordinator` or `BotPool` sequence).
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
    /// Specialist `Bot` metadata was created (`bot.spawn`) or updated (`bot.patch`).
    BotUpdated {
        /// Latest persisted `Bot` summary (including `name`, `role`, `model`, `reasoning_effort`, and `labels`).
        bot: Box<BotSummary>,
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
        /// Domain whose snapshot should be refreshed (`capabilities`, `config`, `control_namespaces`, `signals`, `oracle`, or `slots`).
        kind: RuntimeChangeKind,
    },
    /// A bearer token became invalid (revoked, rotated out, replaced, or expired).
    ///
    /// Carries only non-secret identifiers so downstream extensions (e.g. realtime media routers)
    /// can evict active external sessions bound to `source_id`/`token_id` in milliseconds without
    /// requiring operator `token.list` privileges or `SyscallScope::TimelineRead`.
    TokenRevoked {
        /// Non-secret server token identifier (never the bearer secret or digest).
        token_id: String,
        /// Bound authoritative [`SourceId`] whose credential was invalidated.
        source_id: SourceId,
        /// Structured reason distinguishing emergency revocation from graceful rotation/expiry.
        reason: TokenRevocationReason,
        /// `true` if `source_id` still holds at least one other active unexpired bearer token.
        has_other_active_tokens: bool,
    },
    /// Custom domain signal emitted asynchronously by an extension or operator via `"signal.emit"`.
    Custom(Box<CustomSignal>),
    /// Ephemeral live agent mind-telemetry slice (`Foreground` or specialist `Bot`).
    Stream {
        /// Agent emitting this live stream slice (`Actor::Foreground` or `Actor::Bot`).
        actor: Actor,
        /// Monotonic per-pool turn identifier (`TrajectoryCoordinator` or `BotPool` sequence).
        turn_id: u64,
        /// Live incremental telemetry frame.
        frame: StreamFrame,
    },
}

impl Signal {
    /// Returns the [`SignalTopic`] classifying this signal.
    #[inline]
    #[must_use]
    pub const fn topic(&self) -> SignalTopic {
        match self {
            Self::EventAppended { .. } => SignalTopic::Events,
            Self::TurnFinished { .. } => SignalTopic::Turns,
            Self::BotStatusChanged { .. } | Self::BotUpdated { .. } => SignalTopic::Bots,
            Self::UsageRecorded { .. } => SignalTopic::Usage,
            Self::SkillsChanged { .. } => SignalTopic::Skills,
            Self::RuntimeChanged { .. } => SignalTopic::Runtime,
            Self::TokenRevoked { .. } => SignalTopic::Auth,
            Self::Custom(_) => SignalTopic::Custom,
            Self::Stream { .. } => SignalTopic::Stream,
        }
    }

    /// Returns the [`SignalChannel`] carrying this signal.
    #[inline]
    #[must_use]
    pub const fn channel(&self) -> SignalChannel {
        self.topic().channel()
    }

    /// Returns the server-assigned `id` when this signal is [`Signal::Custom`].
    #[inline]
    #[must_use]
    pub fn custom_id(&self) -> Option<&str> {
        match self {
            Self::Custom(sig) => Some(sig.id.as_str()),
            _ => None,
        }
    }

    /// Returns the owning specialist [`BotId`] string when this signal originates from a `Bot`.
    #[must_use]
    pub fn bot_id(&self) -> Option<&str> {
        match self {
            Self::EventAppended { event, .. } => match &event.stream {
                EventStream::Bot(id) => Some(id.as_str()),
                EventStream::Foreground | EventStream::Channel(_) => None,
            },
            Self::TurnFinished { actor, .. } | Self::Stream { actor, .. } => match actor {
                Actor::Bot { id, .. } => Some(id.as_str()),
                Actor::Foreground | Actor::Extension { .. } | Actor::Control { .. } => None,
            },
            Self::BotStatusChanged { bot_id, .. } => Some(bot_id.as_str()),
            Self::BotUpdated { bot } => Some(bot.id.as_str()),
            Self::UsageRecorded { actor, .. } => actor.strip_prefix("bot:"),
            Self::SkillsChanged { .. }
            | Self::RuntimeChanged { .. }
            | Self::TokenRevoked { .. }
            | Self::Custom(_) => None,
        }
    }
}
