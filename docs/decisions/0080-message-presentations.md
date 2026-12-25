# Carry presentations as message references

## Status

Accepted
Class: architecture

## Context and Problem Statement

An agent may prepare an interactive answer for a different agent to deliver. Channel and Bot histories outlive the producer. Peers running different application versions can share one history, and a Data connection can lack the Control Plane media APIs.

## Decision Drivers

Keep routing explicit, bound the cost of a forward, preserve existing wire readers and let renderer authors evolve their own catalogs. A durable answer must remain useful after compaction, reconnect or removal of an extension.

## Considered Options

1. Put a full renderer tree in every message.
2. Interpret ordinary file attachments by MIME type.
3. Pair text with an explicit, versioned presentation reference to an immutable document.

## Decision Outcome

Pair a text answer with an immutable presentation reference. Store the document in the existing blob store. The renderer owns the document's content. The kernel understands its bounded dependency list and pins the resources of durable messages. A client's supported formats affect only delivery. The same message can be read as plain text without changing shared history.

## Pros and Cons of the Options

Inline trees avoid a download but multiply size across contexts, forwards and history pages. MIME inference would let an ordinary attachment change how a message is interpreted. Explicit references cost a resource read and require lifetime management, but reuse content-addressed storage and the authorization boundary for binary assets.

## Links

- [Message contract](../specs/0055-message-presentations.md)
- [Channel isolation](0010-remote-oracle-readonly-observe-and-channel-isolation.md)
- [Blob access](0026-client-ready-core-surface-and-stateless-blob-tickets.md)
- [Foreground execution](0030-concurrent-foreground-trajectory-execution.md)
