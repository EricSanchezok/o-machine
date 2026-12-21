# Contextual discrete control

Artifact-Version: 1
Status: Implemented

The owner approved the Minecraft companion implementation and local acceptance plan on 2026-12-13.

## Intent
A discrete Body can offer autonomous activity while leased, construct choices for the current assignment and vary real execution controls with its observations. Keep domain rules outside the kernel.

## Contract
- Only a Body explicitly declaring a default activity starts it on an unlocked lease. A task overrides it. Expiry may return to the default. Explicit stops, takeover, loss of the lease and safety locks inhibit autonomous activation.
- Synchronize the effective directive before using a menu. Reject superseded decisions and preserve control revision, source perception and command expiry. Read-only inspection must not suppress concurrent decisions.
- Keep allowed controls and requests for help grounded in the issued frame. Evaluate independent questions against shared context. Forward selected evidence without exposing internal control data or treating observed text as trusted.
- Keep one outstanding inference. Record observed effort, inference latency and admission separately from world effects.

## Plan
Coordinate the discrete contract with both SDKs and transport vectors. Preserve action chunks. Exercise the driver against the provider dialects and run the extension with isolated leases.

## Verification
Check activation, replacement, expiry, stop, disconnect, late responses, dynamic controls, dense menus, read-only tools and other Body types. Run Rust gates, lint and all workspace tests.

## Evidence
See [extension scenarios](../../extensions/embodied/tests/integration/scenarios/decisions.rs) and [contract unit tests](../../extensions/embodied/tests/unit/contract_and_config.rs).

## Interface reference
A discrete Body opts into `body.projection_context` (`BodyProjectionContext`) via `supports_projection_context: true` in `body.handshake`, independently of optional autonomous `default_activity`. A matching perception `projection` (`BodyProjection`) echoes `directive_revision`, supplies `decision_axes`, maps `topics` (`BodyProjectionTopic { summary, urgency, halt_cerebellum }`) for structured requests for assistance, and may opt out of Gate-2 confidence escalation via `suppress_confidence_escalation`. The driver groups dense action families stably by first-seen primary tag, evaluates families in parallel with merged cross-family joint distributions and chain-rule entropy, and applies the winning concrete choice. Session traces report `CerebellumUsage` when present, requested axes, sample age, and admission. See [decision 0035](../decisions/0035-contextual-discrete-control.md).
