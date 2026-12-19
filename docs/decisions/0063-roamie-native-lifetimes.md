# 0063 — Native cancellation and resource lifetime in Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

A native screen can disappear while the host retains an observer, waits for a media ticket or writes a range to disk. Swift and Kotlin control when they release handles. A synchronous file callback can outlive the user action that started it. The runtime releases a Bot stream with its last handle and lends each downloaded range only until the consumer returns.

## Decision Drivers

- Allow a screen to retire one opening even if its host stops polling a pending read.
- Keep renewal metadata available throughout a long wait without exposing a signed URL.
- Let cancellation reach a caller during a blocked write and bound the work that can survive cancellation.

## Considered Options

1. Rely on host object destruction and poll cancellation inside the transfer.
2. Copy ranges into a bounded writer queue and drain it on a dedicated worker.
3. Cancel the native wait separately and retain each resource until its last use.

## Decision Outcome

Choose option 3. Each Bot opening registers its independent cursors weakly. Leaving retires the command handle, cancels pending work and releases the cursors for that opening. Held timelines retain only the opening identity and their snapshot. The runtime remains the sole owner of the Signal connection.

A renderer serializes URL resolution. Each success publishes the expiration and a local revision together before releasing the cursor. A separate short lock protects that metadata and terminal cancellation. The runtime owns ticket freshness.

The native caller waits for either cancellation or completion of a separate download task. The task passes each range directly to the writer and holds a process-wide slot until it unwinds. A session change cannot multiply the number of blocked writers. A host keeps a provisional destination valid for any callback still in progress and publishes only after verified success.

## Pros and Cons of the Options

- Host destruction needs little bridge state. A retained observer can keep a connection open, and a blocked callback delays cancellation in its own task.
- A queue can overlap disk and network work. It retains extra ranges and needs a second completion protocol for writer failures, cancellation and final verification.
- Separate cancellation preserves sequential backpressure and reuses the runtime's ownership rules. It requires explicit view exit. A stalled writer can continue to occupy capacity after the caller returns.

## Links

- [Native bindings](0062-roamie-native-bindings.md), [request capacity](0060-roamie-runtime-capacity.md) and [Bot focus](0059-roamie-bot-threads.md).
- [Host responsibilities](../../apps/roamie/ffi/README.md), [Bot lifetime tests](../../apps/roamie/ffi/tests/integration/bots.rs) and [blocking callback tests](../../apps/roamie/ffi/tests/integration/media/cancellation.rs).
- [Tokio blocking sections and cancellation](https://docs.rs/tokio/1.54.2/tokio/task/fn.block_in_place.html).
