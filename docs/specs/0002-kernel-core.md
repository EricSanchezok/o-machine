# Pure microkernel execution engine and boundaries (`crates/kernel`)

Artifact-Version: 1
Status: Implemented

## Intent

Implement O-Machine's complete pure Rust microkernel (`crates/kernel`) across its five acyclic subdomains (`store`, `telemetry`, `oracle`, `worker`, `engine`) with zero database or HTTP vendor SDK coupling, unified metered execution/observability primitives, and 1:1 contract alignment with the v1.0 architecture baseline.

Non-goals: concrete database/object-storage backends (`crates/storage`), LLM vendor HTTP clients (`crates/oracle`), or OS socket servers (`crates/gateway`).

## Contract

1. **Foundational primitives & acyclic substrate boundaries (`cancel`, `clock`, `error`, `store`, `telemetry`, `oracle`)**:
   - `CancelToken` encapsulates `tokio-util` behind opaque `Send + Sync` futures, adds RAII `CancelGuard` (`drop_guard` / `into_drop_guard` / `disarm`) for scope-safe cancellation, and provides deterministic cancellation-first `run_until_cancelled`.
   - `Clock` (`SystemClock` with lock-free monotonic `AtomicI64` floor against NTP backward skew + `ManualClock` for zero-sleep virtual-time testing) stamps all microkernel timestamps while elapsed durations strictly use monotonic `Instant`.
   - `KernelError` pairs pure value semantics (`Clone + PartialEq + Eq`) with classified `StoreErrorKind` (`Unavailable`, `Conflict`, `Serialization`, `Internal`), `OracleErrorKind` (`RateLimited`, `Timeout`, `Unavailable`, `ContextOverflow`, `AuthFailed`, `InvalidRequest`, `StreamInterrupted`), `CapabilityTimeout`, and machine-actionable `code()`, `is_retryable()`, and `is_context_overflow()` predicates.
   - `EventStore`, `StateStore` (with structural JSON `compare_and_set` plus typed JSON helpers `dyn StateStore::{get_typed, set_typed, compare_and_set_typed}`), `BlobStore` (`BlobMeta`, `head`, `O(limit)` `get_range`, and TOCTOU-safe `sweep_expired`), `Telemetry`, and `Oracle` match the v1.0 architecture contracts 1:1.
   - Dual-tier observability pairs 1ns lock-free in-memory `RuntimeMetrics` (`MetricsSnapshot` covering all 5 disjoint prompt/output/cache/reasoning token counters) with timestamped historical `TelemetryEntry::{Usage, Metrics, Trace}` (`Usage` carrying `ttft_ms` and `NaN`-sanitized cost aggregation), cold-path async queries `Telemetry::{query_metrics, summarize_usage, query_traces}`, and graceful shutdown `Telemetry::flush`.
   - `Oracle::infer` returns normalized `FinishReason` (`Stop`, `ToolCalls`, `MaxTokens`, `ContentFilter`, `Cancelled`) alongside `ModelSpec` (`max_context_tokens`, `max_output_tokens`, `supports_mime`), while `GenerateRequest<'a>` and internal `InferCaller` (`Kernel::{generate, generate_text}`) validate non-empty `items`, reject `MaxTokens`-truncated tool calls before execution, trace provider failures automatically, and guarantee every LLM invocation records `TelemetryEntry::Usage` and updates `RuntimeMetrics`.
2. **Deadlock-free leases, capability registry, long-horizon guardrails, unified `turn` primitives, and `WorkerPool` (`worker`)**:
   - Ordered `Resource { scope, key }` leases interpolate `{param}` lock templates against `args`, deduplicate and sort in total `Ord` order, acquire atomically per unique `invocation_id` (with zero same-job lock bypass), update `active_leases` gauges, and force-release scoped leases on node disconnect.
   - `CapabilityRegistry` maintains Copy-on-Write `Arc<[CapabilitySpec]>` snapshots, stamps authenticated `scope` on remote `CapabilitySession` registrations, tracks monotonic `connection_epoch`s so stale disconnects never clobber reconnected sessions, propagates `CapabilityOutbound::InvokeProgress` heartbeats to active calls, cleans up cancelled/completed calls via RAII guards, resolves multi-part `InvokeResult` idempotently by `call_id`, and honors `InterruptPolicy::{Cancel, Detach, Atomic}`.
   - `worker/guard.rs` implements Netty-style lazy `Heartbeat` (`AtomicU64` elapsed-ns `run_with_idle_timeout`), optional per-job `JobBudget` (`max_steps`, `max_duration_ms`, `max_tokens`, `max_cost_usd`) with `BudgetTracker`, and two-stage `StuckDetector` (`Healthy` / `Warn` / `Abort` across identical streaks and 2-cycle ping-pong oscillations).
   - `worker/offload.rs` and `worker/turn.rs` centralize resilient UTF-8-safe oversized `BlobStore` offloading (degrading gracefully to inline preview on transient store failure), panic-isolated `execute_capability` (starting `capability_idle_timeout` strictly after lease acquisition), and `execute_turn` (concurrent `JoinSet` batch execution with strict 1:1 `call_id` -> `CapabilityResult` pairing so cancelled or budget-aborted batches never leave orphaned `tool_use` blocks).
   - `WorkerPool` bounds concurrency via semaphore, supervises spawned workers against panics (`"worker.job_panicked"`), records full `Assistant(call)` + `CapabilityResult` sub-tape audit events on `Timeline::Job(job_id)` for both `SubTask` and direct `Capability` jobs without pinning intermediate blobs, drains `steer` mailboxes between steps, provides graceful `drain()` on shutdown, and registers active jobs in `StateStore` (`kernel:job:running:<id>`) for restart convergence.
3. **Priority preemption, built-ins, `Gateway`, periodic sampler, and `Kernel` (`engine`)**:
   - `InterruptQueue` enforces `Urgent > High > Normal > Low`, atomically activates foreground `CancelToken` preemption on `begin_turn`, immediately preempts active foreground turns on `Urgent` input or matching-source `Cancel`, coalesces consecutive same-`SourceId` inputs, and isolates distinct `SourceId`s across turns.
   - `ContextHook::build(&self, ctx, events, state, view)` projects `Context` before each Foreground turn; `Kernel` exposes its canonical `Arc` subsystem fields (`clock`, `events`, `state`, `blobs`, `oracle`, `telemetry`, `metrics`, `hooks`, `capabilities`, `workers`, `gateway`, `inbox`) plus `with_clock`, `generate`, `generate_text`, `sample_metrics`, `sweep_expired_blobs`, and background periodic metrics sampling + shutdown `telemetry.flush()` in `Kernel::run`.
   - Foreground mounts only built-in `dispatch` (with adaptive inline wait before background promotion), `steer`, `cancel`, `send`, and `read_blob`; `SubTask` mounts external capabilities plus `read_blob`.
   - `Gateway` enforces `TokenPolicy` plane permissions across `DataSession` and `CapabilitySession`, deduplicates `ClientFrame::Send` idempotently with `ServerFrame::Ack`, scopes `Sync` by `SourceId`, tracks non-blocking `Stream` backpressure drops, and exposes Control Plane `"status"`, `"metrics.series"`, `"usage.summary"`, `"trace.list"`, `"blob.head"`, and `"state.cas"` with structured `{ "code", "message", "retryable" }` error payloads.

## Plan

1. Add `crates/kernel` to root `Cargo.toml` with minimal dependencies (`proto`, `tokio`, `tokio-util`, `async-trait`, `thiserror`).
2. Implement foundational primitives (`cancel`, `clock`, `error`) and the five public subdomains (`store`, `telemetry`, `oracle`, `worker`, `engine`) keeping internal execution mechanisms strictly `pub(crate)`.
3. Verify all foundational primitives, concurrency, preemption, lock-ordering, offloading, single-shot metering, backpressure, and historical curve query invariants in `crates/kernel/tests/unit/` and `crates/kernel/tests/integration/`.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Microkernel crate root and foundational primitives: [crates/kernel/src/lib.rs](../../crates/kernel/src/lib.rs), [crates/kernel/src/cancel.rs](../../crates/kernel/src/cancel.rs), [crates/kernel/src/clock.rs](../../crates/kernel/src/clock.rs), [crates/kernel/src/error.rs](../../crates/kernel/src/error.rs)
- Subdomain boundaries and dual-tier observability: [crates/kernel/src/store.rs](../../crates/kernel/src/store.rs), [crates/kernel/src/telemetry.rs](../../crates/kernel/src/telemetry.rs), [crates/kernel/src/oracle.rs](../../crates/kernel/src/oracle.rs)
- Worker guardrails, offload, leases, capability registry, unified turn/capability execution, and pool: [crates/kernel/src/worker/mod.rs](../../crates/kernel/src/worker/mod.rs), [crates/kernel/src/worker/guard.rs](../../crates/kernel/src/worker/guard.rs), [crates/kernel/src/worker/offload.rs](../../crates/kernel/src/worker/offload.rs), [crates/kernel/src/worker/lease.rs](../../crates/kernel/src/worker/lease.rs), [crates/kernel/src/worker/registry.rs](../../crates/kernel/src/worker/registry.rs), [crates/kernel/src/worker/turn.rs](../../crates/kernel/src/worker/turn.rs), [crates/kernel/src/worker/pool.rs](../../crates/kernel/src/worker/pool.rs)
- Engine queue, built-ins, gateway, and `Kernel` runtime: [crates/kernel/src/engine/mod.rs](../../crates/kernel/src/engine/mod.rs), [crates/kernel/src/engine/queue.rs](../../crates/kernel/src/engine/queue.rs), [crates/kernel/src/engine/builtins.rs](../../crates/kernel/src/engine/builtins.rs), [crates/kernel/src/engine/gateway.rs](../../crates/kernel/src/engine/gateway.rs)
- Modular unit suite (`cancel`, `clock`, `error`, `guard`, `lease`, `oracle`, `queue`, `telemetry`): [crates/kernel/tests/unit/main.rs](../../crates/kernel/tests/unit/main.rs), [crates/kernel/tests/unit/cancel.rs](../../crates/kernel/tests/unit/cancel.rs), [crates/kernel/tests/unit/clock.rs](../../crates/kernel/tests/unit/clock.rs), [crates/kernel/tests/unit/error.rs](../../crates/kernel/tests/unit/error.rs), [crates/kernel/tests/unit/guard.rs](../../crates/kernel/tests/unit/guard.rs), [crates/kernel/tests/unit/lease.rs](../../crates/kernel/tests/unit/lease.rs), [crates/kernel/tests/unit/oracle.rs](../../crates/kernel/tests/unit/oracle.rs), [crates/kernel/tests/unit/queue.rs](../../crates/kernel/tests/unit/queue.rs), [crates/kernel/tests/unit/telemetry.rs](../../crates/kernel/tests/unit/telemetry.rs)
- Modular end-to-end concurrency, observability, and failure-mode integration suite: [crates/kernel/tests/integration/main.rs](../../crates/kernel/tests/integration/main.rs), [crates/kernel/tests/integration/dispatch.rs](../../crates/kernel/tests/integration/dispatch.rs), [crates/kernel/tests/integration/preemption.rs](../../crates/kernel/tests/integration/preemption.rs), [crates/kernel/tests/integration/capability.rs](../../crates/kernel/tests/integration/capability.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs), [crates/kernel/tests/integration/observability.rs](../../crates/kernel/tests/integration/observability.rs)
