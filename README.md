<div align="center">

# O-Machine

**Cloud-authoritative, headless Rust microkernel for a continuous personal AI agent**

[![CI](https://github.com/EricSanchezok/o-machine/actions/workflows/ci.yml/badge.svg)](https://github.com/EricSanchezok/o-machine/actions/workflows/ci.yml)
[![License: MPL 2.0](https://img.shields.io/badge/License-MPL_2.0-brightgreen.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Language-Rust-orange.svg)](docs/architecture.md)

[Architecture](docs/architecture.md) · [Decision Log](docs/decisions/README.md) · [Testing Policy](docs/testing.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)

</div>

---

## Overview

**O-Machine** takes its name from Alan Turing's 1939 **Oracle Machine (`o-machine`)** — a minimal, deterministic state machine operating over an unbounded tape that consults an external oracle when reasoning or external action is required, records every outcome onto the tape, and continues running indefinitely.

Unlike session-scoped local coding harnesses or frontend-heavy avatar frameworks, O-Machine focuses strictly on the **cloud-authoritative microkernel, protocol contracts, and execution invariants** needed to sustain a single continuous personal AI instance across CLI, IM channels, realtime voice pipelines, and remote device nodes over years of operation.

---

## Core Design Pillars

1. **Single Authoritative Tape & Point-to-Point Routing**
   Cloud `EventStore` persists both the **main timeline** (`Timeline::Main`) and isolated **background job timelines** (`Timeline::Job`) in a single immutable table for 100% deterministic auditability and replay. External surfaces follow an SMS-like point-to-point channel model: replies and live streams route strictly to the originating `Source`, and reconnecting clients sync only their own `SourceId` slice while sharing one unified cognitive memory.
2. **Mechanism in Kernel, Policy Outside**
   `EventStore` records immutable cognitive and action facts; `ContextHook` projects transient per-step `Context` inputs against the target `ModelSpec`; `StateStore` holds derived KV state and hot-reloadable configuration; content-addressed `BlobStore` manages multimodal assets and offloaded oversized tool outputs; `Telemetry` records non-blocking `Usage` billing and operational diagnostics. Memory extraction, rolling summaries, approval gates, and schedulers live cleanly outside the kernel.
3. **Single-Core Foreground + Parallel Isomorphic Workers**
   Foreground and background `SubTask` workers execute the exact same multi-step inference-and-capability loop. Foreground mounts only five lightweight built-in capabilities (`dispatch`, `steer`, `cancel`, `send`, `read_blob`) so user attention stays instantaneously streamable and preemptible, while `WorkerPool` runs external capabilities and flat single-layer `SubTask` jobs concurrently under deadlock-free lexicographical `Resource` leases.
4. **Orthogonal Three-Plane Gateway & Universal Capabilities**
   `Gateway` enforces handshake token authentication and `SourceId` binding across three orthogonal planes (**Data**, **Control**, and **Capability**). Local tools, MCP servers, skills, peripheral schedulers, and outbound remote device nodes (desktop CUA, screen capture, shell, low-latency adapters) integrate uniformly as `Capability` providers.

---

## Architecture & Module DAG

O-Machine separates pure wire/domain data contracts (`proto`) from five strictly acyclic `kernel` subdomains, built bottom-up in topological order without throwaway scaffolding:

```mermaid
flowchart TB
    subgraph L1["External Surfaces, Peripherals & Remote Nodes"]
        direction LR
        S1["CLI / IM Channels / Schedulers & Webhooks"]
        S2["Pluggable Surfaces · Mobile / Desktop / Web"]
        S3["Realtime Voice & Reflex Adapters"]
        S4["Remote Device Nodes & Plugins"]
    end

    subgraph L2["Cloud Microkernel (Single Authoritative Instance)"]
        direction TB
        GW["Gateway · Token Auth ｜ Data Plane ｜ Control Plane ｜ Capability Plane"]
        subgraph CORE["Isomorphic Execution Core"]
            direction LR
            FG["Engine / Foreground · Priority InterruptQueue · dispatch / steer / cancel / send / read_blob"]
            WP["WorkerPool · Concurrent Capability & Flat SubTask Execution"]
            FG -- "dispatch / steer / cancel" --> WP
            WP -- "JobFinished Interrupt" --> FG
        end
        subgraph INFRA["Persistence, Leases & Observability"]
            direction LR
            ST[("EventStore (Main + Job Tapes) · StateStore · BlobStore")]
            RG["CapabilityRegistry & Total-Order Resource Leases"]
            TL["Telemetry · Non-Blocking Usage & Diagnostics"]
        end

        GW <== "Stream & Event" ==> FG
        GW -. "RPC & Raw BlobData" .-> INFRA
        GW <== "Register / Invoke / Cancel" ==> RG
        FG <--> ST
        WP <--> ST
        WP <--> RG
        CORE -. "Enqueue" .-> TL
    end

    subgraph L3["External Oracles & Cloud Ecosystem"]
        direction LR
        OR["Oracle · Multi-Model Routing, Zero-Copy Streaming & Failover"]
        EC["Cloud Capabilities · MCP / Skills / Plugins"]
    end

    L1 <==> GW
    CORE <==> OR
    OR -. "Failover Traces" .-> TL
    RG <==> EC
```

### Target Repository Layout

The monorepo is partitioned into four orthogonal zones (`crates/`, `extensions/`, `apps/`, `deploy/`) to keep the Rust microkernel pure while supporting multi-language surfaces, pluggable capability packs, and cross-platform distribution:

```text
o-machine/
├── crates/                 # Pure Rust core libraries & infrastructure drivers
│   ├── proto/              # Zero-dependency serializable contracts (event, capability, wire)
│   ├── kernel/             # Pure microkernel (traits, scheduler, leases, 5 built-in primitives)
│   ├── store-pg/           # PostgreSQL & object-storage persistence (Event, State, Blob, Telemetry)
│   ├── oracle/             # Multi-vendor LLM routing, SSE streaming & deterministic failover
│   └── gateway/            # Three-plane network transport (WS, raw BlobData streams, token auth)
├── extensions/             # First-party pluggable hooks, capability packs & channel bridges
│   ├── memory/             # Default ContextHook & asynchronous rolling compaction
│   ├── scheduler/          # Persistent cron & reminder component
│   ├── mcp/                # Standard MCP server host adapter
│   ├── channels/           # Messaging bridges (Feishu, webhooks, etc.)
│   └── device/             # Device node capabilities (shell, fs, screen, CUA)
├── apps/                   # Shippable executables & multi-platform client surfaces
│   ├── server/             # Cloud authoritative daemon
│   ├── cli/                # Cross-platform terminal client
│   ├── node/               # Cross-platform remote device node daemon
│   ├── voice/              # Full-duplex realtime voice adapter
│   └── web · desktop · mobile  # Multi-platform visual & companion surfaces
├── deploy/                 # Docker stacks, system service units & cross-platform installers
├── docs/                   # Architecture map, testing policy, specs, MADR decision log, postmortems
└── scripts/                # Deterministic repository governance gates
```

---

## Documentation & Governance

This repository uses an agent-native progressive governance baseline. Every architectural contract, risk-boundary specification, and durable decision has a single canonical home:

- **[docs/architecture.md](docs/architecture.md)** — Authoritative module map, communication planes, engineering invariants, and extension seams.
- **[docs/decisions/](docs/decisions/README.md)** — MADR architectural and process decision log (starting with [0004 — O-Machine v1.0 microkernel baseline](docs/decisions/0004-microkernel-v1-baseline.md)).
- **[docs/testing.md](docs/testing.md)** — Risk-driven testing policy, evidence rules, and target Rust/PostgreSQL test topology.
- **[docs/development.md](docs/development.md)** — Contributor prerequisites, daily workflow, and source-attribution rules.
- **[AGENTS.md](AGENTS.md)** — Standing repository instructions and resident governance skill router.

Run the deterministic repository verification gates locally (requires Node.js >= 18):

```sh
node scripts/run-gates.mjs
```

---

## License

Licensed under the **[Mozilla Public License 2.0 (MPL-2.0)](LICENSE)**. Modifications to MPL-licensed files in this repository must be made available under MPL-2.0, while external capabilities, plugins, and adapters integrating across O-Machine's boundaries may use their own licenses.
