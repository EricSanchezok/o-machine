# An owner checking its binding interrupted an active Body

Artifact-Version: 1

## Executive summary

The extension reported an active assignment while its Body had already revoked it. The owner had requested the same binding during execution. The extension repeated a control command, and the Body correctly refused to replay the old directive. Earlier tests exercised first acquisition and real reconnects separately. A repeated request now checks the binding without issuing control.

## Summary

During a cooperative simulation the controller acted once and stopped producing new actions. A companion was hit five times before the Brain intervened manually. The extension retained the correct owner and directive throughout.

## Timeline

- The Body confirmed contact on a current directive.
- The same Bot called `attach` again. Six milliseconds later the Body received `Release` and invalidated its local assignment through the current revision.
- Two late decisions failed revision checks. The next confirmed contact came 28.5 seconds after the first. A later change of assignment resumed the controller.

## Root cause

Only lease initialization was conditional on acquiring a new lease. Control synchronization and projection replay also ran on requests from the existing owner. An adapter that treats control as a cancellation boundary will reject that projection. The host can keep receiving frames with no actionable assignment. A successful sensor read and an active session state were insufficient to detect this divergence.

## Guardrails

- [Scenario 21](../../extensions/embodied/tests/integration/scenarios.rs) executes on a simulated Body, repeats explicit and inferred attachment, completes a read over the same transport and checks control and projection counts. A subsequent decision must still execute under the same directive. Initial release, emergency stop and safety recovery remain independently exercised.
- [Lease decision](../decisions/0053-embodied-lease-retries.md) separates ownership reads from control transitions.
