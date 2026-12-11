# Concurrent Foreground Trajectory Execution Protocol

Artifact-Version: 1
Status: Approved

## Intent

Evolve O-Machine's singleton Foreground mind (`Timeline::Foreground`) from serial single-turn execution to **isolated speculative concurrent trajectories** with two-tier semantic commutativity checking, append-only mid-flight coalescing preserving KV cache prefixes, and starvation-free serialization leases (see [ADR 0030](../decisions/0030-concurrent-foreground-trajectory-execution.md)), delivered strictly bottom-up across six clean layers without dual-track legacy paths or `om-ext/1` wire bloat.

Non-goals:
- Adding baseline/ablation scheduling switches (`StrictOcc`, `Preempt`) to `oms`; `max_concurrent_trajectories = 1` provides operational serialization.
- Adding distributed two-phase CoW `Stage`/`Commit`/`Discard` frames to `om-ext/1` (Bot-only stateful extensions like `workspace` and `browser` do not mount on Foreground).
- Changing specialist `Bot` single-lane `run_turn` execution semantics.

## Contract

1. **Layer 0 — Pure Protocol Contracts, Pattern Engine & Configuration (`crates/proto`, `crates/kernel`, `apps/server`, `apps/cli`)**:
   - `CapabilitySpec.effect: CapabilityEffect` (`ReadOnly { reads }` | `Deferrable { reads, writes }` | `Immediate { reads, writes }`, default `Immediate`, `deny_unknown_fields`); local and remote registration reject malformed resource patterns fail-fast via `is_valid_resource_pattern`.
   - Shared pure helpers in `proto::capability`: `resolve_lock_keys` (replacing private `lease::interpolate_locks`), `resolve_effect_resources` (fail-closed trailing `*` widening on missing/empty/non-scalar `{field}`), `scope_resource` (`kernel:<key>` vs `<source_id>:<key>`), `resources_overlap`, and `resource_sets_overlap`.
   - `StreamFrame` carries reliable (`RESERVED_RELIABLE_SLOTS`) `TrajectoryBound { triggers: Vec<TrajectoryTrigger>, base_version }`, `TrajectoryCoalesced { into_turn_id }`, `TrajectoryRebased { base_version, retry }`, and `CapabilityResult.staged: bool`. `TrajectoryTrigger` covers all `EventKind::User` inputs (`source` + optional `channel_event_id`).
   - `ForegroundCommit` (`turn_id: Option<u64>`) + `ForegroundCommitFootprint { reads, writes, summary }` in `proto::store` unify trajectory commits and passive `event.append("foreground")` version increments.
   - Top-level `arbiter_model` (`OMACHINE_ARBITER_MODEL`, fallback `arbiter_model -> utility_model -> default_model`) and 4-field `Copy` `ForegroundConcurrencyConfig` (`max_concurrent_trajectories: 1..=32`, `max_rebase_retries: 1..=16`, `arrival_conflict_threshold: (0.0, 1.0]`, `validation_conflict_threshold: (0.0, 1.0]`) + partial `ForegroundConcurrencyPatch` validated by one shared `proto` validator across `kernel` and `server`.
2. **Layer 1 — Versioned Foreground Commit Ledger & Pinned Snapshots (`crates/storage`, `crates/kernel`)**:
   - Squashes pre-1.0 alpha SQLite DDL into one canonical `0001_initial.sql` (`TARGET_SCHEMA_VERSION = 1`, including `foreground_commits`), adds `ForegroundHead`, `ForegroundCommitOutcome`, `EventStore::{foreground_head, list_foreground_commits_since, commit_foreground}`, `summarize_passive_foreground_event`, and `channel_input_idempotency_key` symmetrically across SQLite and InMemory backends.
   - Enforces the single-writer version invariant: every newly created write to `Timeline::Foreground` (`commit_foreground` or passive `event.append("foreground")`) advances `foreground_commits.version` in the same transaction/write-lock while duplicate idempotent retries skip bumps.
   - Generalizes `load_uncompacted_events` with optional `through_event_id: Option<u64>`, adds lock-free `ForegroundHistorySnapshot` (`compactor.load()` strictly before `events.foreground_head()`), simplifies `BeforeInferParams` to take `trigger_parts: Vec<Part>`, masks internal `kernel:` recovery keys via `expose_event_idempotency_key`, and deduplicates post-commit crash recovery via `EventStore::contains_idempotency_key`.
3. **Layer 2 — Trajectory Isolation Sandbox, Side-Effect Staging & Unified `run_turn` Cutover (`crates/kernel`)**:
   - Adds `capability::staging` (`ExecutionMode::{Direct, Speculative}`, `ResourceAccess`, `resolve_scoped_access`, `StagedAction`, `StagedActionBuffer`, and Agent-Native flat JSON `format_staged_receipt`).
   - Extends `execute_batch` with `ExecutionMode` routing (`ReadOnly` direct, `Deferrable` buffered without premature `BeforeCapability`/`AfterCapability` hooks, and atomic `ImmediateBarrier` for `Immediate`) plus FIFO `execute_staged_action`.
   - Declares exact `CapabilityEffect` on all 9 kernel built-ins (`ReadOnly`: `query_bots`/`read_blob`/`read_skill`; `Deferrable`: `send`/`talk`/`patch_bot`/`stop`/`close`; `Immediate`: `spawn` with `writes: ["bot:*"]`).
   - Adds pure in-memory `SpeculativeTrajectory` (`append_coalesced_arrival` preserving byte-identical KV prefixes with `<revocation_note>`, `record_flushed_result`, `normalize_for_commit` stripping `<revocation_note>` and rewriting pruned/un-flushed calls to `[cancelled before commit]`, and `reset_for_rebase`).
   - Unifies `TurnHost` / `run_turn` (`BarrierDecision`, `TurnOutcome::NeedsRebase`, `record_step_event -> Result<Option<Event>>`, `record_call_effect`), removes `turn_start_id` splitting from `foreground/context.rs`, and cuts `ForegroundDriver` over immediately onto `ForegroundHistorySnapshot` + `SpeculativeTrajectory` + atomic `commit_foreground` (running `leased = true` until Layer 4).
4. **Layer 3 — Two-Tier Semantic Commutativity Engine**:
   - Bounded `CompactFootprint`, zero-cost Tier-1 resource-set intersection, and Tier-2 `Oracle` semantic arbiter using `resolved_arbiter_model()` with asymmetric thresholds $(\theta_{\text{arr}}, \theta_{\text{val}})$ and strict fail-closed validation.
5. **Layer 4 — `TrajectoryCoordinator` & Multi-Turn Gateway**:
   - Single-track replacement of serial `ForegroundDriver` implementing `OnArrive` (spawn / append-only coalescing / multi-conflict cancel-and-merge), `OnStep` (Early Semantic Barrier acquiring exclusive lease $L$ on `Immediate`), and `TryCommit` (validation, leased external flush with recovery step on partial failure, atomic commit, rebase with $r_{\max}$ lease escalation); Gateway multi-turn abort map `BTreeMap<u64, ActiveForegroundTurn>`.
6. **Layer 5 — Foreground Ecosystem Annotations & Multi-Stream CLI**:
   - Effect annotations for `extensions/memory`, `extensions/scheduler`, and `extensions/mcp` (`read_only_hint` auto-mapping + per-tool overrides); multi-`turn_id` correlation/rendering in `apps/cli` (`om ask`, `om chat`).

## Plan

1. **Layer 0** *(completed)*: Pure `proto` contracts & resource pattern engine, `lease.rs` deduplication, registration validation, `arbiter_model` + `ForegroundConcurrencyConfig`/`Patch` wiring across `kernel`/`server`/`cli`, workspace alignment, and governance baseline.
2. **Layer 1** *(completed)*: Canonical squashed `0001_initial.sql` (`foreground_commits`), atomic `EventStore` commit ledger across SQLite & InMemory, pinned `ForegroundHistorySnapshot`, upper-bounded `load_uncompacted_events`, `BeforeInferParams.trigger_parts`, and idempotent crash recovery.
3. **Layer 2** *(completed)*: `capability::staging`, effect-aware `execute_batch` + `ImmediateBarrier` + `execute_staged_action`, all 9 built-in `CapabilityEffect` annotations, pure in-memory `SpeculativeTrajectory`, unified `TurnHost`/`run_turn`, `turn_start_id` deletion, and immediate live `ForegroundDriver` cutover.
4. **Layer 3**: `CompactFootprint` + Tier-1 structural filter + Tier-2 `Oracle` arbiter (`agent-native-surface` prompt).
5. **Layer 4**: `TrajectoryCoordinator` replacing serial `ForegroundDriver` + multi-turn `Gateway`.
6. **Layer 5**: `memory` / `scheduler` / `mcp` effect declarations + multi-stream `om ask` / `om chat` + status transition to `Implemented`.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo test --doc --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Layer 0 protocol contracts & unit tests: [crates/proto/src/capability.rs](../../crates/proto/src/capability.rs), [crates/proto/src/event.rs](../../crates/proto/src/event.rs), [crates/proto/src/store.rs](../../crates/proto/src/store.rs), [crates/proto/src/runtime.rs](../../crates/proto/src/runtime.rs), [crates/proto/tests/unit/capability.rs](../../crates/proto/tests/unit/capability.rs), [crates/proto/tests/unit/event.rs](../../crates/proto/tests/unit/event.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs)
- Layer 0 kernel deduplication, registration validation, config wiring & tests: [crates/kernel/src/capability/lease.rs](../../crates/kernel/src/capability/lease.rs), [crates/kernel/src/capability/registry.rs](../../crates/kernel/src/capability/registry.rs), [crates/kernel/src/runtime/config.rs](../../crates/kernel/src/runtime/config.rs), [crates/kernel/src/kernel.rs](../../crates/kernel/src/kernel.rs), [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/kernel/tests/integration/capability.rs](../../crates/kernel/tests/integration/capability.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- Layer 0 server & CLI surface alignment: [apps/server/src/config/schema.rs](../../apps/server/src/config/schema.rs), [apps/server/src/config/validate.rs](../../apps/server/src/config/validate.rs), [apps/server/src/env.rs](../../apps/server/src/env.rs), [apps/server/tests/unit/config.rs](../../apps/server/tests/unit/config.rs), [apps/cli/src/cli/config.rs](../../apps/cli/src/cli/config.rs), [apps/cli/src/cli/ui/runtime.rs](../../apps/cli/src/cli/ui/runtime.rs), [apps/cli/tests/unit/stream_and_commands.rs](../../apps/cli/tests/unit/stream_and_commands.rs)
- Layer 1 versioned commit ledger, squashed canonical SQLite schema & snapshots: [crates/kernel/src/store.rs](../../crates/kernel/src/store.rs), [crates/storage/src/sqlite/migrations/sql/0001_initial.sql](../../crates/storage/src/sqlite/migrations/sql/0001_initial.sql), [crates/storage/src/sqlite/event.rs](../../crates/storage/src/sqlite/event.rs), [crates/storage/src/in_memory/event.rs](../../crates/storage/src/in_memory/event.rs), [crates/storage/tests/integration/conformance/event_store.rs](../../crates/storage/tests/integration/conformance/event_store.rs), [crates/kernel/src/hook/runner.rs](../../crates/kernel/src/hook/runner.rs), [crates/kernel/src/gateway/data.rs](../../crates/kernel/src/gateway/data.rs)
- Layer 2 trajectory sandbox, staging, built-in effects, unified `run_turn` & live `ForegroundDriver` cutover: [crates/kernel/src/capability/staging.rs](../../crates/kernel/src/capability/staging.rs), [crates/kernel/src/capability/executor.rs](../../crates/kernel/src/capability/executor.rs), [crates/kernel/src/builtins.rs](../../crates/kernel/src/builtins.rs), [crates/kernel/src/capability/offload.rs](../../crates/kernel/src/capability/offload.rs), [crates/kernel/src/foreground/trajectory.rs](../../crates/kernel/src/foreground/trajectory.rs), [crates/kernel/src/foreground/context.rs](../../crates/kernel/src/foreground/context.rs), [crates/kernel/src/foreground/compactor.rs](../../crates/kernel/src/foreground/compactor.rs), [crates/kernel/src/foreground/driver.rs](../../crates/kernel/src/foreground/driver.rs), [crates/kernel/src/runtime/turn.rs](../../crates/kernel/src/runtime/turn.rs), [crates/kernel/tests/unit/trajectory.rs](../../crates/kernel/tests/unit/trajectory.rs), [crates/kernel/tests/integration/capability.rs](../../crates/kernel/tests/integration/capability.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- Layers 3–5 evidence: pending subsequent layer commits.
