# A settled action blocked a time-sensitive intervention

Artifact-Version: 1

## Executive summary

A short tool returned successfully. The host preserved exclusive access for the remaining turn, including read-only inspection. A simulated companion died before the controller could act. Earlier tests verified uninterrupted transactions and eventual resumption. They lacked a check for a new, actionable hazard during that interval.

## Summary

In an isolated cooperative exercise, the controller went 26.922 seconds between dispatched decisions while the same assignment remained active. The nearby actor was hit repeatedly. Help arrived after the encounter ended.

## Timeline

- The Brain took control, completed a physical action and kept inspecting the environment.
- The Body saw a new hazard. The controller had no opportunity to respond during the turn reservation.
- The reservation expired. The controller approached the actor and supplied an item.

## Root cause

The extension distinguished a physical call from a turn reservation but accepted no signal that the Body could safely hand control back earlier. The hazard reached the Brain during the turn. It could not release the reservation through observation alone.

## Guardrails

- [Handoff coverage](../../extensions/embodied/tests/integration/handoff.rs) holds an actuator and subsequent inference separately. It verifies continued exclusion during actuation, rejection of stale and inapplicable requests, resumption on the newest eligible observation and later halt.
- [Ownership decision](../decisions/0052-embodied-directive-resumption.md) keeps the default reservation for multi-step work.
