# Roamie session runtime

Artifact-Version: 1
Status: Implemented

## Intent

Run the [mobile session](0043-roamie-session-reliability.md) against the client SDK with durable delivery and an explicit host lifecycle. Keep private credentials and blocking database work off the presentation thread.

## Contract

- Redeem a single-use ticket through the SDK. Persist only the verified profile and routing information in SQLite. Protect the bearer in the native vault. Do not expose an incomplete enrollment. Preserve existing pairings and queued sends across a forward migration.
- Activate one pairing at a time. Pin the machine, restrict Data synchronization and delivery to the paired channel and enforce the granted planes. Keep [read-only Control views](0048-roamie-conversation-media.md) separate. Reject stale commands and asynchronous results after switch, suspension or reconnect. Stop automatic retries on authentication and identity failures.
- Make a requested Sync page durable before publishing its cursor. Catch up before sending and bound live history. Resolve staged uploads with limited parallelism. Serialize channel requests, preserve the original key on ambiguous delivery and bound waits for an acknowledgment or page.
- Keep offline enqueue available with a valid local credential. Isolate ordinary Signal and Control failures from Data availability. Shared authentication failures follow the [recovery contract](0047-roamie-runtime-recovery.md). Use explicit turn IDs for cancellation. Keep optional Bot, model, extension and context reads scoped and free of raw diagnostics.
- Suspend network work in background or offline. Restore under a fresh generation on return. Scope native voice effects and callbacks. Expire unanswered hands-free waits. Support memory pressure, retryable cleanup, idle storage maintenance and explicit shutdown.

## Plan

Use [ADR 0056](../decisions/0056-roamie-session-runtime.md) for the worker and [ADR 0062](../decisions/0062-roamie-native-bindings.md) for Swift and Kotlin callers. Keep the existing shared protocol and SDK. The native audio engine, mobile presentation, push broker and device notification delivery have separate owners.

## Verification

Exercise loopback SDK connections, durable restart and catch-up, identity and plane checks, failed registration, attachment delivery, stale work, voice interruption and competing storage writers. Run both Rust workspaces and the shared gates.

## Evidence

- [Pairing and session tests](../../apps/roamie/core/tests/integration/pairing_and_session.rs) exercise ticket redemption, machine mismatch, interruption, switching and offline restart.
- [Recovery](../../apps/roamie/core/tests/integration/runtime/recovery.rs) and [resilience](../../apps/roamie/core/tests/integration/runtime/resilience.rs) cover schema v3, interrupted enrollment, competing writers, stale callbacks, route changes, revocation and initial unlock.
- [Delivery](../../apps/roamie/core/tests/integration/runtime/delivery.rs) covers missing receipts, refusal, Signal readiness, Control queries and multi-batch attachments through a real gateway.
- [Audio](../../apps/roamie/core/tests/integration/runtime/voice.rs) and [Foreground tests](../../apps/roamie/core/tests/integration/bots_and_voice.rs) exercise one-shot playback, timeout and targeted cancellation. The audio sink and vault are test doubles. Platform acceptance belongs to the [native host](../../apps/roamie/README.md#local-verification).
- [Bridge lifecycle tests](../../apps/roamie/ffi/tests/integration/sessions.rs) cover concurrent observers, shutdown, rejected audio dispatch and offline restart. [Generated hosts](../../apps/roamie/ffi/tests/integration/native.rs) exercise pairing, unlock, offline delivery and interruption through Swift and Kotlin with test callbacks. Swift exercises Bot exit and Kotlin exercises renderer metadata and cancellation during a foreign write. [Host process tests](../../apps/roamie/ffi/tests/integration/native/process.rs) verify timeout cleanup on Unix.
