# Pure microkernel execution engine and boundaries (`crates/kernel`)

Artifact-Version: 1
Status: Implemented

## Intent

Implement O-Machine's pure Rust microkernel (`crates/kernel`) across its strictly acyclic subdomains (`store` & `telemetry` & `oracle` <- `capability` <- `runtime` <- `bot` <- `gateway` <- `foreground` <- `kernel`) with zero database or HTTP vendor SDK coupling, unified `PriorityInbox` + `run_turn` execution across Foreground and specialist `Bot`s, three-timeline isolation, and KV-cache-aligned 4-zone context compaction.

Non-goals: concrete database/object-storage backends (`crates/storage`), LLM vendor HTTP clients (`crates/oracle`), or OS socket servers (`crates/gateway`).

## Contract

1. **Foundational primitives & four orthogonal persistence boundaries (`cancel`, `clock`, `error`, `store`, `telemetry`, `oracle`)**:
   - `CancelToken` encapsulates `tokio-util` behind opaque `Send + Sync` futures, adds RAII `CancelGuard`, and provides deterministic cancellation-first `run_until_cancelled`.
   - `Clock` (`SystemClock` with lock-free monotonic `AtomicI64` floor + `ManualClock`) stamps microkernel timestamps while elapsed timeouts use monotonic `Instant`.
   - `EventStore` partitions `Event` rows across `Timeline::{Foreground, Bot, Channel}`; `BotStore` persists `BotRecord` (`BotStatus`, `compacted_through_id`, `compacted_summary`, `anchor`, `total_usage`) with `Running`-first `list_roster` and keyset-paginated `query`; `StateStore` provides atomic JSON `compare_and_set` (`compare_and_set_typed`); `BlobStore` enforces TOCTOU-safe TTL `sweep_expired` and `pin`-before-`append` on permanent `Foreground` and `Channel` streams.
   - Dual-tier observability pairs lock-free `RuntimeMetrics` (`active_bots`, `completed_bot_runs_total`, `preempted_steps_total`, 5 disjoint token registers) with `Telemetry` (`Usage`, `Metrics`, `Trace`) and metered `InferCaller`.
2. **Stage-1 `CapabilityRegistry`, ordered `Resource` leases, and long-horizon guardrails (`capability`)**:
   - `CapabilityRegistry` mounts `CapabilityGroup`s under Stage-1 `CapabilityExposure` gates (`Foreground | Bot | Both`), exposes `bot_group_claims()` (`Zone 0B`) and `bot_group_instructions()` (`Zone B0C`), enforces lexicographical `Resource` leases, tracks remote node `epoch`s, and rejects cross-tier unauthorized calls before execution.
   - `Heartbeat` lazy sliding `capability_idle_timeout`, optional `RunBudget` (`max_duration_ms`, `max_tokens`, `max_cost_usd` — zero `max_steps` cliffs), two-stage `StuckDetector` (`Healthy` / `Warn` / `Abort`), UTF-8-safe `BlobStore` offloading, and `execute_batch` guarantee 1:1 `call_id` -> `CapabilityResult` pairing.
3. **Unified `PriorityInbox`, `run_turn` loop, alignment, and `ContextHook` (`runtime`)**:
   - `PriorityInbox` (`Urgent > High > Normal > Low`) and `run_turn` (`TurnHost`) drive both Foreground and every `Bot` identically: `Priority::Urgent` triggers `PreemptStep` (cancelling only `step_cancel`, pairing/committing partial step, draining `Urgent`, and continuing the turn), `High / Normal / Low` queue cleanly until the current step finishes, and `Cancel / stop / close / shutdown` trigger `AbortTurn` (`turn_abort`).
   - `align_context_items`, `select_foreground_cut`, `select_bot_cut`, `trim_context_for_overflow`, `StaticSlot`, and quota-bounded `ContextHook` / `DynamicInjector` preserve `Zone 0` static prefix caching across Claude, OpenAI, and Gemini.
4. **Stateful specialist `BotPool`, three-plane `Gateway`, and singleton `ForegroundDriver` (`bot`, `gateway`, `foreground`, `kernel`)**:
   - `BotPool` manages persistent `Bot`s (`spawn`, `deliver`, `stop`, `close`, `query`, `recover`), `0ms` non-blocking `talk` (`EventKind::User` role, `max_bot_hops` guard, zero `final_response` auto-echo), 64-slot `Running`-first roster snapshots, and step-synchronous single-summary compaction re-inserting deterministic `BotRecord.anchor` whenever `anchor.event_id <= compacted_through_id`.
   - `Gateway` verifies SHA-256 bearer tokens in constant time, persists crash-recoverable `PendingChannelInput`s for `Timeline::Channel`, reserves reliable `DataSession` slots (`RESERVED_RELIABLE_SLOTS`) alongside orthogonal `StreamFrame` broadcasts, and routes `bot.*` / `event.list` / `state.*` / `token.*` Control Plane RPCs.
   - `ForegroundDriver` speaks to humans 100% via built-in `send(target, parts)`, coordinates `Bot`s via `spawn` / `talk` / `stop` / `close` / `query_bots`, and runs single-flight post-turn async compaction stored at `StateStore["kernel:foreground:compaction"]`.

## Plan

1. Implement foundational substrate (`cancel`, `clock`, `error`, `store`, `telemetry`, `oracle`) and `capability`.
2. Implement unified `runtime` (`inbox`, `align`, `hook`, `turn`) shared by Foreground and `Bot`s.
3. Implement `bot`, `gateway`, `foreground`, and top-level `Kernel` (`KernelConfig { default_model, bot_model, ... }`) plus modular unit and integration suites.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Microkernel crate root, assembly, and foundational substrate: [crates/kernel/src/lib.rs](../../crates/kernel/src/lib.rs), [crates/kernel/src/kernel.rs](../../crates/kernel/src/kernel.rs), [crates/kernel/src/cancel.rs](../../crates/kernel/src/cancel.rs), [crates/kernel/src/clock.rs](../../crates/kernel/src/clock.rs), [crates/kernel/src/error.rs](../../crates/kernel/src/error.rs), [crates/kernel/src/store.rs](../../crates/kernel/src/store.rs), [crates/kernel/src/telemetry.rs](../../crates/kernel/src/telemetry.rs), [crates/kernel/src/oracle.rs](../../crates/kernel/src/oracle.rs)
- Stage-1 capability groups, leases, guardrails, offload, and batch executor: [crates/kernel/src/capability/mod.rs](../../crates/kernel/src/capability/mod.rs), [crates/kernel/src/capability/lease.rs](../../crates/kernel/src/capability/lease.rs), [crates/kernel/src/capability/guard.rs](../../crates/kernel/src/capability/guard.rs), [crates/kernel/src/capability/offload.rs](../../crates/kernel/src/capability/offload.rs), [crates/kernel/src/capability/registry.rs](../../crates/kernel/src/capability/registry.rs), [crates/kernel/src/capability/executor.rs](../../crates/kernel/src/capability/executor.rs)
- Unified `PriorityInbox`, `run_turn` state machine, alignment, and `ContextHook`: [crates/kernel/src/runtime/mod.rs](../../crates/kernel/src/runtime/mod.rs), [crates/kernel/src/runtime/inbox.rs](../../crates/kernel/src/runtime/inbox.rs), [crates/kernel/src/runtime/align.rs](../../crates/kernel/src/runtime/align.rs), [crates/kernel/src/runtime/hook.rs](../../crates/kernel/src/runtime/hook.rs), [crates/kernel/src/runtime/turn.rs](../../crates/kernel/src/runtime/turn.rs)
- Specialist `BotPool`, three-plane `Gateway`, and `ForegroundDriver`: [crates/kernel/src/bot/mod.rs](../../crates/kernel/src/bot/mod.rs), [crates/kernel/src/bot/context.rs](../../crates/kernel/src/bot/context.rs), [crates/kernel/src/bot/compactor.rs](../../crates/kernel/src/bot/compactor.rs), [crates/kernel/src/bot/pool.rs](../../crates/kernel/src/bot/pool.rs), [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/kernel/src/gateway/auth.rs](../../crates/kernel/src/gateway/auth.rs), [crates/kernel/src/gateway/session.rs](../../crates/kernel/src/gateway/session.rs), [crates/kernel/src/gateway/control.rs](../../crates/kernel/src/gateway/control.rs), [crates/kernel/src/foreground/mod.rs](../../crates/kernel/src/foreground/mod.rs), [crates/kernel/src/foreground/compactor.rs](../../crates/kernel/src/foreground/compactor.rs), [crates/kernel/src/foreground/context.rs](../../crates/kernel/src/foreground/context.rs), [crates/kernel/src/foreground/builtins.rs](../../crates/kernel/src/foreground/builtins.rs), [crates/kernel/src/foreground/driver.rs](../../crates/kernel/src/foreground/driver.rs)
- Modular unit suite: [crates/kernel/tests/unit/main.rs](../../crates/kernel/tests/unit/main.rs), [crates/kernel/tests/unit/align.rs](../../crates/kernel/tests/unit/align.rs), [crates/kernel/tests/unit/cancel.rs](../../crates/kernel/tests/unit/cancel.rs), [crates/kernel/tests/unit/clock.rs](../../crates/kernel/tests/unit/clock.rs), [crates/kernel/tests/unit/error.rs](../../crates/kernel/tests/unit/error.rs), [crates/kernel/tests/unit/guard.rs](../../crates/kernel/tests/unit/guard.rs), [crates/kernel/tests/unit/hook.rs](../../crates/kernel/tests/unit/hook.rs), [crates/kernel/tests/unit/inbox.rs](../../crates/kernel/tests/unit/inbox.rs), [crates/kernel/tests/unit/lease.rs](../../crates/kernel/tests/unit/lease.rs), [crates/kernel/tests/unit/oracle.rs](../../crates/kernel/tests/unit/oracle.rs), [crates/kernel/tests/unit/telemetry.rs](../../crates/kernel/tests/unit/telemetry.rs)
- Modular integration suite: [crates/kernel/tests/integration/main.rs](../../crates/kernel/tests/integration/main.rs), [crates/kernel/tests/integration/bot_lifecycle.rs](../../crates/kernel/tests/integration/bot_lifecycle.rs), [crates/kernel/tests/integration/capability.rs](../../crates/kernel/tests/integration/capability.rs), [crates/kernel/tests/integration/compaction.rs](../../crates/kernel/tests/integration/compaction.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs), [crates/kernel/tests/integration/observability.rs](../../crates/kernel/tests/integration/observability.rs), [crates/kernel/tests/integration/turn_loop.rs](../../crates/kernel/tests/integration/turn_loop.rs)
