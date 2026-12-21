# 0059 — Focused Bot execution in Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

A specialist Bot has its own event history. The roster can change while a user is reading an older step, and a token stream can drop frames or end before the final event reaches the viewer. Bot events carry no turn ID. A Bot command may be accepted before the Bot persists its input. A mobile user can switch between specialists during any of these operations.

## Decision Drivers

- Preserve [timeline isolation](0010-remote-oracle-readonly-observe-and-channel-isolation.md) and the [session lifetime](0078-roamie-session-runtime.md).
- Keep background traffic, retained history and exposure of tool content small.
- Preserve the intended target when the user switches views or retries after a lost response.

## Considered Options

1. Subscribe to every Bot and maintain a persistent local mirror.
2. Read the full focused timeline on a timer and issue commands against the current selection.
3. Keep roster observation separate, give one Bot a cancellable subscription and recover its committed window from Control.

## Decision Outcome

Choose option 3. Each opening owns a distinct cancellation token and a socket scoped to one Bot. The subscription starts before hydration. The session keeps recent committed projections in memory. Signal lag and missing final events trigger fresh reads. Closed turn numbers stay valid across a refresh on the same socket. A new socket starts with a fresh sequence because the server process can restart.

Committed event IDs order the transcript. Capability call IDs join steps privately within a process block. Transient frames supply a bounded preview. Bot commands bind to the focused handle, and a prepared instruction retains its original channel, target, payload and retry key. Only explicit user actions issue mutations.

## Pros and Cons of the Options

- A mirror supports offline access after restart but retains private cross-device history and needs independent recovery cursors, eviction and authorization rules for every Bot.
- Polling reduces socket ownership code but repeatedly downloads unchanged records and can miss an entire execution between reads. Resolving a command against the current selection can redirect delayed input.
- A focused subscription bounds work and makes stale responses disposable. Switching incurs a fresh handshake. Recovering after process exit requires network access. The gateway accepts a Bot ID for stop, so the server determines which work is active when it receives the command.

## Links

- [Mobile Bot contract](../specs/0049-roamie-bot-threads.md) and [host integration](../../apps/roamie/README.md#bot-management-and-execution).
- [SDK commands](../../crates/gateway/src/client/api/bots.rs), [Signal filters](../../crates/proto/src/signal.rs) and [Bot execution](../../crates/kernel/src/bot/pool.rs).
- [Desktop timeline projection](../../apps/homie/core/src/runtime/bot/thread.rs) and [desktop subscription](../../apps/homie/core/src/runtime/bot/stream.rs) provide the reference for process ordering and stream coalescing. The [mobile projection](../../apps/roamie/core/src/domain/bot/mod.rs) retains only the fields needed by the host.
