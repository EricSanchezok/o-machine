# Roamie Bot management and execution

Artifact-Version: 1
Status: Implemented

## Intent

Let a mobile user find a specialist Bot, follow its work, intervene and recover the execution record after a disconnect. Preserve the [mobile session](0046-roamie-runtime.md) and [recovery](0047-roamie-runtime-recovery.md) boundaries.

## Contract

- Keep roster activity and each Bot's history separate from the paired conversation, delivery progress and speech. Require Control access and the current session.
- Show ordered history, visible multimodal messages, interrupted work and chronological process blocks. Combine repeated observations of the same step. Keep raw reasoning, tool payloads, private configuration and credentials out of mobile projections.
- Follow the focused Bot with coalesced live updates. Distinguish transient previews from committed events. Recover from missed events and reconnects using authoritative history. Switching focus or session invalidates prior work.
- Allow the user to direct a Bot, supplement work in progress and stop execution. Accept direct media without channel outbox identifiers. Follow the [media limits and cancellation guarantees](0048-roamie-conversation-media.md). Distinguish command receipts from execution results and preserve retry identity for a submitted instruction.

## Plan

Use [ADR 0059](../decisions/0059-roamie-bot-threads.md) to extend the [Roamie](../../apps/roamie/README.md#bot-management-and-execution) domain and runtime through the existing Control and Signal clients. Keep native presentation, shared crates, wire contracts and server behavior unchanged.

## Verification

Exercise pagination, incomplete process blocks, live and committed overlap, redaction, scoped subscriptions, recovery, permissions and command delivery. Run both Rust workspaces and shared gates.

## Evidence

- [Timeline tests](../../apps/roamie/core/tests/unit/bot_timeline.rs) cover partial process blocks, immutable event replay, speculative states, stale turns, Unicode limits, paging and redaction.
- [Bot management](../../apps/roamie/core/tests/integration/runtime/bots.rs) exercises directory paging, focus changes, permissions, archival, real Bot execution with a scripted Oracle, multimodal input, urgent follow-up, stop, wake and retry.
- [Transfer limits](../../apps/roamie/core/tests/integration/runtime/capacity.rs) exercise Bot stop during saturation, direct upload admission and cancellation across focus changes.
- [Subscription recovery](../../apps/roamie/core/tests/integration/runtime/bot_recovery.rs) covers the initial read race, coalescing, ring overflow, lost final events, cache reuse, cleanup and authentication failures.
- [Native Bot handles](../../apps/roamie/ffi/tests/integration/bots.rs) exercise independent observers, immutable paging and stale commands across focus changes. They measure Signal subscriptions after explicit view exit with retained native handles and a suspended read.
