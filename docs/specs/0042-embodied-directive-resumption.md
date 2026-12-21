# Embodied handoff during a Brain turn

Artifact-Version: 1
Status: Implemented

## Intent

A settled physical tool can leave a valid assignment suspended while the Brain continues the turn. Let a Body signal a safe handoff when waiting for the rest of the turn would leave a time-sensitive intervention unattended.

## Contract

- An optional boolean `projection.request_directive_resume` in a pushed `om-body/0-beta` perception requests a fresh evaluation of that projection's existing assignment. Omission and false preserve the ordinary turn reservation. Older receivers can ignore the request. A sender cannot depend on acceptance.
- Only a fresh, actionable frame captured after settlement within two negotiated periods of the receiver clock for the current control and directive can end a post-tool reservation. The Body must have a safe local handoff point and a current reason to respond. A request during an active physical call is discarded. A read-only snapshot is never a request.
- The receiver retains all safety, human ownership, cancellation and command admission checks. This hint cannot create, extend or replace a directive, pick an action, bypass a lock or revive revoked work. The next physical tool still takes exclusive control. No domain vocabulary crosses into the scheduler.
- A physical call owns actuation through settlement even if the assignment expires. A subsequent turn reservation can release only to a currently bound controller with a valid assignment. The external `BrainToolActive` state covers both phases.
- Stop and takeover transitions take effect at ingress, before a later perception. The Body queue can delay acknowledgements and notifications. Execute admission checks the live assignment after reserving capacity and sends under the session lock. Per-Body storage serialization prevents delayed stop cleanup from deleting replacement work.

## Plan

Apply [Body events](../../extensions/embodied/src/session/body_events.rs) in wire order. Keep [directive changes](../../extensions/embodied/src/session/directive.rs) separate from [control delivery](../../extensions/embodied/src/session/control_delivery.rs). On handoff, consume only the new frame and use the shared [dispatch check](../../extensions/embodied/src/session/control_loop.rs).

## Verification

Hold a simulated physical call, then hold inference after its return. Check an ordinary frame, a request before settlement, old evidence, another revision, no available action, one fresh request, another tool and a halt. Check legacy callers, current projection serialization and the complete Rust workspace.

## Evidence

The simulated Body checks in [handoff](../../extensions/embodied/tests/integration/handoff.rs) and [control ordering](../../extensions/embodied/tests/integration/control_order.rs) cover the handoff and continued exclusion. See the [ownership decision](../decisions/0052-embodied-directive-resumption.md).
