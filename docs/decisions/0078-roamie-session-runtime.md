# 0078 — Session ownership and durable synchronization in Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

The mobile host can suspend during an upload, after a send or between receipt and commit of a history page. An extension can change the same durable queue while the app sleeps. A transport cursor alone cannot establish what survived.

## Decision Drivers

- Preserve the [local transaction boundary](0075-roamie-local-storage.md) and [voice attribution rules](0074-roamie-reply-attribution.md).
- Keep sockets responsive while the native vault or SQLite blocks.
- Fence tasks from earlier connections and keep slow subscribers off the delivery path.

## Considered Options

1. Let native screens own SDK connections and dispatch independent callbacks.
2. Feed SDK automatic reconnect and replay into the stored session.
3. Serialize session ownership on a dedicated worker and use direct SDK connections per generation.

## Decision Outcome

Choose option 3. Run network tasks on the caller's Tokio runtime. One worker owns the blocking store and serializes transitions. Issue one channel request at a time. Catch up from committed progress before sending, including after a lost acknowledgment. Bound upload concurrency separately. Replace the transport and its tasks as a unit. Publish small scoped revisions and allow explicit snapshot reads.

## Pros and Cons of the Options

- Screen ownership reduces adapter code but makes task lifetime depend on view lifetime and duplicates recovery across platforms.
- SDK automatic replay simplifies reconnection but advances from observed events and can race a failed page commit. A queued frame could cross generations.
- A dedicated owner makes commit order and cancellation explicit. It uses a worker thread and trades some throughput for unambiguous channel errors. Concurrent uploads still use independent SDK requests.

## Links

- [Mobile domain](0073-roamie-domain-boundary.md), [cache lifetime](0077-roamie-disposable-media.md) and [runtime contract](../specs/0046-roamie-runtime.md).
- [SDK Data Plane clients](../../crates/gateway/src/client/data.rs) and [reconnect policy](../../crates/gateway/src/client/mod.rs).
