# Bind execution to the Body control revision

## Status
Accepted
Class: architecture

## Context and Problem Statement
A local override can start and finish during remote inference. The task can remain unchanged. A latest-frame queue can hide the entire interruption.

## Decision Drivers
Preserve independent control rates, local safety, explicit release and a single transport for both discrete and continuous adapters.

## Considered Options
1. Compare the task revision and expiry alone.
2. Require an exact match with the latest observation sequence.
3. Carry the Body control revision from observation to dispatch and admission.

## Decision Outcome
Choose option 3. Retain observation sequence for provenance and use command sequence for ordering. A local interruption invalidates authority immediately, including when the remote end has yet to hear about it. Apply holds and releases on the same ordered channel. Leave local motion and safe posture to the adapter.

## Pros and Cons of the Options
1. Cheap, but accepts decisions made before a local override.
2. Simple, but sensors faster than the model would starve useful work.
3. Requires coordinated SDK updates and explicit local invalidation. Ordinary sensor updates no longer conflict with independent decision timing.

## Links
- [Control contract](../specs/0033-embodied-control.md)
- [Embodiment boundary](0025-embodied-extension-architecture.md)
