# 0058 — Conversation views and media lifetime in Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

Mobile screens need quoted messages outside the current history window, concurrent activity and occasional access to another device's channel. A single photo may outlive the process while its upload progress and download ticket expire within seconds. Treating every visible item as a durable channel event would let a view change delivery or speech.

## Decision Drivers

- Keep [per-device channel isolation](0010-remote-oracle-readonly-observe-and-channel-isolation.md) and [reply attribution](0074-roamie-reply-attribution.md).
- Preserve the exact submitted payload across retries and avoid multiplying memory use by the number of attachments.
- Revoke access to asynchronous work with the [mobile session](0078-roamie-session-runtime.md).

## Considered Options

1. Have each native screen assemble conversation rows, transform files and renew its own tickets.
2. Materialize a combined mobile timeline and persist progress, other channels and ticket URLs alongside it.
3. Derive borrowed conversation rows from one paired snapshot, query other channels explicitly and separate durable media from attempt and renderer state.

## Decision Outcome

Choose option 3. The mobile domain joins paired events, unconfirmed rows, replies and active turns. Control reads of other channels have a distinct type and no path into Data synchronization. An explicit photo operation prepares bytes before the existing outbox transaction. The upload scheduler admits work by slot and body size. The active attempt owns progress and the renderer owns a renewable link. The client checks content identity before accepting an upload receipt or publishing a completed download.

## Pros and Cons of the Options

- Native ownership simplifies the Rust API but duplicates retry, attribution and privacy decisions across hosts.
- A combined timeline supports offline browsing of other devices at the cost of extra private copies and ambiguous ownership of cursors, events and ephemeral credentials.
- Derived views keep one source of truth for local delivery. Other devices require connectivity. The SDK streams an admitted body from memory, so a single large attachment can temporarily consume the full upload budget. A streaming consumer must stage output until verification completes.

## Links

- [Conversation and media contract](../specs/0048-roamie-conversation-media.md) and [disposable downloads](0077-roamie-disposable-media.md).
- SDK [timeline](../../crates/gateway/src/client/api/timeline.rs) and [blob](../../crates/gateway/src/client/api/blobs.rs) operations.
- [Mobile integration](../../apps/roamie/README.md#conversation-and-media).
