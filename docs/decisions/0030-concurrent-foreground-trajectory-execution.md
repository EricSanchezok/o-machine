# 0030 — Concurrent Foreground Trajectory Execution: Algebraic `CapabilityEffect`, Single-Track Commutativity Config, and Versioned Commit Ledger

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's singleton Foreground mind (`Timeline::Foreground`) previously executed incoming `PriorityInbox` envelopes strictly one turn at a time under a single-turn serial driver. When multiple independent user inputs, specialist `Bot` reports, or extension triggers arrive concurrently, unrelated requests queue behind long-running inference or tool steps (head-of-line blocking), while mid-flight user revisions force either late post-turn correction or full preemption that discards KV cache prefixes.

To land the **Concurrent Agent Execution Protocol** (isolated speculative trajectories, effect partition into read-only / deferrable / immediate classes, two-tier semantic commutativity checking with asymmetric arrival vs validation thresholds, append-only mid-flight coalescing preserving KV prefix cache, and starvation-free lease serialization) cleanly into O-Machine without introducing dual-track debt, we must resolve five durable architectural boundaries upfront:

1. **Effect classification & resource footprint modeling**: How should capabilities declare side-effect classes and resource read/write sets without allowing contradictory combinations or duplicating `{field}` template parsers?
2. **External extension isolation & protocol scope**: Should `WS /v1/extension` (`om-ext/1`) immediately add two-phase CoW `Stage`/`Commit`/`Discard` frames, or should the kernel stage `Deferrable` outbound effects unilaterally while defaulting unknown tools fail-closed to `Immediate`?
3. **Versioned Foreground history across multiple writers**: How should committed version increments (`v`) stay coherent when both Foreground trajectories and passive `event.append("foreground")` writes ([ADR 0018](0018-passive-event-append-and-token-revocation-signals.md)) append to `Timeline::Foreground`?
4. **Tier-2 semantic arbiter routing & concurrency knobs**: Where should the Tier-2 arbiter model route live, and should the production microkernel carry alternative baseline scheduling modes (`Queue` / `StrictOcc` / `Preempt`) for experiments?
5. **Stream telemetry fidelity under concurrent turns**: How should Data Plane and Signal Plane clients correlate interleaved `turn_id` streams with triggering `EventKind::User` inputs, coalescing, rebasing, and staged tool outputs?

## Decision Drivers

- **Single-track & minimal logic path**: Zero backward-compatibility shims, zero duplicate `{field}` parsers, and zero experiment-only policy switches inside the production microkernel.
- **Make illegal states unrepresentable**: Fail-closed defaults (`Immediate`), compile-time + `deny_unknown_fields` deserialization prevention of `ReadOnly` tools declaring writes, and fail-closed wildcard widening when `{field}` parameters are omitted.
- **Extension isolation**: Prevent any third-party extension's resource wildcard (`"*"`) from causing false conflicts against kernel built-ins or sibling extensions, and avoid prematurely complicating `om-ext/1`.
- **Symmetry across `proto`, `kernel`, `server`, and `cli`**: Keep model routes (`default_model`, `bot_model`, `utility_model`, `arbiter_model`), `OMACHINE_*_MODEL` env vars, `StreamFrame` prefixes (`Capability*`, `Trajectory*`), and `Foreground*` DTOs 100% consistent.
- **Honest versioned ledger semantics**: Never forge `turn_id` values or bypass version bumps for passive `event.append("foreground")` writes.

## Considered Options

1. **Option 1 — Algebraic `CapabilityEffect`, Hoisted Scoped Pattern Engine, Kernel-Staged `Deferrable` + Fail-Closed `Immediate`, Single-Track `ForegroundConcurrencyConfig`, Top-Level `arbiter_model`, and Unified `ForegroundCommit` Ledger (Chosen)**
   - Encode effect class and resource patterns in one internally tagged enum `CapabilityEffect` (`ReadOnly { reads }` | `Deferrable { reads, writes }` | `Immediate { reads, writes }`, default `Immediate`, `deny_unknown_fields`).
   - Hoist `{field}` pattern validation/interpolation (`is_valid_resource_pattern`, `resolve_lock_keys`, `resolve_effect_resources`, `scope_resource`, `resources_overlap`, `resource_sets_overlap`) into `proto::capability`, deleting the private duplicate in `kernel::capability::lease`.
   - Keep `om-ext/1` unchanged for Foreground concurrency by staging `Deferrable` effects inside the kernel's private buffer and treating unannotated external/MCP tools fail-closed as `Immediate`.
   - Unify all `EventStream::Foreground` writers through one versioned `ForegroundCommit` ledger (`turn_id: Option<u64>`, `ForegroundCommitFootprint { reads, writes, summary }`).
   - Place `arbiter_model` (`OMACHINE_ARBITER_MODEL`, fallback `arbiter_model -> utility_model -> default_model`) at top level alongside `default_model`, `bot_model`, and `utility_model`, paired with a 4-field `Copy` `ForegroundConcurrencyConfig` (`max_concurrent_trajectories`, `max_rebase_retries`, `arrival_conflict_threshold`, `validation_conflict_threshold`, where `max_concurrent_trajectories = 1` degenerates cleanly to serial) and partial-update `ForegroundConcurrencyPatch`.
   - Extend `StreamFrame` with reliable (`RESERVED_RELIABLE_SLOTS`) `TrajectoryBound { triggers, base_version }`, `TrajectoryCoalesced { into_turn_id }`, `TrajectoryRebased { base_version, retry }`, and `CapabilityResult.staged: bool`.
2. **Option 2 — Split `CapabilitySpec.effect: EffectClass` + `CapabilitySpec.footprint: FootprintSpec` Fields**
   - Keeps flat JSON keys, but makes `EffectClass::ReadOnly` with non-empty `writes` representable in Rust and JSON, requiring redundant runtime consistency checks and an extra public type.
3. **Option 3 — Add Two-Phase `Stage`/`Commit`/`Discard` CoW Frames to `om-ext/1` Upfront**
   - Enables speculative read-your-own-writes inside stateful external extensions, but forces protocol churn across all 8 extensions even though `workspace`/`browser`/`todo`/`embodied` are 100% `AgentExposure::Bot` and never execute on Foreground.
4. **Option 4 — Include `SchedulingPolicy::{Concurrent, Queue, StrictOcc, Preempt}` in `RuntimeConfig`**
   - Allows running paper ablation baselines directly inside `oms`, but bloats the production microkernel with obsolete scheduling branches when `experiments/` already runs standalone simulations and `max_concurrent_trajectories = 1` handles operational serialization cleanly.

## Decision Outcome

Chosen option: **Option 1**, implemented in six strictly acyclic bottom-up layers (Layer 0 `proto`/config contracts → Layer 1 versioned commit ledger → Layer 2 sandbox & staging buffer → Layer 3 two-tier commutativity arbiter → Layer 4 `TrajectoryCoordinator` & multi-turn Gateway → Layer 5 Foreground extension annotations & multi-stream CLI).

### Live Contract

- **Algebraic Effect & Pattern Engine (`crates/proto/src/capability.rs`, `crates/kernel/src/capability/{lease,registry}.rs`)**: `CapabilitySpec.effect` defaults to `CapabilityEffect::Immediate { reads: [], writes: [] }` and rejects invalid patterns fail-fast at both local and remote registration. `resolve_effect_resources` degrades missing/empty/non-scalar `{field}` placeholders conservatively to trailing `*`; `scope_resource` namespaces kernel tools under `kernel:<key>` and external extensions under `<source_id>:<key>` so extension `"*"` never collides across boundaries.
- **Trajectory Stream Frames (`crates/proto/src/event.rs`, `crates/kernel/src/gateway/data.rs`)**: `TrajectoryTrigger` covers every `EventKind::User` input (`source` + optional `channel_event_id`). `TrajectoryBound`, `TrajectoryCoalesced`, and `TrajectoryRebased` bypass transient drop shedding (`is_transient == false`) so clients never lose stream ownership or rebase transitions under backpressure.
- **Versioned Commit DTOs (`crates/proto/src/store.rs`)**: `ForegroundCommit` + `ForegroundCommitFootprint` represent every committed version increment on `Timeline::Foreground`, using `turn_id: Option<u64>` (`Some` for trajectory commits, `None` for passive `event.append`).
- **Four-Route Model Hierarchy & Partial Concurrency Config (`crates/proto/src/runtime.rs`, `crates/kernel`, `apps/server`, `apps/cli`)**: Top-level `arbiter_model` (`OMACHINE_ARBITER_MODEL`) resolves via `arbiter_model -> utility_model -> default_model`, validates against `Oracle` on `config.patch`, and surfaces in `model.list`. `ForegroundConcurrencyConfig` + `ForegroundConcurrencyPatch` enforce one shared `validate()` across `kernel` and `server` without clobbering omitted sibling fields.

## Pros and Cons of the Options

### Option 1 — Algebraic `CapabilityEffect`, Kernel-Staged `Deferrable`, Single-Track Config & Unified Ledger

- Good, because illegal `ReadOnly + writes` states cannot be constructed or deserialized (`deny_unknown_fields`), eliminating silent fail-open mismatches.
- Good, because one shared `{field}` engine in `proto::capability` eliminates duplicate interpolation logic in `lease.rs` while keeping physical `locks` semantics intact.
- Good, because `om-ext/1` stays stable and zero Bot-only extensions (`workspace`, `browser`, `todo`, `embodied`) require protocol churn.
- Good, because `arbiter_model` aligns 1:1 with `default_model`, `bot_model`, and `utility_model` across TOML, env vars, Control Plane RPCs, and CLI cards, and `max_concurrent_trajectories = 1` provides clean serial fallback without baseline dead code.
- Bad, because if a future stateful extension requiring read-your-own-staged-writes is ever mounted directly on Foreground, it must either run `Immediate` or introduce an optional CoW extension feature later.

### Option 2 — Split `EffectClass` + `FootprintSpec`

- Good, because `"effect": "read_only"` is one level flatter in raw JSON.
- Bad, because `ReadOnly` paired with non-empty `writes` is representable and must be defended by runtime validation, adding a redundant public struct.

### Option 3 — Immediate Two-Phase CoW in `om-ext/1`

- Good, because arbitrary stateful external tools could run speculatively with read-your-own-writes.
- Bad, because none of O-Machine's current Foreground-mounted capabilities require external CoW snapshots; adding two-phase distributed commit complexity prematurely violates minimal logic path principles.

### Option 4 — Multi-Policy `SchedulingPolicy` Enum in Production `oms`

- Good, because benchmark sweeps could toggle policies on a live daemon.
- Bad, because carrying dead baseline schedulers (`StrictOcc`, `Preempt`) violates single-track microkernel discipline and multiplies test/maintenance surface.

## Links

- Governing spec: [0030 — Concurrent Foreground Trajectory Execution](../specs/0030-concurrent-foreground-trajectories.md)
- Related decisions: [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md), [0018 — Orthogonal `event.append` with Turn-boundary locking and first-class `Signal::TokenRevoked`](0018-passive-event-append-and-token-revocation-signals.md), [0023 — Agent-Native tool surface, per-entry exposure narrowing, and hybrid output projections](0023-agent-native-tool-surface-and-output-projections.md)
- Layer 0–5 implementation: [crates/proto/src/capability.rs](../../crates/proto/src/capability.rs), [crates/proto/src/event.rs](../../crates/proto/src/event.rs), [crates/proto/src/store.rs](../../crates/proto/src/store.rs), [crates/proto/src/runtime.rs](../../crates/proto/src/runtime.rs), [crates/storage/src/sqlite/event.rs](../../crates/storage/src/sqlite/event.rs), [crates/kernel/src/capability/staging.rs](../../crates/kernel/src/capability/staging.rs), [crates/kernel/src/foreground/trajectory.rs](../../crates/kernel/src/foreground/trajectory.rs), [crates/kernel/src/foreground/commutativity.rs](../../crates/kernel/src/foreground/commutativity.rs), [crates/kernel/src/foreground/coordinator.rs](../../crates/kernel/src/foreground/coordinator.rs), [crates/kernel/src/foreground/worker.rs](../../crates/kernel/src/foreground/worker.rs), [extensions/memory/src/handler.rs](../../extensions/memory/src/handler.rs), [extensions/scheduler/src/handler.rs](../../extensions/scheduler/src/handler.rs), [extensions/mcp/src/schema.rs](../../extensions/mcp/src/schema.rs), [extensions/mcp/src/supervisor.rs](../../extensions/mcp/src/supervisor.rs), [apps/cli/src/cli/chat/stream.rs](../../apps/cli/src/cli/chat/stream.rs), [apps/cli/src/cli/ask.rs](../../apps/cli/src/cli/ask.rs), [apps/cli/src/cli/timeline.rs](../../apps/cli/src/cli/timeline.rs)
