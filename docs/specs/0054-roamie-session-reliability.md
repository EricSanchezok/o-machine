# Roamie session reliability

Artifact-Version: 1
Status: Implemented

## Intent

Complete the [mobile domain contract](0053-roamie-domain-contracts.md) for ordinary hands-free replies, delivery errors, history storage and independent readers on the existing client protocol. Keep all implementation in Roamie.

## Contract

- Play only a fresh, visible, uninterrupted text reply to the active request. An explicit reference takes precedence. For an unquoted answer require one unambiguous input, a successful released `send` receipt for this channel and a matching live assistant event. Never speak tool content, replay pages or cached history. Drop incomplete or ambiguous evidence on interruption, coalescence, failed completion and reconnect.
- Commands for the audio device and receipts for local submissions have distinct types. Only foreground interaction may start capture. Preserve deliberate push-to-talk finalization through a transient inactive phase. Continuing playback outside the foreground requires host permission and disables microphone reopening.
- Preserve priority with the immutable send intent. Distinguish first-attempt pre-acknowledgment refusal from ambiguous failures, prior delivery evidence and stale callbacks. Unkeyed errors cannot select a victim among concurrent sends. Never silently discard an uncertain send.
- Separate local discard, audio interruption and remote cancellation. Prepare explicitly targeted cancellation for known, channel-owned active trajectories with Control access. Never widen a request to all Foreground work or claim remote completion locally.
- Validate ordered sync pages before storage writes. Publish progress after a matching commit. Hydrate channel-scoped cached projections separately with an exclusive history boundary. Preserve the durable cursor on cache reads and failed writes. Storage owns schema versions and migration.
- Keep history and delivery indexes under one owner. Let readers compare scoped revisions and read independent projections without cloning the transcript for a voice or device change. Keep receipts, diagnostics and transient tracking free of private tool content.

## Plan

Concentrate state transitions and validation in the Rust domain. Reuse existing SDK frames and capability names. Leave transport scheduling, SQLite, audio devices, native bindings and UI with their adapters.

## Verification

Exercise the real loopback gateway and Foreground with deterministic Oracle outputs. Test reordering, ambiguous evidence, rejection, cancellation scope, interruption, history hydration, commit conflicts and revision isolation. Run both Rust workspaces and the shared gates.

## Evidence

- [Foreground voice delivery](../../apps/roamie/core/tests/integration/bots_and_voice.rs) verifies an ordinary unquoted answer with a real execution receipt. [Attribution tests](../../apps/roamie/core/tests/unit/reply_attribution.rs) cover ordering, speculative output, ambiguity and historical replay.
- [Gateway delivery](../../apps/roamie/core/tests/integration/chat_and_outbox.rs) and [delivery errors](../../apps/roamie/core/tests/unit/delivery_errors.rs) exercise rejection, acknowledgment loss, competing attempts and priority preservation.
- [Cached history](../../apps/roamie/core/tests/unit/cached_history.rs) covers rollback, stale publication, cursor ownership and backwards pagination.
- [Session projections](../../apps/roamie/core/tests/unit/session_projections.rs) and [trajectory tests](../../apps/roamie/core/tests/unit/chat_reducer.rs) cover read isolation, cancellation scope, bounded tracking and interruption policy.
