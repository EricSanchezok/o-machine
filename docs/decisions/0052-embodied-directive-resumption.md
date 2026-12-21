# 0052 — Let a Body request a timely handoff after a physical tool settles

## Status

Accepted
Class: architecture

## Context and Problem Statement

The Brain may issue several physical tools in a single turn. Intervening between those calls can invalidate the next operation. Equally, reserving the entire turn can keep a delegated controller idle after a short operation while the Brain reads results and the environment changes.

## Decision Drivers

Keep exclusive control of actuators. Let the Body identify urgency and safe boundaries. Preserve existing clients, directive ownership and operator locks.

## Considered Options

1. Resume on every tool return or shorten the turn timeout.
2. Infer urgency in the host from a model option, topic or tool name.
3. Accept a short-lived request on an actionable projection for the same directive.

## Decision Outcome

Choose the third option. The reservation in [0042](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md) remains the default. The Body can request an early release on a new push after the last physical call. The host verifies that the evidence is current, uses the usual release path and offers the latest frame to the controller. It keeps no pending request. Every subsequent physical call still cancels the outstanding decision and takes exclusive control.

## Pros and Cons of the Options

- A timer is simple but can both split a transaction and miss a short response opportunity.
- Inferring urgency saves a field but conflates switching actions with ownership of the actuators.
- An explicit request preserves both authorities. It needs a Body that can detect when it has finished using the controls. The receiver rejects stale or future samples, so clock skew can delay an intervention.

## Links

- [Handoff contract](../specs/0042-embodied-directive-resumption.md)
- [Delegated activity paused during inspection](../postmortems/0002-reserved-turn-blocked-intervention.md)
