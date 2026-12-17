<div align="center">

<img src="docs/assets/o-machine-icon.png" alt="O-Machine" width="112" />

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

## Quick Install (AI Agents & Humans)

- **Let your AI coding agent install & configure O-Machine** (Claude Code, Codex, Cursor, Antigravity, Gemini CLI): paste [INSTALL_PROMPT.md](INSTALL_PROMPT.md) (or ask your agent to follow `https://raw.githubusercontent.com/EricSanchezok/o-machine/main/INSTALL_PROMPT.md`).
- **Claude Code plugin marketplace**:

```text
/plugin marketplace add EricSanchezok/o-machine
/plugin install o-machine
```

- **Zero-toolchain binary install + local agent skills sync** (Linux & Apple Silicon macOS, SHA-256 verified):

```sh
curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh \
  | sh -s -- --prerelease --sync-skills
```

- **Keep `om` and synced agent skills current**:

```sh
om update --check
om update
om agent-skills status
```

- **Homie Desktop App** (macOS Apple Silicon `.dmg` / `.app.tar.gz`, Windows `-setup.exe`, Linux `.deb` / `.AppImage`, with bundled `oms-ext-workspace` sidecar and SHA-256 / SLSA provenance): download from [GitHub Releases](https://github.com/EricSanchezok/o-machine/releases) — see [apps/homie/README.md](apps/homie/README.md) for platform install notes (including macOS first-launch Gatekeeper guidance for unsigned builds).

See [deploy/README.md](deploy/README.md) for Docker Compose Auto-HTTPS VPS deployment (`deploy/setup.sh`) and SLSA provenance verification.

---

## Core Design Pillars

1. **Three-Timeline Isolation, Independent Per-Device Channels & 100% Explicit Speaking**
   Cloud `EventStore` partitions immutable facts into three strictly disjoint streams: `Timeline::Foreground` (singleton internal consciousness and tool steps), `Timeline::Bot(bot_id)` (each specialist `Bot`'s isolated trajectory), and `Timeline::Channel(source_id)` (independent per-device user-visible conversations — no cross-device chat mirroring). Foreground speaks to humans **100% explicitly via `send(target, parts)`**, while `DataServerFrame::Stream` broadcasts orthogonal live-mind telemetry.
2. **Concurrent Foreground `TrajectoryCoordinator` & Unified `run_turn` Engine**
   Foreground and every specialist `Bot` share the same four-tier `PriorityInbox` (`Urgent > High > Normal > Low`) and `run_turn` loop. Specialist `Bot`s execute single-lane (`High / Normal / Low` queue cleanly until step completion), while Foreground executes isolated speculative trajectories via `TrajectoryCoordinator` ([ADR 0030](docs/decisions/0030-concurrent-foreground-trajectory-execution.md)): algebraic `CapabilityEffect` (`ReadOnly` / `Deferrable` / `Immediate` fail-closed default) stages deferrable side effects in private buffers, two-tier semantic commutativity arbitration (`D_arr` / `D_val` on `arbiter_model`) enables concurrent commits and KV-cache-preserving append-only coalescing, and exclusive serialization leases (`L`) guard `Immediate` barriers, starvation-free $r_{\max}$ retries, and atomic `commit_foreground` ledger commits while `Urgent` barge-ins retain preemption authority. Long-horizon runs are guarded uniformly by sliding `Heartbeat` watchdogs and two-stage `StuckDetector` with zero arbitrary `max_steps` cliffs.
3. **Stateful Specialist `Bot`s, Unified `BotPolicy` Scoping & Non-Blocking `talk` Mesh**
   Domain-specific and multi-step execution lives in persistent `Bot`s (`BotStore`, `BotPool`) that sleep at zero RAM cost while `Idle`, wake in `0ms` on incoming `talk(to, message, priority?)` (`EventKind::User` role, zero auto-echo loops), mount capabilities, `BeforeInfer` hooks, static slots, and `Skill`s through declarative four-way `BotPolicy` layers (`patch_bot` / `bot.patch`), and maintain KV-cache-aligned 4-zone contexts with deterministic `BotRecord.anchor` compaction.
4. **Three-Plane Gateway, Unified `ExtensionPlane` & Cloud-Authoritative `Skill`s**
   `Gateway` enforces constant-time SHA-256 token authentication across **Data**, **Control** (stateless RPCs including host `oracle.*`, inter-extension `<namespace>.*` RPCs, `signal.{emit,list}`, raw zero-Base64 `BlobData`, and non-exclusive `WS /v1/signal` multi-window streaming), and **Extension** (`WS /v1/extension` serving `5 Upcalls × 9 Syscalls`) planes. Hot-pluggable out-of-process extensions (`extensions/mcp`, `extensions/workspace`) and remote device nodes register `CapabilityGroup`s (`Foreground | Bot | Both`, `<group>__<tool>` encoding) under deadlock-free lexicographical `Resource` leases alongside Git-style content-addressed `Skill`s (`SkillRegistry`).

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
        GW["Gateway · SHA-256 Auth ｜ Data Plane ｜ Control Plane (+ WS /v1/signal) ｜ Extension Plane"]
        subgraph CORE["Unified PriorityInbox + run_turn Core"]
            direction LR
            FG["Foreground · Singleton Mind · TrajectoryCoordinator + CommutativityArbiter · spawn / patch_bot / talk / stop / close / query_bots / send / read_blob"]
            BP["BotPool · Stateful Specialist Bots · BotPolicy + CapabilityGroups + read_skill / talk / query_bots / read_blob"]
            FG <== "0ms talk (PriorityInbox)" ==> BP
        end
        subgraph INFRA["Orthogonal Persistence, Registries & Observability"]
            direction LR
            ST[("EventStore · BotStore · StateStore · BlobStore · SecretStore")]
            RG["CapabilityRegistry · SkillRegistry · HookRegistry · SignalBus"]
            TL["Telemetry · Lock-Free RuntimeMetrics & Disjoint Usage"]
        end

        GW <== "Channel Send / Sync / Stream" ==> FG
        GW -. "Control RPC, Raw BlobData & WS /v1/signal" .-> INFRA
        GW <== "WS /v1/extension (5 Upcalls × 9 Syscalls)" ==> RG
        FG <--> ST
        BP <--> ST
        BP <--> RG
        CORE -. "Record" .-> TL
    end

    subgraph L3["External Oracles & Hot-Pluggable Extensions"]
        direction LR
        OR["Oracle · default_model / bot_model / utility_model / arbiter_model · OracleHost · Zero-Copy Streaming"]
        EC["Out-of-Process Extensions · Memory / Scheduler / Todo / MCP / Workspace / Browser / Realtime / Embodied"]
    end

    L1 <==> GW
    CORE <==> OR
    RG <==> EC
```

### Target Repository Layout

```text
o-machine/
├── crates/                 # Pure Rust core libraries & feature-gated backend adapters
│   ├── proto/              # Zero-dependency serializable contracts (id, permissions, identity, pairing, capability, policy, skill, event, hook, signal, extension, oracle, control, wire)
│   ├── kernel/             # Pure microkernel (store/telemetry/oracle <- hook/signal/skill <- capability <- runtime <- bot <- foreground <- gateway)
│   ├── storage/            # Feature-gated persistence backends (in_memory, sqlite, fs, sqlite-fs) & AEAD FsSecretStore
│   ├── oracle/             # Multi-vendor LLM routing, SSE streaming, models.dev catalog & deterministic failover
│   ├── gateway/            # Pure symmetric HTTP/WS transport server & low-level zero-kernel client (`WireCodec`, Data / Control / Signal / Extension)
│   ├── host/               # Feature-split leaf host-OS primitives (atomic 0600 fs, env descriptors, TUI/QR, bundles, process draining)
│   └── sdk/                # Unified official zero-kernel SDK (`client`, `ext`, `ext-daemon`, `ext-cli`)
├── extensions/             # Hot-pluggable out-of-process extensions (`memory`, `scheduler`, `todo`, `mcp`, `workspace`, `browser`, `realtime`, `embodied`)
├── apps/                   # Shippable executables & client surfaces (`server` / `oms`, `cli` / `om`, `homie` Tauri v2 desktop companion, future `node` / `mobile`)
├── skills/                 # External AI coding-agent skills embedded into `om` (`omachine-shared`, `omachine-setup`, `omachine-ops`)
├── deploy/                 # Docker stacks, system service units & cross-platform installers
├── docs/                   # Architecture map, roadmap, testing policy, specs, MADR decision log, postmortems, brand assets (`docs/assets/`)
└── scripts/                # Deterministic repository governance gates, release/icon generators
```

---

## Documentation & Governance

Every architectural contract, risk-boundary specification, and durable decision has a single canonical home:

- **[docs/architecture.md](docs/architecture.md)** — Authoritative module map, communication planes, engineering invariants, and extension seams.
- **[docs/roadmap.md](docs/roadmap.md)** — Phased release milestones and four-layer zero-downtime migration ownership.
- **[docs/decisions/](docs/decisions/README.md)** — MADR architectural and process decision log (see [0005 — Unified `run_turn` runtime](docs/decisions/0005-unified-runtime-and-bot-architecture.md), [0008 — Unified `ExtensionPlane`](docs/decisions/0008-extension-plane-and-hot-plug-architecture.md), [0010 — Per-device channels and `OracleHost`](docs/decisions/0010-remote-oracle-readonly-observe-and-channel-isolation.md), [0011 — Unified `Signal` Bus and Inter-Extension Pub/Sub](docs/decisions/0011-unified-signal-bus-and-inter-extension-pubsub.md), and [0030 — Concurrent Foreground Trajectory Execution](docs/decisions/0030-concurrent-foreground-trajectory-execution.md)).
- **[docs/testing.md](docs/testing.md)** — Risk-driven testing policy, evidence rules, and Rust test topology.
- **[docs/development.md](docs/development.md)** — Contributor prerequisites, daily workflow, naming alignment, multi-contributor release governance ([ADR 0029](docs/decisions/0029-multi-contributor-release-and-supply-chain-pipeline.md)), and source-attribution rules.
- **[deploy/README.md](deploy/README.md)** — Zero-toolchain `om` client installation (`deploy/install.sh`), cloud Docker/Auto-HTTPS deployment, release channels (`:latest` vs `:edge`), and SLSA provenance verification.
- **[CHANGELOG.md](CHANGELOG.md)** — Release history and upgrade notes.
- **[AGENTS.md](AGENTS.md)** — Standing repository instructions and resident governance skill router.

Run the deterministic repository verification gates locally (requires Node.js >= 18):

```sh
node scripts/run-gates.mjs
```

---

## License

Licensed under the **[Mozilla Public License 2.0 (MPL-2.0)](LICENSE)**. Modifications to MPL-licensed files in this repository must be made available under MPL-2.0, while external capabilities, plugins, and adapters integrating across O-Machine's boundaries may use their own licenses.
