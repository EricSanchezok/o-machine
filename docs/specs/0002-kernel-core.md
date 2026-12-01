# Pure microkernel execution engine and boundaries (`crates/kernel`)

Artifact-Version: 1
Status: Implemented

## Intent

Implement O-Machine's complete pure Rust microkernel (`crates/kernel`) across its five acyclic subdomains (`store`, `telemetry`, `oracle`, `worker`, `engine`) with zero database or HTTP vendor SDK coupling.

Non-goals: concrete database/object-storage backends (`crates/storage`), LLM vendor HTTP clients (`crates/oracle`), or OS socket servers (`crates/gateway`).

## Contract

1. **Acyclic subdomain boundaries (`store`, `telemetry`, `oracle`)**:
   - `EventStore`, `StateStore`, `BlobStore`, `Telemetry`, and `Oracle` match the v1.0 architecture contracts.
   - `Oracle::infer` borrows `InferRequest<'_>` and takes a higher-ranked `&DeltaHandler<'_>` (`for<'d> Fn(InferDelta<'d>)`) plus `&CancelToken`, always returning `InferOutcome { turn, usage, interrupted }` so cancelled turns preserve `Usage` accounting.
2. **Deadlock-free leases, capability registry, and `WorkerPool` (`worker`)**:
   - `LeaseManager` interpolates `{param}` lock templates against `args`, deduplicates and sorts `Resource { scope, key }` keys in total `Ord` order, acquires leases atomically (reentrant per `JobId`, cancellable without partial leaks), and force-releases scoped leases on node disconnect.
   - `CapabilityRegistry` maintains Copy-on-Write `Arc<[CapabilitySpec]>` snapshots, stamps authenticated `scope` on remote registrations, tracks monotonic `connection_epoch`s so stale disconnects never clobber reconnected sessions, resolves `InvokeResult` idempotently by `call_id`, and honors `InterruptPolicy::{Cancel, Detach, Atomic}`.
   - `WorkerPool` bounds concurrency via semaphore, persists `SubTask` trajectories to `Timeline::Job(job_id)` without pinning intermediate blobs, drains `steer` mailboxes between steps, offloads oversized `Part::Text` results (`> max_inline_result_bytes`) to `BlobStore` on valid UTF-8 char boundaries, enforces step/timeout limits, and registers active jobs in `StateStore` (`kernel:job:running:<id>`) for restart convergence.
3. **Priority preemption, isomorphic turn loop, built-ins, and `Gateway` (`engine`)**:
   - `InterruptQueue` enforces `Urgent > High > Normal > Low`, immediately preempts active foreground turns on `Urgent` input or matching-source `Cancel`, coalesces consecutive same-`SourceId` inputs, and isolates distinct `SourceId`s across turns.
   - Foreground and `SubTask` share one multi-step turn loop; `Timeline::Main` strictly pins referenced `BlobId`s prior to `EventStore::append`, skips empty interrupted turns, and persists non-empty interrupted prefixes with `interrupted = true`.
   - Foreground mounts only built-in `dispatch` (with adaptive inline wait before background promotion), `steer`, `cancel`, `send`, and `read_blob`; `SubTask` mounts external capabilities plus `read_blob`.
   - `Gateway` enforces token-to-`SourceId` plane permissions, deduplicates `ClientFrame::Send` idempotently with `ServerFrame::Ack`, scopes `Sync` by `SourceId`, and delivers transient `Stream` frames via non-blocking bounded channels.

## Plan

1. Add `crates/kernel` to root `Cargo.toml` with minimal dependencies (`proto`, `tokio`, `tokio-util`, `async-trait`, `thiserror`).
2. Implement `error`, `cancel`, `store`, `telemetry`, `oracle`, `worker` (`lease`, `registry`, `runner`, `pool`), and `engine` (`queue`, `builtins`, `gateway`, `Kernel`).
3. Verify all concurrency, preemption, lock-ordering, offloading, and recovery invariants in `crates/kernel/tests/kernel_flow.rs`.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Microkernel crate root and foundational primitives: [crates/kernel/src/lib.rs](../../crates/kernel/src/lib.rs), [crates/kernel/src/cancel.rs](../../crates/kernel/src/cancel.rs), [crates/kernel/src/error.rs](../../crates/kernel/src/error.rs)
- Subdomain boundaries: [crates/kernel/src/store.rs](../../crates/kernel/src/store.rs), [crates/kernel/src/telemetry.rs](../../crates/kernel/src/telemetry.rs), [crates/kernel/src/oracle.rs](../../crates/kernel/src/oracle.rs)
- Worker leases, capability registry, isomorphic runner, and pool: [crates/kernel/src/worker/lease.rs](../../crates/kernel/src/worker/lease.rs), [crates/kernel/src/worker/registry.rs](../../crates/kernel/src/worker/registry.rs), [crates/kernel/src/worker/runner.rs](../../crates/kernel/src/worker/runner.rs), [crates/kernel/src/worker/pool.rs](../../crates/kernel/src/worker/pool.rs)
- Engine queue, built-ins, gateway, and runtime: [crates/kernel/src/engine/queue.rs](../../crates/kernel/src/engine/queue.rs), [crates/kernel/src/engine/builtins.rs](../../crates/kernel/src/engine/builtins.rs), [crates/kernel/src/engine/gateway.rs](../../crates/kernel/src/engine/gateway.rs), [crates/kernel/src/engine/mod.rs](../../crates/kernel/src/engine/mod.rs)
- End-to-end concurrency and failure-mode verification suite: [crates/kernel/tests/kernel_flow.rs](../../crates/kernel/tests/kernel_flow.rs)
