# 0073 — Independent mobile contracts and pure state transitions for Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

Roamie and Homie talk to the same cloud Foreground from independent channels. A mobile process can disappear between a send and its acknowledgment. A native voice operation can finish after a switch of machine. A listener can reconnect after missing changes. Each platform needs the same interpretation of those cases.

## Decision Drivers

- Preserve the cloud event history and the existing client protocol.
- Keep mobile lifecycle, pending input and local playback decisions testable without a host.
- Preserve precise recovery information across process and language boundaries.

## Considered Options

1. Give Roamie its own Rust contracts and pure transitions over the shared protocol.
2. Extract a client runtime from Homie and let each host customize it.
3. Maintain independent state machines in native hosts or the presentation layer.

## Decision Outcome

Roamie owns its mobile model. `contract` defines values visible to callers. Private domain modules implement deterministic transitions on bounded, scoped state. The platform supplies observations and performs requested effects. Storage and runtime own persistence and I/O. The shared SDK and protocol retain ownership of transport and cloud vocabulary.

Channel history, delivery acknowledgment, trajectory state and voice playback remain independent. A live assistant event can prompt speech only with evidence tying it to the active voice request. Missing attribution leaves manual playback available.

## Pros and Cons of the Options

- Independent Rust ownership keeps native hosts thin and isolates desktop assumptions. Both clients must test their interpretation of shared protocol changes.
- A shared desktop runtime would reduce duplicate projections but couples mobile recovery and audio interruption to desktop lifecycle and storage choices.
- Per-host state machines allow platform-specific iteration but require duplicate recovery tests and risk divergent behavior after a restart.

## Links

- [Per-device channels](0010-remote-oracle-readonly-observe-and-channel-isolation.md)
- [Concurrent Foreground trajectories](0030-concurrent-foreground-trajectory-execution.md)
- [Homie desktop architecture](0040-homie-desktop-companion-architecture.md)
- [Roamie domain contract](../specs/0053-roamie-domain-contracts.md)
