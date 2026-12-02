# Architecture

This document is the ordered map of the repository: composition, modules, seams, and extension points. Read it before changing structure. Per-module detail lives in the owning module's documentation; durable decision rationale lives in [docs/decisions/](../docs/decisions/).

## Overview

**O-Machine** takes its name from Alan Turing's 1939 *Oracle Machine* (`o-machine`): a deterministic state machine operating over an unbounded tape that consults an external oracle for reasoning or action, records every outcome back onto the tape, and continues running indefinitely.

O-Machine is designed as a cloud-authoritative, headless Rust microkernel for a continuous personal AI agent governed by four architectural principles:

1. **Single authoritative tape with point-to-point channel routing**: Cloud `EventStore` persists both the **main timeline** (`Timeline::Main`, `job_id = None`) and isolated **background job timelines** (`Timeline::Job(job_id)`, `job_id = Some(id)`) in one immutable table for 100% auditability and replay. External surfaces follow point-to-point channel routing: replies and streams target the originating `Source`, and reconnecting clients incrementally sync only their own `SourceId` slice without cross-device broadcast noise.
2. **Orthogonal separation of facts, context, state, blobs, and telemetry**: `EventStore` records immutable cognitive and action facts (`EventKind`: `User`, `Assistant`, `CapabilityResult`); `Context` is a transient per-step model input projected by `ContextHook` against the target `ModelSpec`; derived KV state and hot-reloadable configuration live in `StateStore`; content-addressed multimodal payloads and offloaded large tool outputs live in `BlobStore`; non-blocking `Usage` accounting and operational traces flow into `Telemetry`.
3. **Single-core foreground + parallel isomorphic workers**: User attention forms a single foreground timeline sharing the exact same multi-step inference-and-capability loop as background `SubTask` workers. Foreground mounts only five lightweight built-in capabilities (`dispatch`, `steer`, `cancel`, `send`, `read_blob`) so it remains instantaneously streamable and preemptible, while `WorkerPool` executes external capabilities and flat single-layer `SubTask` jobs concurrently.
4. **Unified three-plane gateway and universal capability boundary**: `Gateway` enforces handshake token authentication and `SourceId` binding across three orthogonal planes (**Data**, **Control**, and **Capability**). Every MCP tool, skill, plugin, remote device node, and peripheral scheduler/webhook integrates through these planes and `Capability` without bloating the microkernel.

## Target repository layout and acyclic dependency DAG

The repository is organized into four orthogonal top-level zones (`crates/`, `extensions/`, `apps/`, `deploy/`) so the pure Rust microkernel stays free of heavy infrastructure or multi-language frontend dependencies as the project grows (directories are created on demand as each component lands, never as empty placeholders):

```text
o-machine/
├── crates/                 # Pure Rust core libraries and feature-gated backend adapters
│   ├── proto/              # Zero-dependency serializable contracts (event, capability, wire)
│   ├── kernel/             # Pure microkernel (5 subdomains: store, telemetry, oracle, worker, engine; zero DB/HTTP deps)
│   ├── storage/            # Persistence backends gated by Cargo features (memory/, postgres/, sqlite/, fs/, s3/)
│   ├── oracle/             # Multi-vendor LLM routing, SSE streaming assembly, and deterministic failover
│   └── gateway/            # Three-plane network transport adapter (WebSocket, raw BlobData HTTP streams)
├── extensions/             # First-party pluggable extensions and standard capability packs
│   ├── memory/             # Default ContextHook (sliding window, async rolling compaction, memory extraction)
│   ├── scheduler/          # Persistent cron & reminder component (schedule capabilities + StateStore)
│   ├── mcp/                # Standard MCP server host adapter
│   ├── channels/           # Messaging channel bridges (Feishu, webhooks, etc.)
│   └── device/             # Standard device node capabilities (shell, fs, screen, CUA)
├── apps/                   # Shippable multi-platform executables and client surfaces (multi-language)
│   ├── server/             # Cloud authoritative daemon assembling kernel + drivers + cloud extensions
│   ├── cli/                # Cross-platform terminal client
│   ├── node/               # Cross-platform lightweight device node daemon (outbound Capability Plane)
│   ├── voice/              # Full-duplex realtime voice bridge (e.g. LiveKit / Pipecat)
│   ├── web/                # Web console and Timeline::Job audit inspector (TypeScript)
│   ├── desktop/            # Native desktop shell / companion overlay (macOS / Windows / Linux)
│   └── mobile/             # Mobile client and pocket node (iOS / Android)
├── deploy/                 # Multi-platform packaging, installers, and deployment manifests
│   ├── docker/             # Cloud container images and Compose stacks
│   ├── installers/         # Cross-platform install scripts, Homebrew formulae, .deb/.rpm/.pkg configs
│   └── services/           # System service templates (Linux systemd / macOS launchd)
├── docs/                   # Architecture map, testing policy, specs, MADR decisions, postmortems
└── scripts/                # Deterministic repository governance gates
```

Within the core domain (`proto` and the five logical subdomains of `kernel`), dependencies form a strict one-way DAG built bottom-up without cyclic references:

```mermaid
flowchart LR
    EXT["Surfaces / Peripherals / Remote Nodes"] --> PROTO["proto · Pure Data Contracts"]
    STORE["kernel::store · Persistence"] --> PROTO
    TEL["kernel::telemetry · Usage & Diagnostics"] --> PROTO

    ORC["kernel::oracle · Context & Streaming Inference"] --> STORE
    ORC --> TEL

    WRK["kernel::worker · Capabilities / Ordered Leases / Pool"] --> ORC
    WRK --> STORE
    WRK --> TEL

    ENG["kernel::engine · Interrupts / Hooks / Gateway / Kernel"] --> WRK
    ENG --> ORC
    ENG --> STORE
    ENG --> TEL
```

## Communication planes and runtime seams

| Plane | Transport | Responsibility | Target boundary |
|---|---|---|---|
| **Data Plane** | Full-duplex persistent stream | Idempotent input (`Send` + `Ack`), scoped `Cancel`, per-`SourceId` paginated `Sync`; non-blocking per-connection delivery of transient `Stream` previews and committed main-timeline `Event` facts | `EventStore`, `Engine` |
| **Control Plane** | Stateless RPC + raw binary stream | Hot configuration updates, direct background job dispatch, `Timeline::Job` audit queries, `Usage` analytics, and zero-base64 `BlobData` binary upload/download | `StateStore`, `BlobStore`, `EventStore`, `CapabilityRegistry`, `WorkerPool`, `Telemetry` |
| **Capability Plane** | Outbound reverse persistent stream | Heartbeat-monitored remote nodes and plugins dynamically registering `CapabilitySpec` (with `scope` overwritten by `Gateway`), receiving `Invoke` / `Cancel`, emitting `InvokeProgress` liveness signals, and releasing leases on disconnect | `CapabilityRegistry` |

## Reliability and performance invariants

1. **Zero-copy streaming, anti-HoL session headroom, and loss-free cancellation accounting**: Tool-call JSON fragment assembly and reasoning signatures stay encapsulated inside `Oracle::infer`, emitting borrowed `InferDelta<'_>` slices with zero per-token heap allocation and borrowing `InferRequest<'_>` across multi-step loops without `O(N²)` `Context` cloning. `DataSession` reserves dedicated channel headroom for authoritative frames (`Ack`, `Event`, `Sync`, `StreamFrame::Error`, `StreamFrame::End`) so transient `Text`/`Reasoning` token bursts never starve committed events or block upstream `Cancel` reads. Mid-stream `CancelToken` preemption returns `InferOutcome { finish_reason: FinishReason::Cancelled, usage, .. }` so partial token consumption is always recorded, while `FinishReason::MaxTokens` tool-call truncations are intercepted before any mutilated capability arguments can execute.
2. **Deterministic pre-output failover**: `Oracle` automatically fails over across configured fallback models on pre-first-delta connection timeouts, HTTP 429, or 5xx errors (re-adapting `ModelSpec` MIME capabilities), and strictly aborts without cross-model text splicing once any delta has been emitted.
3. **Partial-index timeline isolation and atomic idempotency**: `EventStore::append` deduplicates external inputs in one database round-trip via a partial unique index on `(source_id, idempotency_key) WHERE idempotency_key IS NOT NULL`, while partial indexes on `WHERE job_id IS NULL` and `WHERE job_id IS NOT NULL` keep main-timeline projection and `Sync` `O(limit)` regardless of background `SubTask` step volume.
4. **Oversized output offloading, range reads, and TOCTOU-safe `BlobStore` lifecycle**: Tool outputs exceeding the inline byte threshold are automatically stored in content-addressed (SHA-256) `BlobStore` as ephemeral blobs and replaced in `CapabilityResult` with a preview plus `BlobId` for `O(limit)` `read_blob` inspection via `head` + `get_range`. Deduplicated `put` refreshes ephemeral touch timestamps so concurrent `sweep_expired` GC never races `Timeline::Main` `pin`-before-`append`, while `Timeline::Job` intermediate screenshots and logs expire cleanly via TTL.
5. **Deadlock-free total-order `Resource` leases, 1:1 `call_id` pairing, and long-horizon guardrails**: `WorkerPool` resolves `(scope, lock)` into `Resource` keys, sorts them in deterministic lexicographical order, and acquires leases atomically per invocation; node disconnect immediately frees held leases and fails in-flight calls (except `InterruptPolicy::Detach`). Concurrent capability batches guarantee strict 1:1 `call_id` -> `CapabilityResult` pairing (zero orphaned `tool_use` blocks on cancel, panic, or budget abort). Long-horizon tasks run without arbitrary low step cliffs via lazy `Heartbeat` sliding `capability_idle_timeout` (`InvokeContext::heartbeat` / `CapabilityOutbound::InvokeProgress`), two-stage warn-before-abort `StuckDetector`, and optional per-job `JobBudget` (`max_steps`, `max_duration_ms`, `max_tokens`, `max_cost_usd`). Active jobs register lightweight entries in `StateStore` so unexpected kernel restarts surface explicit interruption notices rather than silent loss.
6. **Hot-path isolation, turn-aligned context self-healing, and turn-level fault isolation**: `Telemetry::record` enqueues synchronously in memory for asynchronous batch persistence; `Gateway` verifies SHA-256-hashed bearer tokens in constant time with `StateStore` hot-reload; `DefaultContextHook` enforces `User`-aligned turn boundaries, 1:1 `tool_use`/`tool_result` pairing, and cancelled-input suppression while `Kernel::step` automatically sheds oldest turn groups on `ContextOverflow`; and `Kernel::run` isolates single-turn inference errors from daemon and `WorkerPool` lifecycles.

## Extension points

- **`Capability` (`kernel::worker`)**: Universal execution seam for local tools, MCP servers, and remote device nodes; supports optional policy wrappers (such as human approval gates over `Part::Data`) without wire or kernel changes.
- **`ContextHook` (`kernel::engine`)**: Pluggable context assembly seam projecting `Timeline::Main`, `StateStore`, and `RuntimeView` into `Context`.
- **`Oracle` (`kernel::oracle`)**: Pluggable multi-vendor LLM routing, streaming protocol adaptation, and multimodal fallback seam.
- **`EventStore` / `StateStore` / `BlobStore` / `Telemetry` / `Clock` (`kernel::store`, `kernel::telemetry`, `kernel::Clock`)**: Pluggable persistence, dual-tier observability, and monotonic wall-clock (`SystemClock` / `ManualClock`) boundaries.

## Conventions

- New behavior goes on documented extension points; a decision record is required when a core-flow change chooses among meaningful alternatives.
- Explicit > implicit at boundaries: defaulting is an explicit step in the owning implementation, never a hidden fallback.
- Registrations are effects: every contribution goes through the owning registry and cleans up leases and registrations deterministically on teardown.
- Cross-boundary identifiers (`SourceId`, `BlobId`, `JobId`) and timeline selectors (`Timeline<'_>`) carry explicit domain types at module seams.
- Public crate surfaces expose only canonical domain contracts (`pub(crate)` by default for internal mechanisms) and follow the workspace naming and upstream-downstream sync rules in [docs/development.md](development.md#naming-and-contract-alignment).

## Change procedure

1. Trace the current owners of the flow you change.
2. For a risk-boundary change, obtain an Approved spec in [docs/specs/](../docs/specs/).
3. Record durable design choices in [docs/decisions/](../docs/decisions/) when genuine alternatives exist.
4. Update this document and the owning module docs in the same change.
5. Run `node scripts/run-gates.mjs` and relevant crate tests; commit verified progress promptly in atomic commits.
