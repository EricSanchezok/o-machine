# O-Machine v1.0 microkernel baseline

## Status

Superseded by [0005](0005-unified-runtime-and-bot-architecture.md)
Class: architecture

## Context and Problem Statement

Personal AI agents built as local repository harnesses lose continuity across devices and channels, whereas avatar-first or monolithic agent frameworks entangle UI rendering, memory heuristics, and tool execution inside tightly coupled loops. O-Machine needs a cloud-authoritative, headless Rust microkernel architecture capable of running continuously for years across CLI, IM channels, voice pipelines, and remote device nodes while staying small enough (~2,000–3,000 LoC core) for one engineer to fully own and audit.

## Decision Drivers

- Maintain a single cloud-authoritative source of truth with 100% deterministic auditability of all conversations, tool invocations, and background tasks without broadcasting unrelated channel history across devices.
- Keep foreground user interaction instantaneously streamable and preemptible while executing slow external tools and multi-step reasoning concurrently in isolation.
- Enforce a strictly acyclic module dependency graph (`proto` ← `store` & `telemetry` ← `oracle` ← `worker` ← `engine`) that supports bottom-up production implementation without throwaway MVP scaffolding.
- Prevent unbounded context blowups, resource deadlocks, weak-network duplicate execution, lost usage accounting on cancellation, and orphaned multimodal blobs.

## Considered Options

- **Option 1**: Single-table unified `EventStore` partitioned by `Timeline` (`Main` vs `Job`) + point-to-point `Source` routing + isomorphic foreground/`SubTask` loop + three-plane `Gateway` + content-addressed TTL/pin `BlobStore`.
- **Option 2**: Multi-device global broadcast tape storing only plain chat text in `EventStore`, keeping tool calls and `SubTask` scratchpads strictly in transient memory (or dumping unstructured traces into `Telemetry`).
- **Option 3**: Monolithic framework embedding hardcoded memory tiers, approval state machines, cron schedulers, and token-free sentence-splitting heuristics directly inside the kernel loop.

## Decision Outcome

Chosen option: **Option 1**, establishing the five-subdomain Rust microkernel architecture documented in [docs/architecture.md](../architecture.md):

- **Unified `EventStore` with `Timeline::Main` and `Timeline::Job`**: `EventKind` (`User`, `Assistant(AssistantTurn)`, `CapabilityResult`) unifies persisted events and LLM `Context` items (`Context { system, items }`), eliminating duplicate message enums while isolating main-timeline queries from background `SubTask` steps via PostgreSQL partial indexes.
- **Point-to-point channel routing**: `EventStore` preserves one unified memory timeline for `ContextHook`, while `Gateway` delivers `Stream` previews and committed `Event` frames point-to-point to the target `Source` and filters `Sync` by `SourceId`.
- **Isomorphic execution loop**: Foreground and single-layer `SubTask` workers share one internal inference-and-capability loop; Foreground mounts only built-in `dispatch`, `steer`, `cancel`, `send`, and `read_blob` capabilities, whereas `SubTask` mounts external capabilities plus `read_blob`.
- **Zero-copy streaming, failover, and storage invariants**: `Oracle::infer` borrows `InferRequest<'_>`, emits borrowed `InferDelta<'_>` slices, fails over only prior to the first emitted delta, and returns partial `Usage` on `CancelToken` preemption; `BlobStore` deduplicates by SHA-256, offloads oversized tool results, and pins only `Timeline::Main` blobs prior to `EventStore::append`; `WorkerPool` acquires `Resource` leases in total lexicographical order.

## Pros and Cons of the Options

### Option 1: Unified `Timeline` tape + point-to-point routing + isomorphic microkernel

- Good, because every foreground action and background `SubTask` step is 100% auditable and replayable in one database table without polluting foreground context or spamming unrelated devices.
- Good, because `Context` aligns 1:1 with provider APIs (top-level `system` plus `EventKind` sequence) with zero conversion overhead and zero `O(N²)` cloning across multi-step loops.
- Good, because cron schedulers, webhooks, memory compaction hooks, and human-approval wrappers remain clean peripheral extensions over `StateStore`, `Capability`, and `Part::Data`.
- Bad, because `EventStore` requires explicit partial indexes (`WHERE job_id IS NULL` and `WHERE job_id IS NOT NULL`) to keep main-timeline reads isolated from high-frequency `SubTask` writes.

### Option 2: Plain-text chat broadcast tape + ephemeral in-memory `SubTask` state

- Good, because fewer rows are written to `EventStore` during heavy background tasks.
- Bad, because Foreground loses record of its own `dispatch`/`cancel` calls and reasoning signatures across turns, `SubTask` execution becomes an unauditable black box on completion or crash, and broadcasting every event spams unrelated CLI/IM endpoints.

### Option 3: Policy-heavy kernel with embedded memory, cron, and sentence-splitting heuristics

- Good, because early vertical features require fewer external extensions.
- Bad, because punctuation/Markdown sentence-splitting heuristics fragment single replies into multiple `Event` rows, and baking policy state machines into the kernel violates the headless microkernel boundary.

## Links

- Alan M. Turing, "Systems of Logic Based on Ordinals," *Proceedings of the London Mathematical Society*, s2-45(1), 161–228 (1939): https://doi.org/10.1112/plms/s2-45.1.161
- Repository architecture map: [docs/architecture.md](../architecture.md)
