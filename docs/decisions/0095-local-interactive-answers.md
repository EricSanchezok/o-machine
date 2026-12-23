# Render complete interactive answers locally

## Status

Accepted
Class: architecture

## Context and Problem Statement

An agent can hand a reusable answer to another agent or a person. The answer may require a computation the application did not anticipate. Its producer and the network may disappear before a reader interacts.

## Decision Drivers

Preserve explicit delivery and immutable history, keep untrusted logic away from application privileges, avoid per-interaction inference and let phone and desktop share behavior while retaining native controls.

## Considered Options

1. Render an arbitrary HTML page per message.
2. Maintain a catalog of prebuilt screens and a second expression engine per platform.
3. Deliver a complete versioned document, render known components and optionally evaluate isolated local JavaScript.

## Decision Outcome

Use option 3. Keep the existing presentation envelope and asset ownership in the message layer. The UI extension owns the versioned vocabulary, compiler and optional client library. Clients own session identity, editable local choices and presentation. The interpreter produces data only. Host-owned affordances mediate drafts and authorized service updates. A completed document is the unit of delivery. No incremental program or server-side UI session is required.

## Pros and Cons of the Options

A browser surface is flexible but adds a separate navigation, memory, input and privilege boundary per answer. A closed screen catalog makes novel computation a release dependency. Shared computation and native rendering require maintaining a small cross-platform vocabulary and interpreter limits, and users wait for a complete answer before interaction. They permit reuse after producer removal and leave text-only channels operational.

## Links

- [Interactive answers](../specs/0061-interactive-answers.md)
- [Message presentations](0080-message-presentations.md)
- [Conversation attachments](0091-conversation-attachment-library.md)
- [OpenAI's account of native components and isolated behavior](https://openai.com/index/how-we-built-intelligent-ui/)
- [QuickJS runtime limits](https://bellard.org/quickjs/quickjs.html)
