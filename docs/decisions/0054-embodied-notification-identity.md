# 0054 — Identify each admitted notification across extension restarts

## Status

Accepted
Class: architecture

## Context and Problem Statement

A Bot timeline remembers delivery keys across process changes. Session revisions and an extension's counters restart. After a replacement, a new report can match the key of an earlier alert. Concatenating external identifiers also allows a valid event to exceed the host inbox limit.

## Decision Drivers

Respect the producer's replay semantics, keep delivery independent of wall time and host restarts, preserve existing retries and leave all admission and control checks in their owning layer.

## Considered Options

1. Persist and coordinate sequence allocation across extension lifetimes.
2. Use timestamps and event text to identify repeated reports.
3. Allocate an opaque identity at admission for new notices and use a stable source identity for replayable deliveries.

## Decision Outcome

Choose option 3. Each admitted escalation and operator stop gets a fresh, fixed-size random delivery key. The host can deduplicate a retry of that delivery. Cooldown and the actuator's response still precede inbox delivery. The Body, event code, reason and revision retain their domain roles.

A dialogue batch carries its own stable identity. Keep the established Body, lease and batch key for previously accepted sizes. Use a fixed-size digest of the complete identity if the original key would exceed the inbox limit. Keep the same key across the worker's retries. A stored interruption continues to use its persisted identity until delivery.

## Pros and Cons of the Options

A persistent allocator would require atomic storage and recovery on the alert path. Clock resolution and recurring sensor text cannot establish identity. A random identifier has negligible collision risk and requires no shared counter. Distinct admitted events can describe identical conditions. Telemetry consumers should use structured signals for event metadata.

## Links

- [Embodied coordination](../specs/0025-embodied-extension.md)
- [Incident and regression coverage](../postmortems/0004-embodied-notice-loss.md)
