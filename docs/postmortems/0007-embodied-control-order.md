# Delayed control effects could overtake a Body handoff

Artifact-Version: 1

## Executive summary

A Body could regain autonomous control after reporting an emergency or before a physical tool had settled. The receiver let separate asynchronous paths decide who could act. The tests exercised each transition individually while the failure required two transitions to overlap.

## Summary

A simulated Body reproduced four inconsistent outcomes. A fresh perception overtook an emergency behind a delayed pause acknowledgement. A directive timer enabled default activity during a physical call. A delayed stop removed replacement work. Removing a controller during a reserved turn exposed an active state without a controller. The reproductions used loopback transports and a simulated actuator.

## Timeline

A tool acquired physical control. While the tool or its turn still held control, another event changed the assignment, controller or safety state. A timer, a later frame or the original acknowledgement completed against that changed state.

## Root cause

The fast perception path could run before the per-Body worker applied a queued hold. The timer and release paths inferred eligibility from previous state, and cleanup keyed work only by Body. Existing tests let the acknowledgement finish before sending the next transition.

## Guardrails

[Control ordering tests](../../extensions/embodied/tests/integration/control_order.rs) hold individual completions open and inspect both dispatch and storage. [Turn handoff tests](../../extensions/embodied/tests/integration/handoff.rs) and [emergency tests](../../extensions/embodied/tests/integration/emergency_control.rs) independently exercise normal release and physical exclusion. The [handoff contract](../specs/0042-embodied-directive-resumption.md) defines the point where the current assignment must be checked.
