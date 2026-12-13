// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure in-memory isolated Foreground trajectory state machine (`u = (X_u, v_u, δ_u, B_u, r_u)`).
//!
//! Accumulates speculative trajectory deltas, private `Deferrable` side-effect buffers, and
//! resolved resource footprints (`R^res`, `W^res`) without mutating `Timeline::Foreground` until
//! atomic [`crate::store::EventStore::commit_foreground`].

use std::collections::BTreeSet;
use std::fmt::Write as _;

use proto::event::{EventKind, Part, Source, TrajectoryTrigger};

use crate::capability::{ExecutionMode, ResourceAccess, StagedAction, StagedActionBuffer};
use crate::foreground::{ForegroundCompaction, ForegroundHistorySnapshot};
use crate::runtime::Envelope;
use crate::store::{
    ForegroundCommitFootprint, NewEvent, channel_input_idempotency_key, flatten_parts_preview,
};

const MAX_COMMIT_SUMMARY_BYTES: usize = 768;
const MAX_COMMIT_SUMMARY_ACTIONS: usize = 6;
const MAX_COMMIT_ACTION_ARGS_BYTES: usize = 120;
const EXCERPT_MARKER: &str = " ... ";

/// Result of append-only mid-flight revision coalescing on a [`SpeculativeTrajectory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedDelta {
    /// Staged actions removed from `B_u` before execution.
    pub pruned: Vec<StagedAction>,
    /// Newly appended tail context items (`<revocation_note>` when `pruned` is non-empty, followed
    /// by the newly coalesced `EventKind::User` items) ready to extend `ctx.items` append-only.
    pub appended_items: Vec<EventKind>,
}

/// One entry buffered inside a [`SpeculativeTrajectory`] delta (`δ_u`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrajectoryEntry {
    /// Tape-eligible event (`User`, `Assistant`, or `CapabilityResult`) held in memory until commit.
    Event {
        /// Optional external/bot source attribution carried by `User` inputs.
        source: Option<Source>,
        /// Structured event payload.
        kind: EventKind,
        /// `true` when this assistant/tool step was interrupted by preemption or turn cancellation.
        interrupted: bool,
        /// Optional Foreground idempotency key (e.g. `kernel:channel_input:<id>`).
        idempotency_key: Option<String>,
        /// Originating `Timeline::Channel` event ID whose pending recovery key is cleared on commit.
        channel_event_id: Option<u64>,
    },
    /// Ephemeral mid-flight revocation notice appended at the live context tail during
    /// append-only coalescing (`append_coalesced_arrival`). Stripped before durable commit.
    RevocationNote {
        /// Agent-Native `<revocation_note>...</revocation_note>` text.
        text: String,
    },
}

/// Normalized durable commit payload distilled from a [`SpeculativeTrajectory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitBatch {
    /// Tape events ready for [`crate::store::EventStore::commit_foreground`].
    pub events: Vec<NewEvent>,
    /// Channel input `Event::id`s consumed by this trajectory.
    pub channel_event_ids: Vec<u64>,
    /// Bounded semantic and resource footprint persisted in `foreground_commits`.
    pub footprint: ForegroundCommitFootprint,
}

/// Pure in-memory state machine for one isolated Foreground trajectory (`u = (X_u, v_u, δ_u, B_u, r_u)`).
#[derive(Debug, Clone)]
pub struct SpeculativeTrajectory {
    turn_id: u64,
    snapshot: ForegroundHistorySnapshot,
    leased: bool,
    retry_count: u32,
    entries: Vec<TrajectoryEntry>,
    staged: StagedActionBuffer,
    pruned_call_ids: BTreeSet<String>,
    executed_reads: BTreeSet<String>,
    executed_writes: BTreeSet<String>,
}

impl SpeculativeTrajectory {
    /// Creates a new trajectory pinned to `snapshot` and seeded with `initial_envelopes`.
    #[must_use]
    pub fn new(
        turn_id: u64,
        snapshot: ForegroundHistorySnapshot,
        leased: bool,
        initial_envelopes: Vec<Envelope>,
    ) -> Self {
        let mut traj = Self {
            turn_id,
            snapshot,
            leased,
            retry_count: 0,
            entries: Vec::with_capacity(initial_envelopes.len()),
            staged: StagedActionBuffer::default(),
            pruned_call_ids: BTreeSet::new(),
            executed_reads: BTreeSet::new(),
            executed_writes: BTreeSet::new(),
        };
        traj.push_envelopes(initial_envelopes);
        traj
    }

    /// Returns this trajectory's stable turn identifier.
    #[inline]
    #[must_use]
    pub const fn turn_id(&self) -> u64 {
        self.turn_id
    }

    /// Borrows the pinned committed history snapshot (`v_u`, `head_event_id`, `Zone 1` summary).
    #[inline]
    #[must_use]
    pub const fn snapshot(&self) -> &ForegroundHistorySnapshot {
        &self.snapshot
    }

    /// Returns `true` when this trajectory currently holds the exclusive Foreground execution lease.
    #[inline]
    #[must_use]
    pub const fn is_leased(&self) -> bool {
        self.leased
    }

    /// Promotes this trajectory into leased direct execution mode (`ExecutionMode::Direct`).
    pub fn mark_leased(&mut self) {
        self.leased = true;
    }

    /// Returns how many times this trajectory has rebased onto a newer snapshot (`r_u`).
    #[inline]
    #[must_use]
    pub const fn retry_count(&self) -> u32 {
        self.retry_count
    }

    /// Updates the snapshot's `Zone 1` compaction state after Stage-1 mid-turn emergency compaction.
    pub fn update_compaction(&mut self, compaction: ForegroundCompaction) {
        self.snapshot.compaction = Some(compaction);
    }

    /// Returns [`ExecutionMode::Direct`] when leased, or [`ExecutionMode::Speculative`] otherwise.
    #[inline]
    #[must_use]
    pub const fn execution_mode(&self) -> ExecutionMode {
        if self.leased {
            ExecutionMode::Direct
        } else {
            ExecutionMode::Speculative
        }
    }

    /// Borrows all buffered trajectory entries in chronological order.
    #[inline]
    #[must_use]
    pub fn entries(&self) -> &[TrajectoryEntry] {
        &self.entries
    }

    /// Borrows all currently staged `Deferrable` actions in strict FIFO order.
    #[inline]
    #[must_use]
    pub fn staged_actions(&self) -> &[StagedAction] {
        self.staged.actions()
    }

    /// Drains all staged `Deferrable` actions in strict FIFO order for lease-guarded execution.
    pub fn take_staged_actions(&mut self) -> Vec<StagedAction> {
        self.staged.take_all()
    }

    /// Discards any remaining un-flushed staged actions without executing them, recording their
    /// `call_id`s so [`Self::normalize_for_commit`] rewrites their placeholders to
    /// `[cancelled before commit]`.
    pub fn discard_staged_actions(&mut self) -> Vec<StagedAction> {
        let discarded = self.staged.take_all();
        for action in &discarded {
            self.pruned_call_ids.insert(action.call_id.clone());
        }
        discarded
    }

    /// Computes the live deduplicated sorted set of scoped read resources (`R^res`),
    /// merging already-executed calls with still-pending actions in `B_u`.
    #[must_use]
    pub fn read_resources(&self) -> BTreeSet<String> {
        let mut reads = self.executed_reads.clone();
        for action in self.staged.actions() {
            reads.extend(action.access.reads.iter().cloned());
        }
        reads
    }

    /// Computes the live deduplicated sorted set of scoped write resources (`W^res`),
    /// merging already-executed calls with still-pending actions in `B_u` (so pruned actions
    /// immediately drop out of the write set).
    #[must_use]
    pub fn write_resources(&self) -> BTreeSet<String> {
        let mut writes = self.executed_writes.clone();
        for action in self.staged.actions() {
            writes.extend(action.access.writes.iter().cloned());
        }
        writes
    }

    /// Returns all channel input `Event::id`s currently attached to this trajectory.
    #[must_use]
    pub fn channel_event_ids(&self) -> Vec<u64> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                TrajectoryEntry::Event {
                    channel_event_id: Some(id),
                    ..
                } => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// Appends one `Assistant`, `CapabilityResult`, or synthetic `User` step event into `δ_u`.
    pub fn record_event(&mut self, source: Option<Source>, kind: EventKind, interrupted: bool) {
        self.entries.push(TrajectoryEntry::Event {
            source,
            kind,
            interrupted,
            idempotency_key: None,
            channel_event_id: None,
        });
    }

    /// Appends newly drained [`Envelope`]s as `EventKind::User` entries and returns their projected
    /// [`EventKind`] payloads ready to append onto `ctx.items`.
    pub fn record_envelopes(&mut self, envelopes: Vec<Envelope>) -> Vec<EventKind> {
        let start = self.entries.len();
        self.push_envelopes(envelopes);
        self.entries[start..]
            .iter()
            .filter_map(|entry| match entry {
                TrajectoryEntry::Event { kind, .. } => Some(kind.clone()),
                TrajectoryEntry::RevocationNote { .. } => None,
            })
            .collect()
    }

    /// Merges one executed call's resolved scoped resource footprint into `R^res` and `W^res`.
    pub fn record_access(&mut self, access: &ResourceAccess) {
        for res in &access.reads {
            self.executed_reads.insert(res.clone());
        }
        for res in &access.writes {
            self.executed_writes.insert(res.clone());
        }
    }

    /// Buffers a `Deferrable` action into private `B_u` (its footprint contributes to
    /// [`Self::read_resources`] / [`Self::write_resources`] while staged, drops automatically if
    /// pruned, and enters the executed footprint via [`Self::record_access`] on flush).
    pub fn stage_action(&mut self, action: StagedAction) {
        self.staged.push(action);
    }

    /// Append-only mid-flight revision coalescing: prunes `revoked_call_ids` from `B_u`, appends
    /// an Agent-Native `<revocation_note>` (when any staged actions were pruned) and the newly
    /// arrived `User` envelopes strictly at the tail of `entries` without mutating any prior entry
    /// so the model's KV-cache prefix stays byte-identical.
    pub fn append_coalesced_arrival(
        &mut self,
        revoked_call_ids: &BTreeSet<String>,
        new_envelopes: Vec<Envelope>,
    ) -> CoalescedDelta {
        let start = self.entries.len();
        let pruned = self.staged.prune_calls(revoked_call_ids);
        if !pruned.is_empty() {
            let mut note = String::from(
                "<revocation_note>\nThe following pending queued actions were cancelled before execution due to new input and will not run unless you call them again:\n",
            );
            for action in &pruned {
                self.pruned_call_ids.insert(action.call_id.clone());
                let _ = writeln!(note, "- {} (call_id={})", action.name, action.call_id);
            }
            note.push_str("</revocation_note>");
            self.entries
                .push(TrajectoryEntry::RevocationNote { text: note });
        }
        self.push_envelopes(new_envelopes);
        let appended_items = self.entries[start..]
            .iter()
            .map(project_trajectory_entry)
            .collect();
        CoalescedDelta {
            pruned,
            appended_items,
        }
    }

    /// Projects the newest up to `max_count` executed (non-staged, non-pruned) capability calls
    /// recorded in this trajectory for compact commit and arbiter footprints.
    #[must_use]
    pub(crate) fn executed_action_summaries(
        &self,
        max_count: usize,
        max_args_bytes: usize,
    ) -> Vec<String> {
        if max_count == 0 {
            return Vec::new();
        }
        let staged_ids: BTreeSet<&str> = self
            .staged
            .actions()
            .iter()
            .map(|action| action.call_id.as_str())
            .collect();
        let mut actions = Vec::new();
        for entry in &self.entries {
            let TrajectoryEntry::Event {
                kind: EventKind::Assistant(turn),
                ..
            } = entry
            else {
                continue;
            };
            for call in &turn.calls {
                if staged_ids.contains(call.call_id.as_str())
                    || self.pruned_call_ids.contains(&call.call_id)
                {
                    continue;
                }
                actions.push(format_action_summary(
                    &call.name,
                    &call.args,
                    max_args_bytes,
                ));
            }
        }
        let start = actions.len().saturating_sub(max_count);
        actions.split_off(start)
    }

    /// Replaces the temporary `"status": "staged"` result recorded for `call_id` with its true
    /// post-flush execution output so committed history contains authoritative receipts.
    pub fn record_flushed_result(
        &mut self,
        call_id: &str,
        parts: Vec<Part>,
        is_error: bool,
    ) -> bool {
        for entry in self.entries.iter_mut().rev() {
            if let TrajectoryEntry::Event {
                kind:
                    EventKind::CapabilityResult {
                        call_id: existing_id,
                        parts: existing_parts,
                        is_error: existing_err,
                    },
                ..
            } = entry
                && existing_id == call_id
            {
                *existing_parts = parts;
                *existing_err = is_error;
                return true;
            }
        }
        false
    }

    /// Projects all in-memory trajectory entries into `Zone 3B` [`EventKind`] items for `Context`.
    #[must_use]
    pub fn context_items(&self) -> Vec<EventKind> {
        self.entries.iter().map(project_trajectory_entry).collect()
    }

    /// Extracts all `EventKind::User` [`Part`]s buffered in this trajectory for `BeforeInfer` hooks.
    #[must_use]
    pub fn trigger_parts(&self) -> Vec<Part> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                TrajectoryEntry::Event {
                    kind: EventKind::User { parts },
                    ..
                } => Some(parts.iter().cloned()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// Distills durable commit events and a bounded [`ForegroundCommitFootprint`]:
    /// - strips ephemeral [`TrajectoryEntry::RevocationNote`] entries,
    /// - rewrites pruned or still-buffered un-flushed `CapabilityResult` entries to
    ///   `[cancelled before commit]` (preserving strict 1:1 `tool_use` ↔ `tool_result` pairing),
    /// - records only actually-executed reads/writes and summarizes user trigger + assistant
    ///   outcome within 512 UTF-8 bytes.
    #[must_use]
    pub fn normalize_for_commit(&self) -> CommitBatch {
        let mut events = Vec::with_capacity(self.entries.len());
        let mut channel_event_ids = Vec::new();
        let mut user_snippets = Vec::new();
        let mut assistant_snippet: Option<String> = None;
        let unflushed_call_ids: BTreeSet<&str> = self
            .staged
            .actions()
            .iter()
            .map(|a| a.call_id.as_str())
            .collect();

        for entry in &self.entries {
            let TrajectoryEntry::Event {
                source,
                kind,
                interrupted,
                idempotency_key,
                channel_event_id,
            } = entry
            else {
                continue;
            };

            let normalized_kind = match kind {
                EventKind::CapabilityResult { call_id, .. }
                    if self.pruned_call_ids.contains(call_id)
                        || unflushed_call_ids.contains(call_id.as_str()) =>
                {
                    EventKind::CapabilityResult {
                        call_id: call_id.clone(),
                        parts: vec![Part::text("[cancelled before commit]")],
                        is_error: true,
                    }
                }
                other => other.clone(),
            };

            match &normalized_kind {
                EventKind::User { parts } => {
                    let preview = crate::text::collapse_whitespace(&flatten_parts_preview(parts));
                    if !preview.is_empty() {
                        user_snippets.push(preview);
                    }
                }
                EventKind::Assistant(turn) => {
                    let preview =
                        crate::text::collapse_whitespace(&flatten_parts_preview(&turn.parts));
                    if !preview.is_empty() {
                        assistant_snippet = Some(preview);
                    }
                }
                EventKind::CapabilityResult { .. } => {}
            }

            if let Some(ch_id) = channel_event_id {
                channel_event_ids.push(*ch_id);
            }
            events.push(
                NewEvent::foreground(source.clone(), normalized_kind, *interrupted)
                    .with_idempotency_key(idempotency_key.clone()),
            );
        }

        let executed_actions = self
            .executed_action_summaries(MAX_COMMIT_SUMMARY_ACTIONS, MAX_COMMIT_ACTION_ARGS_BYTES);
        let summary = build_commit_summary(
            &user_snippets,
            &executed_actions,
            assistant_snippet.as_deref(),
        );
        let footprint = ForegroundCommitFootprint {
            reads: self.executed_reads.iter().cloned().collect(),
            writes: self.executed_writes.iter().cloned().collect(),
            summary,
        };
        CommitBatch {
            events,
            channel_event_ids,
            footprint,
        }
    }

    /// Resets this trajectory onto `new_snapshot` for rebase retry (`r_u <- r_u + 1`), discarding
    /// stale speculative deltas, staged actions, and resource footprints while re-seeding
    /// `all_envelopes`.
    pub fn reset_for_rebase(
        &mut self,
        new_snapshot: ForegroundHistorySnapshot,
        all_envelopes: Vec<Envelope>,
    ) {
        self.retry_count = self.retry_count.saturating_add(1);
        self.snapshot = new_snapshot;
        self.entries.clear();
        self.staged.clear();
        self.pruned_call_ids.clear();
        self.executed_reads.clear();
        self.executed_writes.clear();
        self.push_envelopes(all_envelopes);
    }

    fn push_envelopes(&mut self, envelopes: Vec<Envelope>) {
        for env in envelopes {
            let idempotency_key = env.channel_event_id.map(channel_input_idempotency_key);
            self.entries.push(TrajectoryEntry::Event {
                source: env.source,
                kind: EventKind::User { parts: env.parts },
                interrupted: false,
                idempotency_key,
                channel_event_id: env.channel_event_id,
            });
        }
    }
}

/// Maps a slice of incoming Foreground [`Envelope`]s onto [`TrajectoryTrigger`] wire descriptors.
#[must_use]
pub(crate) fn envelopes_to_triggers(envelopes: &[Envelope]) -> Vec<TrajectoryTrigger> {
    envelopes
        .iter()
        .map(|env| TrajectoryTrigger::new(env.source.clone(), env.channel_event_id))
        .collect()
}

pub(crate) fn format_action_summary(
    name: &str,
    args: &proto::Value,
    max_args_bytes: usize,
) -> String {
    let compact = crate::text::collapse_whitespace(&args.to_string());
    let preview = crate::text::excerpt_head_tail(&compact, max_args_bytes, EXCERPT_MARKER);
    format!("{name}({preview})")
}

fn project_trajectory_entry(entry: &TrajectoryEntry) -> EventKind {
    match entry {
        TrajectoryEntry::Event {
            kind, interrupted, ..
        } => match kind {
            EventKind::Assistant(turn) if *interrupted => {
                let mut patched = turn.clone();
                patched.parts.push(Part::text("[interrupted]"));
                EventKind::Assistant(patched)
            }
            other => other.clone(),
        },
        TrajectoryEntry::RevocationNote { text } => EventKind::User {
            parts: vec![Part::text(text.clone())],
        },
    }
}

fn build_commit_summary(
    user_snippets: &[String],
    executed_actions: &[String],
    assistant_snippet: Option<&str>,
) -> String {
    let mut raw = String::new();
    if !user_snippets.is_empty() {
        let joined_users = user_snippets.join(" | ");
        let _ = write!(
            raw,
            "input: {}",
            crate::text::excerpt_head_tail(&joined_users, 260, EXCERPT_MARKER)
        );
    }
    if !executed_actions.is_empty() {
        if !raw.is_empty() {
            raw.push_str(" | ");
        }
        let joined_actions = executed_actions.join(", ");
        let _ = write!(
            raw,
            "actions: {}",
            crate::text::excerpt_head_tail(&joined_actions, 220, EXCERPT_MARKER)
        );
    }
    if let Some(reply) = assistant_snippet {
        if !raw.is_empty() {
            raw.push_str(" => ");
        }
        let _ = write!(
            raw,
            "reply: {}",
            crate::text::excerpt_head_tail(reply, 260, EXCERPT_MARKER)
        );
    }
    crate::text::excerpt_head_tail(&raw, MAX_COMMIT_SUMMARY_BYTES, EXCERPT_MARKER)
}
