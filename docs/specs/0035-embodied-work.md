# Scoped Body work and tool-dependent skills

Artifact-Version: 1
Status: Implemented

## Intent
The owner approved sustained Body activities and generic capability-aware skill discovery on 2026-12-13.

## Contract
Preserve attributed utterances as untrusted RFC 3339-formatted input for the bound Bot over a non-blocking per-body ordered queue. Persist explicit active directives under `work:<body_id>` in extension state (`SavedWorkRecord`), notify the former owner once on reconnect when state and deadline permit, and delete the record immediately on delivery or explicit stop/detach/removal; a notification never grants control or replays input. Expose optional `directive_params_schema` in `list_bodies` and `attach` receipts. Support declarative `tool_blob_inputs` on `BodyHandshake` delivering verified host attachments in `BodyInvokeToolCommand.blobs` without mutating `args`. Cloud and remote skills narrow visibility via `InterfaceRequirement` (`requires`) against mounted `CapabilityGroup.interface` contracts (unrestricted Bot pool for Foreground delegation; policy-filtered surface for Bots); requirements never grant access.

## Plan
Reuse the current turn surface, extension state, blob store and Body transport. Keep domain policy in the Body.

## Verification
Exercise scope isolation, disabled tools, registration changes, partial permissions, data limits, lease replacement and recovery. Run workspace tests and repository gates.

## Evidence
See [kernel skill integration tests](../../crates/kernel/tests/integration/skills.rs), [proto skill unit tests](../../crates/proto/tests/unit/skill.rs), and [embodied integration scenarios](../../extensions/embodied/tests/integration/scenarios.rs).
