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

1. **Three-Timeline Isolation & 100% Explicit Speaking**
   Cloud `EventStore` partitions immutable facts into three strictly disjoint streams: `Timeline::Foreground` (singleton internal consciousness and tool steps), `Timeline::Bot(bot_id)` (each specialist `Bot`'s isolated trajectory), and `Timeline::Channel(source_id)` (external user-visible channel conversations). Foreground speaks to humans **100% explicitly via `send(target, parts)`**, while `ServerFrame::Stream` broadcasts orthogonal live-mind telemetry.
2. **Unified `PriorityInbox` & Isomorphic `run_turn` Engine**
   Foreground and every specialist `Bot` run on the exact same four-tier `PriorityInbox` (`Urgent > High > Normal > Low`) and `run_turn` loop. `Urgent` barge-ins preempt only the active step (`PreemptStep`) and continue seamlessly; `High / Normal / Low` messages queue cleanly until the current step completes; long-horizon runs are guarded by sliding `Heartbeat` watchdogs and two-stage `StuckDetector` with zero arbitrary `max_steps` cliffs.
3. **Stateful Specialist `Bot`s & Non-Blocking `talk` Mesh**
   Domain-specific and multi-step execution lives in persistent `Bot`s (`BotStore`, `BotPool`) that sleep at zero RAM cost while `Idle`, wake in `0ms` on incoming `talk(to, message, priority?)` (`EventKind::User` role, zero auto-echo loops), and maintain KV-cache-aligned 4-zone contexts with deterministic `BotRecord.anchor` compaction.
4. **Three-Plane Gateway & MCP-Aligned `CapabilityGroup` Isolation**
   `Gateway` enforces constant-time SHA-256 token authentication across **Data**, **Control**, and **Capability** planes. Local plugins, MCP `2025-11-25` servers, and remote device nodes register `CapabilityGroup`s (`Foreground | Bot | Both`, `<group>__<tool>` encoding) under deadlock-free lexicographical `Resource` leases.

---

## Architecture & Module DAG

O-Machine separates pure wire/domain data contracts (`proto`) from strictly acyclic `kernel` subdomains, built bottom-up without cyclic coupling:

```mermaid
flowchart TB
    subgraph L1["External Surfaces, Peripherals & Remote Nodes"]
        direction LR
        S1["CLI / IM Channels / Schedulers & Webhooks"]
        S2["Pluggable Surfaces · Mobile / Desktop / Web"]
        S3["Realtime Voice & Barge-In Adapters"]
        S4["Remote Device Nodes & MCP Servers"]
    end

    subgraph L2["Cloud Microkernel (Single Authoritative Instance)"]
        direction TB
        GW["Gateway · SHA-256 Auth ｜ Data Plane ｜ Control Plane ｜ Capability Plane"]
        subgraph CORE["Unified PriorityInbox + run_turn Core"]
            direction LR
            FG["Foreground · Singleton Mind · spawn / talk / stop / close / query_bots / send / read_blob"]
            BP["BotPool · Stateful Specialist Bots · External CapabilityGroups + talk / query_bots / read_blob"]
            FG <== "0ms talk (PriorityInbox)" ==> BP
        end
        subgraph INFRA["Orthogonal Persistence, Leases & Observability"]
            direction LR
            ST[("EventStore (Foreground / Bot / Channel) · BotStore · StateStore · BlobStore")]
            RG["CapabilityRegistry · Exposure Gates & Ordered Resource Leases"]
            TL["Telemetry · Lock-Free RuntimeMetrics & Disjoint Usage"]
        end

        GW <== "Channel Send / Sync / Stream" ==> FG
        GW -. "Control RPC & Raw BlobData" .-> INFRA
        GW <== "RegisterCapabilityGroups / Invoke" ==> RG
        FG <--> ST
        BP <--> ST
        BP <--> RG
        CORE -. "Record" .-> TL
    end

    subgraph L3["External Oracles & Cloud Ecosystem"]
        direction LR
        OR["Oracle · default_model & bot_model · Zero-Copy Streaming"]
        EC["CapabilityGroups · MCP 2025-11-25 / Plugins"]
    end

    L1 <==> GW
    CORE <==> OR
    RG <==> EC
```

### Target Repository Layout

```text
o-machine/
├── crates/                 # Pure Rust core libraries & feature-gated backend adapters
│   ├── proto/              # Zero-dependency serializable contracts (id, capability, event, wire)
│   ├── kernel/             # Pure microkernel (store/telemetry/oracle <- capability <- runtime <- bot <- gateway <- foreground)
│   ├── storage/            # Persistence backends via Cargo features (memory, postgres, sqlite, fs, s3)
│   ├── oracle/             # Multi-vendor LLM routing, SSE streaming & deterministic failover
│   └── gateway/            # Three-plane network transport adapter (WS, raw BlobData streams)
├── extensions/             # First-party pluggable hooks, capability packs & channel bridges
├── apps/                   # Shippable executables & multi-platform client surfaces
├── deploy/                 # Docker stacks, system service units & cross-platform installers
├── docs/                   # Architecture map, testing policy, specs, MADR decision log, postmortems
└── scripts/                # Deterministic repository governance gates
```

---

## Documentation & Governance

Every architectural contract, risk-boundary specification, and durable decision has a single canonical home:

- **[docs/architecture.md](docs/architecture.md)** — Authoritative module map, communication planes, engineering invariants, and extension seams.
- **[docs/decisions/](docs/decisions/README.md)** — MADR architectural and process decision log (see [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](docs/decisions/0005-unified-runtime-and-bot-architecture.md)).
- **[docs/testing.md](docs/testing.md)** — Risk-driven testing policy, evidence rules, and Rust test topology.
- **[docs/development.md](docs/development.md)** — Contributor prerequisites, daily workflow, and source-attribution rules.
- **[AGENTS.md](AGENTS.md)** — Standing repository instructions and resident governance skill router.

Run the deterministic repository verification gates locally (requires Node.js >= 18):

```sh
node scripts/run-gates.mjs
```

---

## License

Licensed under the **[Mozilla Public License 2.0 (MPL-2.0)](LICENSE)**. Modifications to MPL-licensed files in this repository must be made available under MPL-2.0, while external capabilities, plugins, and adapters integrating across O-Machine's boundaries may use their own licenses.
