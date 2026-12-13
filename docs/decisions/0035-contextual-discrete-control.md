# Bind discrete choices to the effective assignment

## Status
Accepted
Class: architecture

## Context and Problem Statement
A controller cannot recover targets dropped by a Body before it receives the goal. Reusing the latest scene can also apply a fresh instruction to an obsolete menu.

## Decision Drivers
Keep a single motor owner, independent Body domains and a verifiable link from decision to effect.

## Considered Options
1. Rank a context-free menu in the extension.
2. Send the assignment to the Body before accepting a menu for it.

## Decision Outcome
Use option 2 for Bodies that explicitly set `supports_projection_context: true` in their handshake (decoupled from optional autonomous `default_activity`). The effective assignment travels on the control connection as `BodyProjectionContext` (`body.projection_context`). Perception echoes its revision in `BodyProjection` and supplies current decision axes, help topics, and optional `suppress_confidence_escalation`. Keep [control provenance](0034-body-control-revisions.md) independent of ordinary sensor changes. A declared pure read leaves the motor loop active.

## Pros and Cons of the Options
1. No extra message, but a lost instance or forbidden effect is invisible at selection time.
2. Requires a round trip on changes. The Body can issue grounded options and the controller can reject outdated frames. Independent questions amortize shared state, but require local compatibility checks.

## Links
- [Contextual discrete control](../specs/0034-discrete-body-context.md)
- [TypeSafe parallel questions](https://docs.typesafe.ai/patterns/fan-out)
- [Choice limits](https://docs.typesafe.ai/primitives/choice)
