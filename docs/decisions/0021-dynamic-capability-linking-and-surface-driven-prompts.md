# Link-Time Capability Symbol Resolution and Surface-Driven System Prompt Assembly

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's capability registry (`CapabilityRegistry`) applies a strictly injective `<source>_<group>` remote group namespacing (`namespace_remote_group`) and `<group>__<tool>` wire encoding (`encode_capability_name`) so multiple concurrent instances of node-bound extensions (`workspace`, `browser`) and arbitrary third-party MCP servers can coexist without name collisions.

Previously, three architectural mismatches caused systemic drift between the wire capabilities sent to the LLM and the operational guidance in `Context.system`:

1. **Inverted turn assembly**: `ForegroundDriver` and `BotPool` assembled `Context.system` from static Markdown files (`foreground_kernel_protocol.md`, `bot_kernel_protocol.md`) *before* querying `CapabilityRegistry` for the actor's mounted capabilities. As a result, system prompts could not adapt to `BotPolicy` denials (for example continuing to advertise `query_bots` or `read_skill` when denied) and leaked internal kernel jargon (`Zone 0B`, `Timeline::Foreground`, `Timeline::Bot`).
2. **Asymmetric Foreground instruction drop**: `CapabilityRegistry::rebuild_snapshots` collected `GroupInstructions` only under `if group.exposure.allows_bot()`, silently discarding `AgentExposure::Foreground` instructions (such as `ext_scheduler_jobs`) and hiding `AgentExposure::Both` instructions (such as `ext_memory_memory`) from Foreground.
3. **Hardcoded and bare tool references across extensions and kernel**: First-party extensions embedded raw or wrong tool names (`memory__recall`, `ext_scheduler_jobs__list`, bare `exec`/`proc`/`open`/`snapshot`, cross-extension `browser`/`workspace` in Heartbeat) inside `claim`, `instructions`, `description`, `params_schema`, and runtime hooks, while kernel files duplicated built-in capability literals and `"$OMACHINE_SKILLS_DIR"` across crates.

## Decision Drivers

- Preserve strict `<source>_<group>` injectivity in `namespace_remote_group` without special-case deduplication hacks.
- Keep `Zone 0` / `Zone B0` (`Context.system`) 100% deterministic and static across turns to protect prefix KV-caching on Anthropic, OpenAI, and Gemini.
- Maintain a single source of truth per turn so `Context.system` and `InferRequest.capabilities` never diverge.
- Preserve third-party MCP resilience (arbitrary Mustache/Jinja/GitHub Actions `{{...}}` syntax in external tool descriptions must never fail registration or get corrupted).
- Keep `crates/proto` and `crates/kernel` strictly acyclic, infrastructure-free, and free of cross-extension coupling.

## Considered Options

1. **Link-time symbol resolution in `CapabilityRegistry` + `TurnSurface`-driven modular Rust prompt composers (Chosen)**: Hoist canonical `KERNEL_CAPABILITY_*`, `OMACHINE_SKILLS_DIR`, `GroupInstructions`, and pure linkers (`link_capability_template`, `link_schema_descriptions`) into `crates/proto`; link `claim`, `instructions`, `description`, and JSON Schema `"description"` fields once at registration time (`{{group}}`, `{{tool:<raw>}}`, `{{builtin:<name>}}`, preserving foreign `{{...}}` verbatim); resolve one `TurnSurface` at the start of every turn to drive both `Context.system` and `TurnDeps.capability_specs`.
2. **Per-turn runtime template rendering over static `.md` files**: Keep `foreground_kernel_protocol.md` / `bot_kernel_protocol.md` and run template interpolation on every turn for both kernel protocols and group manuals.
3. **Extension-side SDK string formatting only**: Require every extension to know its runtime `SourceId` and manually format every `claim`, `instructions`, `description`, and JSON Schema string in extension code without kernel linking.
4. **Collapse `<source>_<group>` duplicates in `namespace_remote_group`**: Special-case `ext:memory` + `memory` into `ext_memory` to shorten tool names.

## Decision Outcome

Chosen option: **Option 1 — Link-time symbol resolution in `CapabilityRegistry` + `TurnSurface`-driven modular Rust prompt composers**.

- `crates/proto/src/capability.rs` owns the 9 `KERNEL_CAPABILITY_*` constants, `KERNEL_BUILTIN_CAPABILITIES`, `GroupInstructions` (alongside `GroupClaim`), `CapabilityTemplateLink`, `link_capability_template`, and `link_schema_descriptions`. `crates/proto/src/skill.rs` owns `OMACHINE_SKILLS_DIR`.
- `CapabilityRegistry` runs link-time expansion across all three registration paths (`register_kernel_builtins`, `register_group`, `replace_remote_groups`) prior to `CompiledSchema::compile` while leaving `RemoteCapability`'s wire `raw_group` and raw `spec.name` untouched, logs a structured `tracing::warn!` on unresolved explicit `{{tool:...}}`/`{{builtin:...}}` tokens without rejecting third-party MCP registrations, guards empty groups, exposes symmetric `foreground_group_instructions()`, and serves single-lock `foreground_surface()` / `bot_surface_for(&policy)` snapshots.
- `kernel::runtime::surface::TurnSurface` resolves capabilities, group instructions, bot claims, skills, and filtered static slots once at turn start before calling `build_foreground_context` / `build_bot_context` and populating `TurnDeps.capability_specs`.
- `kernel::runtime::prompt`, `kernel::foreground::prompt`, and `kernel::bot::prompt` replace `foreground_kernel_protocol.md`, `bot_kernel_protocol.md`, and `runtime/slot.rs`, composing clean, policy-adaptive static system prompts with symmetric `# Capability Group Instructions` headers listing each group's actually mounted capabilities (collapsing large groups > 12 tools to `prefix: <group>__*, N capabilities`).
- First-party extensions (`memory`, `scheduler`, `workspace`, `browser`) use link-time tokens in declarative capability specs, `encode_remote_capability_name` / `link_capability_template` in runtime hooks and Heartbeat reconciliation, and remove all cross-extension hardcodes.

## Pros and Cons of the Options

### Option 1: Link-time symbol resolution + `TurnSurface`-driven modular Rust composers (Chosen)

- Good, because linking runs once at registration time (`O(1)` turn hot path, byte-identical static prefix for KV-caching).
- Good, because multi-language extensions and remote nodes inherit exact namespaced wire names automatically without duplicating formatting boilerplate.
- Good, because unknown `{{...}}` tokens (Jinja/Mustache/GitHub Actions) pass through untouched and `link_schema_descriptions` never modifies `enum`, `const`, `default`, `examples`, or `pattern`.
- Good, because `foreground/prompt.rs` and `bot/prompt.rs` omit capabilities denied by `BotPolicy` and eliminate duplicate or stale rules.
- Bad, because editing core Foreground/Bot protocol prose now happens in Rust modules rather than standalone `.md` files (offset by compile-time checked `KERNEL_CAPABILITY_*` and `OMACHINE_SKILLS_DIR` references).

### Option 2: Per-turn runtime template rendering over static `.md` files

- Good, because core protocol text stays in `.md` files.
- Bad, because static Markdown templates cannot express structured `BotPolicy` conditional sections without inventing a mini control-flow template language.
- Bad, because re-parsing schemas and templates on every turn wastes hot-path work.

### Option 3: Extension-side SDK string formatting only

- Good, because the kernel registry stays unaware of template tokens.
- Bad, because non-Rust extensions and declarative manifests cannot reuse it, and every extension must thread `SourceId` through every schema helper.

### Option 4: Collapse `<source>_<group>` duplicates in `namespace_remote_group`

- Good, because single-group extensions produce shorter prefixes (`ext_memory__recall`).
- Bad, because it breaks `<source>_<group>` structural symmetry and introduces special-case collision edge cases across multi-group extensions.

## Links

- Implemented contract: [Spec 0022](../specs/0022-dynamic-capability-linking-and-surface-driven-prompts.md)
- Related decisions: [0005](0005-unified-runtime-and-bot-architecture.md), [0008](0008-extension-plane-and-hot-plug-architecture.md), [0019](0019-semantic-capability-error-architecture.md), [0020](0020-scheduler-extension-architecture.md)
- External context-engineering reference: Anthropic, "Effective context engineering for AI agents" — https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents
- External tool-design reference: Anthropic, "Writing effective tools for agents" — https://www.anthropic.com/engineering/writing-tools-for-agents
