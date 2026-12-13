# 0031 — Single-Source 4-Slot Model Routing (`ModelSlot`), Independent Per-Slot `ReasoningEffort`, and Compile-Time-Safe `InferenceTarget`

## Status

Accepted
Class: architecture

## Context and Problem Statement

After [0021](0021-core-primitives-labels-ext-directory-and-reasoning.md) introduced `ReasoningEffort` (`default_reasoning_effort`, `bot_reasoning_effort`) and [0030](0030-concurrent-foreground-trajectory-execution.md) added the fourth kernel compute slot (`arbiter_model`), three structural asymmetries and hidden defaults emerged across the workspace:

1. **Asymmetric 4-slot reasoning control**: `default` and `bot` exposed independent `*_reasoning_effort` knobs, whereas `utility_model` stayed locked at `None` and `CommutativityArbiter` hardcoded `ReasoningEffort::Off` whenever `supports_reasoning == Some(true)` — preventing operators from explicitly tuning `utility_reasoning_effort` or `arbiter_reasoning_effort` (for example, `low` on reasoning-by-default models like `deepseek/deepseek-flash`).
2. **Duplicated fallback chains & incomplete patch validation**: The model fallback DAG (`arbiter -> utility -> default`, `bot -> default`, `utility -> default`) was repeated across `KernelConfig::resolved_*_model`, `LiveConfigSnapshot::resolved_*_model`, and hardcoded `"<default_model>"` / `"<utility_model>"` literals in `apps/cli`, while `Gateway::apply_runtime_config_patch` checked four ad-hoc `if` branches that missed cascading fallback revalidation when `default_model` or `utility_model` changed under a dependent slot holding active reasoning effort.
3. **Silent implicit fallback on `inference.generate`**: Omitting `model` on `inference.generate` silently routed to `utility_model` with `reasoning_effort: None`, coupling extension authors to invisible kernel defaults while forcing them either to hardcode concrete vendor model IDs or forfeit host-managed compute-tier reasoning settings.

## Decision Drivers

- **Single source of truth & shortest logical path**: Define the 4-slot fallback DAG once in `crates/proto` and expose one symmetric `resolve_slot(ModelSlot)` seam across `RuntimeConfigView`, `KernelConfig`, `LiveConfigSnapshot`, and `Kernel`.
- **Explicit > implicit at Syscall boundaries**: Eliminate silent defaults on `inference.generate` while making logical kernel compute tiers first-class primitives for extensions.
- **Make illegal states unrepresentable**: Forbid ambiguous target combinations (`slot` + `model`, `slot` + `reasoning_effort`, neither, or empty `model`) at Rust compile time, on the JSON wire, and in declarative extension `[config]` schemas.
- **Strict per-slot reasoning independence**: Keep all four `*_reasoning_effort` knobs strictly independent (`None` = provider default; zero cross-slot reasoning inheritance) while preserving compaction's `reasoning_effort: None` isolation from [0021](0021-core-primitives-labels-ext-directory-and-reasoning.md).

## Considered Options

1. **Hoisted `proto::oracle::ModelSlot` DAG + 4 symmetric independent `*_reasoning_effort` knobs + compile-time-safe `InferenceTarget::{Slot(ModelSlot), Model { model, reasoning_effort }}` forbidding `reasoning_effort` in `slot` mode + declarative `model_slot` / `visible_when` pattern in `extensions/memory`** (Chosen)
2. **Keep `InferenceGenerateRequest { slot: Option<ModelSlot>, model: Option<String>, reasoning_effort: Option<ReasoningEffort> }` and permit `reasoning_effort` overrides on `slot` mode**
3. **Keep `inference.generate` silently defaulting omitted `model` to `utility_model` and inherit `default_reasoning_effort` across fallback slots**

## Decision Outcome

Chosen option: **Option 1**:

- **`proto::oracle::ModelSlot` (`Default | Bot | Utility | Arbiter`)**: Owns `ALL`, `as_str()`, `model_config_key()`, `fallback_slot()`, and `resolve_model()`. `RuntimeConfigView`, `KernelConfig`, `LiveConfigSnapshot`, and `Kernel` each expose one unified `resolve_slot(ModelSlot)` method, replacing all six duplicated `resolved_*_model` helpers, six asymmetrical `Kernel` slot getters, and hardcoded CLI fallback strings.
- **4-Slot Independent `ReasoningEffort` Symmetry**: `utility_reasoning_effort` (`OMACHINE_UTILITY_REASONING_EFFORT`) and `arbiter_reasoning_effort` (`OMACHINE_ARBITER_REASONING_EFFORT`) sit alongside `default_reasoning_effort` and `bot_reasoning_effort` across `proto`, `kernel`, `server`, `cli`, and `evals/`. `Gateway::apply_runtime_config_patch` validates every affected slot in a single `ModelSlot::ALL` loop (catching cascading fallback mismatches), `BotPool::distill_status_note` consumes `ModelSlot::Utility`, and `CommutativityArbiter` consumes `ModelSlot::Arbiter` directly (deleting hardcoded `ReasoningEffort::Off` and its unused `oracle` field). History compaction remains explicitly `reasoning_effort: None`.
- **Compile-Time-Safe `InferenceTarget` on `inference.generate`**: `InferenceGenerateRequest` requires `target: InferenceTarget` (no `Default` impl). Flat JSON wire serialization accepts either `{"slot": "default|bot|utility|arbiter"}` (inheriting that slot's resolved model and reasoning effort; strictly rejecting `model` and `reasoning_effort`) or `{"model": "<id>", "reasoning_effort": "<optional>"}` (defaulting effort to `None`), validated by one shared `InferenceTarget::from_wire_fields` helper across serde deserialization and `crates/kernel/src/gateway/control/inference.rs`.
- **Declarative Extension Config Pattern (`extensions/memory`)**: Extensions invoking `inference.generate` expose `model_slot` (`utility | default | bot | arbiter | custom`, default `"utility"`) controlling `visible_when = { field = "model_slot", equals = "custom" }` on required `model` and optional `reasoning_effort`, mapping 1:1 to `InferenceTarget` with zero `NeedsConfig` friction on default install.

### Positive Consequences

- Zero duplicated fallback logic across crates and CLI; cascading fallback reasoning-capability bugs are prevented centrally in one loop.
- Extension authors select a compute tier (`ModelSlot::Utility`, `ModelSlot::Default`, etc.) once and automatically inherit operator-configured models and reasoning budgets without vendor lock-in or silent implicit defaults.
- Illegal `slot + reasoning_effort` or targetless `inference.generate` requests cannot compile in Rust and fail closed uniformly on the wire and in standalone extension env vars.

### Negative Consequences

- Pre-1.0 breaking change to `InferenceGenerateRequest` (removes `Default` and `model`/`reasoning_effort` fields in favor of `target: InferenceTarget`), `Kernel` slot getters (`resolve_slot`), and `extensions/memory`'s `MemoryRuntimeConfig` (`inference_target`) requires atomic workspace-wide updates across callers, tests, and specs.

## Pros and Cons of the Options

### Option 1: Single-Source `ModelSlot` + Strict `InferenceTarget` Forbidding `slot + reasoning_effort`

- Good, because each logical slot represents a complete, operator-owned `(model, reasoning_effort)` compute policy; extensions cannot silently bypass a slot's cost/latency reasoning budget while claiming to use that slot; and Rust's type system prevents every invalid combination.
- Bad, because callers wanting a custom effort on the same model as a slot must target the explicit `model` mode rather than mixing `slot` with an effort override.

### Option 2: Three Loose `Option` Fields Permitting `slot + reasoning_effort`

- Good, because it preserves flat struct fields on `InferenceGenerateRequest` and allows mixing a slot's model with an ad-hoc effort.
- Bad, because invalid combinations remain representable in Rust, extension authors can accidentally override operator slot budgets (or trigger `supports_reasoning == Some(false)` surprises when an operator reassigns the slot's model), and declarative extension `[config]` schemas must validate cross-field exclusions manually.

### Option 3: Implicit `utility_model` Default & Cross-Slot Reasoning Inheritance

- Good, because minimal `{"prompt": "..."}` payloads remain valid without specifying a target.
- Bad, because silent defaults violate the repository's `Explicit > implicit` boundary law, and inheriting `default_reasoning_effort` (e.g. `max`) into `utility` or `arbiter` silently multiplies background latency and token cost whenever an operator tunes Foreground reasoning.

## Links

- Related ADR: [0021 — Pure-kernel primitives: `Bot.labels`, kernel-owned single-track `ext.*`, exhaustive `ReasoningEffort` & `route_aliases`, and normalized `Event.idempotency_key`](0021-core-primitives-labels-ext-directory-and-reasoning.md)
- Related ADR: [0030 — Concurrent Foreground Trajectory Execution](0030-concurrent-foreground-trajectory-execution.md)
- Related Specs: [0016 — Memory Extension](../specs/0016-memory-extension.md), [0022 — Core Microkernel Primitives](../specs/0022-core-primitives-labels-ext-directory-and-reasoning.md), [0030 — Concurrent Foreground Trajectories](../specs/0030-concurrent-foreground-trajectories.md)
