# 0057 — Recovery ownership in Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

A competing writer can invalidate the only working copy while the vault is locked. Concurrent attachment requests can fail in reverse queue order. Each plane also uses the same credential, so a lost identity affects work beyond the request that detected it.

## Decision Drivers

- Preserve user intent across local interruptions and invalidate old native callbacks.
- Stop using a rejected identity without interrupting chat for a denied optional operation.
- Allow independent uploads to progress while preserving the order of messages.

## Considered Options

1. Let the host remember failed requests and replay them after each interruption.
2. Reconnect the entire session on every failure.
3. Keep selection in the worker, authentication in the current generation and upload retries with each attachment.

## Decision Outcome

Choose option 3. The worker can retain a pairing while it has no usable session. It can wait for unlock or schedule a retry under the configured reconnect policy. Switching or clearing selection retires that work. Only a current generation can report a terminal authentication failure. Each attachment owns its own attempts and retry deadline. The channel scheduler still owns send order.

## Pros and Cons of the Options

- Host replay uses less worker state but duplicates lifecycle rules across hosts and can revive a retired pairing.
- Whole-session retry has one timer but disrupts unrelated requests and couples an earlier message to later upload failures.
- Scoped recovery keeps one source of scheduling decisions per operation. It costs one entry per running or failed part and requires an explicit way to cancel activation before a handle exists.

## Links

- [Session ownership](0056-roamie-session-runtime.md) and [local storage](0054-roamie-local-storage.md).
- [Recovery contract](../specs/0047-roamie-runtime-recovery.md).
