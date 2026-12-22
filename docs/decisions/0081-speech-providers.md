# 0081 — Independent speech directions inside one managed service

## Status

Accepted
Class: architecture

## Context and Problem Statement

A managed Speech instance shares one speaking voice across its clients. Dictation and playback can use different protocols, models, credentials and local services. Each has its own readiness. The phone needs a small set of safe choices and a reliable way to tell which operations can start.

## Decision Drivers

- Preserve the shared voice and local interruption model in [0065](0065-shared-speech.md).
- Keep credentials, destination policy and normalization on the machine.
- Keep recording and reading useful independently.
- Let operators select new voice IDs without rebuilding any client or service.

## Considered Options

1. Install an extension for each protocol and compose them in every client.
2. Apply one generic provider template to both directions.
3. Configure each direction on one instance and dispatch its requests through protocol-specific adapters.

## Decision Outcome

Choose option 3. Speech resolves both directions independently from one loaded configuration snapshot. The provider owns its HTTP protocol, voice suggestions and permitted controls. Clients select a service by interface, inspect its capabilities and edit bounded shared preferences. Only the operator provisions endpoints and credentials. A reading binds to a synthesis destination and settings while each part uses the live credential.

## Pros and Cons of the Options

1. Independent extensions isolate implementations but require every client to coordinate routing, authorization and revisions across two services.
2. One template is simple for similar services. Multipart uploads, signed downloads, response formats and optional controls require different validation and trust decisions.
3. A single instance shares configuration and reading lifetimes across clients. Supporting a new protocol requires an adapter and tests. A compatible deployment uses ordinary configuration.

## Links

- [Speech providers contract](../specs/0056-speech-providers.md)
- [Shared speech](0065-shared-speech.md)
- [Extension ecosystem](0028-extension-ecosystem-foundation.md)
