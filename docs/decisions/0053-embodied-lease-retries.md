# 0053 — Synchronize a Body when control changes

## Status

Accepted
Class: architecture

## Context and Problem Statement

A Bot can ask for its current binding more than once, including after a long turn. An adapter may treat any control command as the end of the previous activity. Replaying the release and the same directive can then leave the extension tracking an activity that the adapter has revoked.

## Decision Drivers

Preserve the single writer, command cancellation and the authority of the Body to reject stale work. Let a Bot recover its view of the session after losing a receipt.

## Considered Options

1. Replay control and allow an adapter to accept the previous revision.
2. Allocate another directive revision on each retry.
3. Return the current snapshot to the existing owner and synchronize control only for a new lease or a real control transition.

## Decision Outcome

Choose the third option. Resolve the online Body and check its owner under the session lock. Only acquisition initializes a lease, sends the initial control and context, wakes a default activity and announces attachment. A retry can repair the Bot label. Failure during initial synchronization may roll back only the matching owner and lease epoch. Transport reconnection and operator safety changes retain their own synchronization.

## Pros and Cons of the Options

- Accepting a revoked revision risks reviving work after a stop.
- Creating a new directive could reset progress, interrupt tools or spend the same resource twice.
- Returning a snapshot preserves the active execution and the control stream. An interrupted transport must still use the reconnect procedure.

## Links

- [Session contract](../specs/0037-agent-native-embodied-tool-surface.md)
- [Incident and regression](../postmortems/0003-embodied-owner-retry.md)
