# 0060 — Request capacity and upload ownership in Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

A renderer can hold a range request across many HTTP exchanges. A burst of directory reads can consume the remaining requests just as the user tries to stop work. Channel drafts and direct Bot uploads also compete for device memory. A file read or HTTP body slice can survive cancellation of its caller.

## Decision Drivers

- Preserve a path for targeted cancellation during sustained media and query traffic.
- Bound the simultaneous input bodies across all upload sources on the same runtime.
- Keep the order of staged sends and allow earlier retries to proceed when they fit.

## Considered Options

1. Increase the capacity of a shared request pool.
2. Assign independent request and byte limits to each screen or feature.
3. Reserve connection capacity by operation and account for upload bodies across the runtime.

## Decision Outcome

Choose option 3. The transport separates cancellation, interactive requests and downloads. Every class uses the same permission, identity and session checks. The worker admits direct and staged uploads against one count and byte budget. A slot stays charged until the attempt and its last body owner release it. Returning capacity wakes the worker even when the caller was cancelled.

A deferred staged part holds its place in draft order. Only earlier parts compete for the remaining space. Direct commands can fail at admission and the host decides whether to try again.

## Pros and Cons of the Options

- A larger pool is simple but leaves cancellation vulnerable to the same saturation at a higher threshold.
- Independent feature limits isolate local traffic but multiply the possible memory cost as new screens arrive and old tasks unwind.
- Shared upload accounting constrains the combined cost and permits deferred file reads. Reserved capacity can sit unused. An unusually slow reader can delay the next upload after its screen closes.

## Links

- [Session ownership](0078-roamie-session-runtime.md), [recovery](0079-roamie-recovery-ownership.md) and [media lifetime](0058-roamie-conversation-and-media.md).
- [Media contract](../specs/0048-roamie-conversation-media.md) and [Bot contract](../specs/0049-roamie-bot-threads.md).
- [Request limits](../../apps/roamie/core/src/runtime/control.rs) and [body ownership](../../apps/roamie/core/src/runtime/upload_budget.rs).
