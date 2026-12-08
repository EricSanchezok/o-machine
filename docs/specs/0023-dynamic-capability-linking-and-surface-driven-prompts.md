# Link-Time Capability Symbol Resolution and Surface-Driven Prompt Assembly

Artifact-Version: 1
Status: Implemented

## Intent

Eliminate drift between wire capability names and LLM system/tool prompts across O-Machine's microkernel and first-party extensions while preserving strictly injective `<source>_<group>` remote namespacing and byte-identical `Zone 0` / `Zone B0` prefix KV-caching ([ADR 0022](../decisions/0022-dynamic-capability-linking-and-surface-driven-prompts.md)).

Scope:
- Centralize all 9 kernel built-in capability constants (`KERNEL_CAPABILITY_*`), `GroupInstructions`, `OMACHINE_SKILLS_DIR`, and pure link-time template expanders (`link_capability_template`, `link_schema_descriptions`) in `crates/proto`.
- Link capability metadata and JSON Schema `"description"` fields once at registration time inside `CapabilityRegistry`, surface `GroupInstructions` symmetrically to both Foreground and Bots, and expose single-lock `CapabilitySurface` snapshots.
- Invert Foreground and Bot turn setup to construct one `TurnSurface` before building `Context` and `TurnDeps`, replacing static `foreground_kernel_protocol.md` / `bot_kernel_protocol.md` and `runtime/slot.rs` with surface-driven `runtime/prompt.rs`, `foreground/prompt.rs`, and `bot/prompt.rs`.
- Synchronize first-party extensions (`memory`, `scheduler`, `workspace`, `browser`) to link-time symbols and runtime `SourceId`-derived wire names with zero cross-extension hardcodes.

Non-goals:
- Altering `namespace_remote_group` `<source>_<group>` encoding symmetry.
- Changing compactor transcript formatting, `StuckDetector` fingerprinting, `<runtime_snapshot>` timestamp formatting, `StaticSlot` XML wrapping, or tool response projections (covered under [ADR 0023](../decisions/0023-agent-native-tool-surface-and-output-projections.md) and owning crate/extension specs).

## Contract

1. **Proto Single Source of Truth (`crates/proto`)**:
   - `proto::capability` exports `KERNEL_CAPABILITY_{SPAWN,PATCH_BOT,STOP,CLOSE,SEND,TALK,QUERY_BOTS,READ_BLOB,READ_SKILL}`, `KERNEL_BUILTIN_CAPABILITIES`, `GroupInstructions { group, capabilities, instructions }` alongside `GroupClaim`, `CapabilityTemplateLink`, `link_capability_template`, and `link_schema_descriptions`.
   - `proto::skill` exports `OMACHINE_SKILLS_DIR = "OMACHINE_SKILLS_DIR"`, re-exported by `extensions/workspace/src/env.rs` inside `ENV_SPECS`.
   - `link_capability_template` expands only `{{group}}`, `{{tool:<raw>}}` (when `<raw>` belongs to the group), and `{{builtin:<name>}}` (when `<name>` is in `KERNEL_BUILTIN_CAPABILITIES`). Any unrecognized `{{...}}` expression passes through verbatim without recording an unresolved diagnostic; missing `{{tool:...}}`/`{{builtin:...}}` targets are preserved verbatim and returned in `unresolved`.
   - `link_schema_descriptions` mutates only `"description"` string values and never descends into `default`, `examples`, `const`, or `enum`.

2. **Registration-Time Linking & Symmetric Registry Snapshots (`kernel::capability`)**:
   - `register_kernel_builtins`, `register_group`, and `replace_remote_groups` expand `claim`, `instructions`, `description`, and `params_schema` `"description"` fields before `CompiledSchema::compile`, emitting `tracing::warn!` on unresolved tokens without rejecting third-party MCP groups.
   - `RemoteCapability::invoke` continues transmitting untouched `raw_group` and raw `spec.name` over `WS /v1/extension`.
   - Empty groups (zero capabilities exposed to an actor tier) emit neither `GroupClaim` nor `GroupInstructions`.
   - `CapabilityRegistry` exports `foreground_group_instructions()` symmetrically with `bot_group_instructions()` / `bot_group_instructions_for(&policy)`, and provides single-lock `foreground_surface()` / `bot_surface_for(&policy)`.

3. **Surface-Driven Static System Prompts (`kernel::runtime`, `foreground`, `bot`)**:
   - `TurnSurface::for_foreground` and `TurnSurface::for_bot` snapshot capabilities, group instructions, bot claims, skills, configured `# Available Bot Model Routes` (`Oracle::route_aliases()`), and exposure/policy-filtered static slots once per turn, feeding both `Context.system` and `TurnDeps.capability_specs`.
   - `foreground/prompt.rs` and `bot/prompt.rs` reference `KERNEL_CAPABILITY_*` and `OMACHINE_SKILLS_DIR`, omit instructions for capabilities absent from `surface`, eliminate internal architecture jargon (`Zone 0B`, `Timeline::*`, `64-slot`), include `[from: kernel]` and non-blocking isolated Bot delegation guidance for Foreground, and clarify explicit `talk` reporting on stateless automated triggers for Bots.
   - `# Capability Group Instructions` renders symmetrically for Foreground and Bots with mounted capability listings (`## Group: <group> (capabilities: ...)` for `<= 12` capabilities, collapsing to `prefix: <group>__*, N capabilities` above 12).
   - `# Delegatable Bot Capability Groups` marks groups also mounted on Foreground with `[also mounted directly]`.
   - Static system prompts remain byte-identical across turns when registry/config/policy are unchanged.

4. **First-Party Extensions Atomic Sync (`extensions/{memory,scheduler,workspace,browser}`)**:
   - All declarative `claim`, `instructions`, `description`, and `params_schema` references use `{{group}}`, `{{tool:<raw>}}`, `{{builtin:<name>}}`, and `OMACHINE_SKILLS_DIR` with zero unresolved tokens.
   - `extensions/memory` renders exact `encode_remote_capability_name` in Bot `forget` rejection diagnostics; `extensions/scheduler` renders `own_source_id`-derived wire names across `<scheduler_context>`, managed Heartbeat reconciliation, quiet-hours notices, and Bot wakeup messages with zero cross-extension hardcodes.

## Plan

1. Add constants, `GroupInstructions`, and pure linkers in `crates/proto`.
2. Wire link-time expansion, empty-group guards, symmetric snapshots, and `KERNEL_CAPABILITY_*` constants in `crates/kernel`.
3. Add `runtime/{surface.rs, prompt.rs}`, `foreground/prompt.rs`, and `bot/prompt.rs`; remove `runtime/slot.rs`, `foreground_kernel_protocol.md`, and `bot_kernel_protocol.md`.
4. Synchronize `extensions/{memory,scheduler,workspace,browser}` and add unit/integration regression suites.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Proto constants, `GroupInstructions`, and pure linkers: [crates/proto/src/capability.rs](../../crates/proto/src/capability.rs), [crates/proto/src/skill.rs](../../crates/proto/src/skill.rs), [crates/proto/tests/unit/capability.rs](../../crates/proto/tests/unit/capability.rs)
- Kernel link-time registry, built-ins, `TurnSurface`, and modular prompt composers: [crates/kernel/src/capability/registry.rs](../../crates/kernel/src/capability/registry.rs), [crates/kernel/src/builtins.rs](../../crates/kernel/src/builtins.rs), [crates/kernel/src/runtime/surface.rs](../../crates/kernel/src/runtime/surface.rs), [crates/kernel/src/runtime/prompt.rs](../../crates/kernel/src/runtime/prompt.rs), [crates/kernel/src/foreground/prompt.rs](../../crates/kernel/src/foreground/prompt.rs), [crates/kernel/src/bot/prompt.rs](../../crates/kernel/src/bot/prompt.rs), [crates/kernel/tests/integration/capability.rs](../../crates/kernel/tests/integration/capability.rs)
- First-party extension dynamic linking & tests: [extensions/memory/src/handler.rs](../../extensions/memory/src/handler.rs), [extensions/memory/tests/unit/bank_and_config.rs](../../extensions/memory/tests/unit/bank_and_config.rs), [extensions/scheduler/src/handler.rs](../../extensions/scheduler/src/handler.rs), [extensions/scheduler/src/config.rs](../../extensions/scheduler/src/config.rs), [extensions/scheduler/src/engine.rs](../../extensions/scheduler/src/engine.rs), [extensions/scheduler/tests/unit/contract_and_config.rs](../../extensions/scheduler/tests/unit/contract_and_config.rs), [extensions/scheduler/tests/integration/main.rs](../../extensions/scheduler/tests/integration/main.rs), [extensions/workspace/src/env.rs](../../extensions/workspace/src/env.rs), [extensions/workspace/src/handler.rs](../../extensions/workspace/src/handler.rs), [extensions/workspace/src/skill_tools.rs](../../extensions/workspace/src/skill_tools.rs), [extensions/workspace/tests/unit/main.rs](../../extensions/workspace/tests/unit/main.rs), [extensions/browser/src/handler.rs](../../extensions/browser/src/handler.rs), [extensions/browser/src/session.rs](../../extensions/browser/src/session.rs), [extensions/browser/tests/unit/session.rs](../../extensions/browser/tests/unit/session.rs)
