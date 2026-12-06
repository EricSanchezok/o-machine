# Architecture

This document is the ordered map of the repository: composition, modules, seams, and extension points. Read it before changing structure. Per-module detail lives in the owning module's documentation; durable decision rationale lives in [docs/decisions/](../docs/decisions/), and phased release milestones & migration boundaries live in [docs/roadmap.md](roadmap.md).

## Overview

**O-Machine** takes its name from Alan Turing's 1939 *Oracle Machine* (`o-machine`): a deterministic state machine operating over an unbounded tape that consults an external oracle for reasoning or action, records every outcome back onto the tape, and continues running indefinitely.

O-Machine is designed as a cloud-authoritative, headless Rust microkernel for a continuous personal AI agent governed by four architectural principles:

1. **Three-timeline event isolation & 100% explicit speaking**: `EventStore` partitions immutable facts into three strictly disjoint streams (`Timeline::Foreground` for Foreground's internal consciousness and tool steps, `Timeline::Bot(bot_id)` for each specialist `Bot`'s isolated trajectory, and `Timeline::Channel(source_id)` for external user-visible channel conversations). Foreground speaks to humans **100% explicitly via `send(target, parts)`** (never leaking internal thoughts or guessing reply channels), while `DataServerFrame::Stream` (`StreamFrame`) broadcasts orthogonal live-mind telemetry.
2. **Unified `PriorityInbox` + unified `run_turn` runtime**: Foreground and every specialist `Bot` run on the exact same four-tier `PriorityInbox` (`Urgent > High > Normal > Low`) and `run_turn` state machine. `Priority::Urgent` triggers `PreemptStep` (cancelling only the active step, pairing any cancelled tool calls, draining `Urgent` messages, and continuing the turn), `High / Normal / Low` queue cleanly until the current step finishes, and `Cancel / stop / close / shutdown` trigger `AbortTurn`. Neither tier imposes arbitrary `max_steps` cliffs; long-horizon execution is guarded uniformly by sliding `Heartbeat` idle watchdogs and two-stage `StuckDetector`.
3. **Stateful specialist `Bot`s, unified `BotPolicy` scoping & non-blocking `talk` mesh**: Heavy, domain-specific, or isolated-context work runs in persistent `Bot` clones (`BotStore`, `BotRecord` with optional `owner: Option<SourceId>`, `BotPolicy`, `BotPolicyLayer`, `BotPatch`, `BotStatus { Idle, Running, Failed, Cancelled, Closed }`) sleeping at zero RAM cost while `Idle`. Each `Bot` carries a pure-data `BotPolicy` (`layers: BTreeMap<String, BotPolicyLayer>` evaluated via logical `AND` across `capabilities`, `before_infer_hooks`, `static_slots`, and `skills` using one generic `PolicyRule<S>` and symmetrical `CapabilitySelector` / `HookSelector` / `SlotSelector` / `SkillSelector`, plus `in_roster` controlling Foreground roster visibility and failure alerts), updated symmetrically via `bot.patch` or Foreground-exclusive `patch_bot` (which merges `"mount"` layer dimensions without clobbering sibling fields or sibling layers). Foreground and `Bot`s communicate asynchronously in `0ms` via `talk(to, parts, priority?)` (always delivered as `EventKind::User` with `[from: ...]` attribution, never auto-echoing `final_response`).
4. **MCP-aligned `CapabilityGroup` Stage-1 isolation, cloud-authoritative `Skill`s & KV-cache-aligned 4-zone contexts**: Capabilities register in `CapabilityGroup` bundles (`Foreground | Bot | Both`, `<group>__<tool>` bijective encoding) and cloud-authoritative `Skill`s live in `SkillRegistry` (`StateStore["kernel:skill:<name>"]` + Git-style content-addressed `BlobStore` file trees). Foreground sees lightweight group `claim`s and `# Delegatable Bot Skills` (`- <name>: <description>`) in static `Zone 0B` without tool-schema bloat or Skill tools, while `Bot`s mount policy-filtered external tools, group `instructions`, and `# Available Skills` in static `Zone B0C` (with runtime `resolve_for_caller` and `BotPolicy::allows_skill` enforcement). Rolling compaction keeps `ctx.system` (`Zone 0`) strictly static and places summaries (`Zone 1`, plus `BotRecord.anchor` on `Bot`s) at `ctx.items` head to preserve prefix KV-caching across Anthropic, OpenAI, and Gemini.

## Target repository layout and acyclic dependency DAG

The repository is organized into four orthogonal top-level zones (`crates/`, `extensions/`, `apps/`, `deploy/`) so the pure Rust microkernel stays free of heavy infrastructure or multi-language frontend dependencies (directories are created on demand as each component lands, never as empty placeholders):

```text
o-machine/
├── crates/                 # Pure Rust core libraries and feature-gated backend adapters
│   ├── proto/              # Zero-dependency serializable contracts (id, permissions, identity[/verify], pairing, actor, cancel, capability, policy, skill, event, hook, observe, extension, telemetry, oracle, store, runtime, control, wire, compat)
│   ├── kernel/             # Pure microkernel (store/telemetry/oracle <- hook/observe/skill <- capability <- runtime <- bot <- gateway <- foreground)
│   ├── storage/            # Persistence backends gated by Cargo features (in_memory/, sqlite/, fs/, postgres/, s3/)
│   ├── oracle/             # Multi-vendor LLM routing, SSE streaming assembly, and deterministic failover
│   ├── gateway/            # Pure symmetric HTTP/WS transport layer (`server` feature + low-level `client` transport + extensible WireCodec)
│   ├── host/               # Feature-split leaf host-OS primitives (default: fs/env/ext constants; optional `tui`, `migrate`, `bundle`, `process`)
│   └── sdk/                # Unified official zero-kernel SDK (`client` default for apps/scripts, `ext` for bidirectional extensions/nodes, `ext-daemon` for `oms-ext-*`, `ext-cli` for `om-*`)
├── extensions/             # First-party pluggable extensions (Cargo package naming `om-ext-<id>`) and standard capability packs
│   ├── memory/             # Hook + Observe extensions (long-term recall, knowledge extraction)
│   ├── scheduler/          # Persistent cron & reminder component (schedule capabilities + StateStore)
│   ├── mcp/                # First-party hot-pluggable MCP 2025-11-25/2026 adapter extension (package `om-ext-mcp`, `extension.toml` + `oms-ext-mcp` + `om-mcp`, tools + SEP-2640 skills + headless OAuth 2.1, zero compile-time coupling to `oms`/`om`/`kernel`)
│   ├── workspace/          # First-party hot-pluggable workspace execution & binary blob-bridging extension (package `om-ext-workspace`, `extension.toml` + `oms-ext-workspace` + `om-workspace`, 4-tool Bot surface `exec`/`proc`/`pull_blob`/`push_blob`, Cloud Linux Sidecar Landlock + `oom_score_adj` hardening, zero compile-time coupling to `oms`/`om`/`kernel`)
│   ├── channels/           # Messaging channel bridges (Feishu, Telegram, webhooks, etc.)
│   └── device/             # Standard device node capabilities (shell, fs, screen, CUA)
├── apps/                   # Shippable multi-platform executables and client surfaces (multi-language)
│   ├── server/             # Cloud authoritative minimal headless daemon (binary `oms`, package `o-machine-server`, `~/.o-machine-server`, `0600` keystore + `FsSecretStore`, `ExtensionHost`, default `sqlite_fs` durability + `oms.lock`, startup peer QR pairing)
│   ├── cli/                # Cross-platform minimal zero-kernel terminal client & operator console (binary `om`, package `o-machine-cli`, `~/.o-machine`, streaming REPL, ask, `om ext` lifecycle + `om-<name>` external subcommand dispatch, `0600` token store)
│   ├── node/               # Cross-platform lightweight device node daemon (binary `omn`, outbound Extension Plane)
│   ├── voice/              # Full-duplex realtime voice bridge (e.g. LiveKit / Pipecat)
│   └── web · desktop · mobile  # Multi-platform visual & companion surfaces
├── deploy/                 # Multi-platform packaging, installers, and deployment manifests
├── docs/                   # Architecture map, testing policy, specs, MADR decisions, postmortems
└── scripts/                # Deterministic repository governance gates
```

Within `crates/proto` and `crates/kernel`, dependencies form a strict one-way DAG built bottom-up without cyclic references:

```mermaid
flowchart LR
    EXT["Surfaces / Peripherals / Remote Nodes"] --> PROTO["proto · Pure Data Contracts"]
    SUB["kernel::{store, telemetry, oracle}"] --> PROTO
    CAP["kernel::capability · Groups / Leases / Guards"] --> SUB
    RT["kernel::runtime · PriorityInbox / run_turn / Hook"] --> CAP
    BOT["kernel::bot · BotPool / 4-Zone Context / Anchor Compaction"] --> RT
    GW["kernel::gateway · SHA-256 Auth / Data + Control + Extension Planes"] --> BOT
    FG["kernel::foreground · Builtins / Async Compactor / Driver"] --> GW
    KRN["kernel::Kernel · Top-Level Assembly"] --> FG
```

## Communication planes and runtime seams

| Plane | Transport | Responsibility | Target boundary |
|---|---|---|---|
| **Data Plane** | Full-duplex persistent stream | Idempotent input (`Send` + `Ack`, default `Priority::High`, optional `Urgent` barge-in), scoped `Cancel` (`AbortTurn`), per-channel `Timeline::Channel` paginated `Sync`, point-to-point `Event` delivery from `send`, and orthogonal `StreamFrame` live-mind telemetry | `EventStore`, `StateStore`, `PriorityInbox`, `Gateway` |
| **Control Plane** | Stateless RPC + raw binary stream + non-exclusive read-only `WS /v1/observe` | Token management (`token.*`), cryptographic identity & signed profile updates (`identity.*`), single-use device pairing (`pair.*`), host extension lifecycle (`ext.*`), remote LLM provider / route / `models.dev` catalog / probe management (`oracle.*` backed by `StateStore` overlays and isolated AEAD `oracle.vault`), live runtime config & persona slots (`config.*`, `slot.*`), `Bot` inspection/control (`bot.*`), cloud-authoritative `Skill` catalog (`skill.*`), structured `status` (including online `control_namespaces`) and `capability.list` (including per-group `groups`), multi-timeline `event.list`, `StateStore` CAS (`state.*`), host `SecretStore` (`secret.*`), `timeline.*` / `inference.generate` Syscalls, time-series & aggregated `Usage`/`Metrics`/`Trace` analytics (`usage.list`, `usage.summary`, `metrics.series`, `trace.list`), extension-owned `<namespace>.*` RPCs, multi-window read-only `WS /v1/observe` live event/stream subscriptions with filter hot-swap, and zero-base64 `BlobData` upload/download | `StateStore`, `BlobStore`, `SecretStore`, `EventStore`, `BotPool`, `SkillRegistry`, `CapabilityRegistry`, `HookRegistry`, `ObserveBus`, `OracleHost`, `ExtensionHost`, `LocalIdentity`, `PairingStore`, `Telemetry`, `LiveConfig` |
| **Extension Plane** | Outbound reverse persistent stream (`WS /v1/extension`) | Unified single-track plane for both `oms`-supervised local extensions (ephemeral in-memory least-privilege tokens) and remote device nodes (`omn`), serving all 5 Upcalls (`Capability`, `Skill`, `Hook`, `Observe`, `Control`) guarded by monotonic `epoch`s and atomically torn down across all kernel registries on disconnect or token revocation | `CapabilityRegistry`, `SkillRegistry`, `HookRegistry`, `ObserveBus`, `ControlNamespace` |

## Reliability and performance invariants

1. **Zero-copy streaming, anti-HoL session headroom, and loss-free cancellation accounting**: `Oracle::infer` emits borrowed `InferDelta<'_>` slices and borrows `InferRequest<'_>` across multi-step loops. `DataSession` reserves `RESERVED_RELIABLE_SLOTS` strictly for reliable frames (`Ack`, `Event`, `Sync`, `StreamFrame::Error`, `StreamFrame::End`) so transient `Text`/`Reasoning` bursts never starve committed events. Mid-stream preemption records partial `Usage`, strips uncommitted tool calls, and rejects `FinishReason::MaxTokens`-truncated tool calls before execution.
2. **Three-timeline causal integrity and crash-durable channel ingestion**: `DataClientFrame::Send` derives authoritative `Source` (`id`, `kind`, and immutable `TokenPolicy.label`) from the authenticated `DataSession` while merging optional non-reserved per-message `meta`, writes user receipts to `Timeline::Channel(source_id)`, persists `PendingChannelInput` (`enqueued` CAS recovery) in `StateStore` (`kernel:channel:pending:*`) before enqueuing into Foreground's `PriorityInbox`, and sends `DataServerFrame::Ack` to the submitting `DataSession` strictly before broadcasting `DataServerFrame::Event` once enqueue succeeds—preventing self-echo races, spoofed sources, dropped labels, UI leaks, or lost idempotent retries under concurrent `InboxSaturated` while keeping `(Assistant(calls), CapabilityResult)` pairs intact across restarts.
3. **KV-cache-preserving 4-zone contexts, cursor-complete loading & three-tier overflow defense**: `ctx.system` (`Zone 0`) contains only static protocol, `claim`s / `Bot` identity + `instructions`, and sorted `StaticSlot`s so both `tools` and `Zone 0` stay prefix-cached across turns on Claude, OpenAI, and Gemini. Active history is paginated completely from `compacted_through_id` to `HEAD` (zero arbitrary `history_limit` silent truncation; newest-preserving `tail` OOM fuse only if compaction is disabled). Foreground compacts post-turn asynchronously on `default_model` via single-flight `compare_and_set_typed` at `StateStore["kernel:foreground:compaction"]`, and `Bot`s compact synchronously between steps on `bot_model` into `BotRecord.{compacted_through_id, compacted_summary}` while re-inserting `BotRecord.anchor` whenever `anchor.event_id <= compacted_through_id`. On unexpected `ContextOverflow`, `run_turn` executes Stage-1 same-model `emergency_compact` first before falling back to Stage-2 `trim_context_for_overflow` (multi-group or single-task atomic tool-step trimming).
4. **Oversized output offloading, range reads, and owner-pinned TOCTOU-safe `BlobStore` lifecycle**: Tool `Part::Text` and serialized `Part::Data` outputs exceeding `max_inline_result_bytes` offload to ephemeral `BlobStore` entries with head/tail previews and `BlobId` for `O(limit)` `read_blob` inspection (with `read_blob` exempt from recursive re-offloading). `BlobStore` tracks named pin owners (`pin`/`unpin`/`clear_pins`/`clear_pins_by_prefix`, refreshing `last_touched_at` grace timestamps when the final owner unpins): permanent `Foreground` and `Channel` streams enforce `pin("kernel:events", ...)`-before-`append`, durable cloud skills enforce `pin("kernel:skill:<name>", ...)`-before-`StateStore` write, ephemeral extension-mounted remote skills enforce epoch-scoped `pin("kernel:remote_skill:<source_id>:<epoch>", ...)` (reclaimed deterministically on disconnect and cold-boot `reload_from_state`), while unpinned ephemeral assets expire cleanly via `sweep_expired` and degrade gracefully to text placeholders on replay.
5. **Deadlock-free total-order `Resource` leases, unified `InterruptPolicy`, 1:1 `call_id` pairing, and behavioral guardrails**: `CapabilityRegistry` acquires trimmed, sorted `(scope, key)` `Resource` leases atomically per invocation, enforces collision-resistant remote group namespacing and cross-owner protection, and releases node-scoped leases on disconnect. `execute_batch` guarantees 1:1 `call_id` -> `CapabilityResult` pairing under cancellation or panic (`AbortHandle::id()` slot mapping) and applies `InterruptPolicy::{Cancel, Detach, Atomic}` uniformly across local and remote capabilities (preserving lease ownership for detached tasks), while lazy `Heartbeat` watchdogs, two-stage `StuckDetector`, `max_bot_hops`, and `Kernel::recover()` protect long-horizon runs without arbitrary step cliffs.

## Extension points

- **`Capability` & `CapabilityGroupMeta` (`kernel::capability`)**: Universal execution seam for local plugins, MCP `2025-11-25`/`2026` servers, and remote device nodes under Stage-1 `CapabilityExposure` (`Foreground | Bot | Both`).
- **`Hook` & `HookRegistry` (`kernel::hook`)**: Hot-pluggable synchronous boundary interception across the four immutable topological crossings (`BeforeInput`, `BeforeInfer`, `BeforeCapability`, `AfterCapability`) with deterministic `(priority, owner, hook_id)` ordering, `FailOpen`/`FailClosed` policy, `Heartbeat` approval support, and `Zone 3A` byte quotas alongside static `StaticSlot` (`Zone 0C` / `Zone B0D`) in `kernel::runtime`.
- **`ObserveBus` & `ObserveSubscription` (`kernel::observe`)**: Asynchronous, non-blocking post-commit event and live stream observation (`EventAppended`, `TurnFinished`, `BotStatusChanged`, `UsageRecorded`, `SkillsChanged`, `RuntimeChanged { kind: Capabilities | Config | ControlNamespaces | Oracle | Slots }`, `Stream { actor, turn_id, frame }` covering both Foreground and on-demand specialist `Bot` streams) exposed both to least-privilege extensions via `WS /v1/extension` (`UpcallKind::Observe`) and to multi-window operator/paired clients via non-exclusive read-only `WS /v1/observe`, with topic, `channel_prefix`, and `bot_ids` filtering plus durable `EventStore` bidirectional cursor pagination (`list_since` / `list_before`).
- **`ControlNamespace` & `ExtensionPermissions` (`kernel::gateway`)**: Reserved-safe `<namespace>.*` Control Plane RPC extension seam (`register_control_namespace` for local namespaces and Extension Plane `control_namespaces` for remote extensions) plus centralized least-privilege Syscall routing (`storage`, `timeline_submit`, `timeline_read`, `bot_control`, `prompt`, `inference`, `secrets`, `identity_sign`, `skills`) with open non-sensitive read-only introspection (`status`, `model.list`, `capability.list`, `hook.list`, `identity.get`, `usage.summary`, `skill.list`, `skill.get` — accessible to all authenticated extensions and `PlaneAccess::EXTENSION_ONLY` remote nodes while restricting `skill.put`/`skill.delete` strictly to full operators and extensions granted `SyscallScope::Skills`), transparent server-side `ext:<id>:` scoping across `state.*`, `slot.*`, and `secret.*`, per-extension `BotRecord.owner` isolation for `bot_control` extensions (including scoped `event.list("bot:<own_id>")`), HSM domain-separated `identity.sign` signing under the machine's active Ed25519 key without exposing private keys, and authentic `Source` attribution via `BotSender` for operator/extension `bot.spawn` and `bot.talk`.
- **`Oracle` (`kernel::oracle`)**: Pluggable multi-vendor LLM routing, streaming protocol adaptation, and multimodal fallback seam (`default_model` for Foreground inference & compaction + optional `bot_model` for Bot execution & compaction + optional `utility_model` for Bot `status_note` distillation and extension `inference.generate` Syscalls).
- **`EventStore` / `BotStore` / `StateStore` / `BlobStore` / `SecretStore` / `Telemetry` / `Clock` (`kernel::store`, `kernel::telemetry`, `kernel::Clock`)**: Pluggable persistence, isolated host secret vault, dual-tier observability, and monotonic wall-clock boundaries.
- **`WireCodec` (`gateway::codec`)**: Symmetric transport framing seam (`JsonCodec`, `GzipJsonCodec`, and future custom compression or AEAD encryption) shared by `GatewayServer` and `OMachineClient` without altering `proto` or `kernel`.

## Conventions

- New behavior goes on documented extension points; a decision record is required when a core-flow change chooses among meaningful alternatives.
- Explicit > implicit at boundaries: defaulting is an explicit step in the owning implementation, never a hidden fallback.
- Registrations are effects: every contribution goes through the owning registry and cleans up leases and registrations deterministically on teardown.
- Cross-boundary identifiers (`SourceId`, `BlobId`, `BotId`, `MachineId`, `ExtensionId`) and timeline selectors (`Timeline<'_>`) carry explicit domain types at module seams.
- Public crate surfaces expose only canonical domain contracts (`pub(crate)` by default for internal mechanisms) and follow the workspace naming and upstream-downstream sync rules in [docs/development.md](development.md#naming-and-contract-alignment).

## Change procedure

1. Trace the current owners of the flow you change.
2. For a risk-boundary change, obtain an Approved spec in [docs/specs/](../docs/specs/).
3. Record durable design choices in [docs/decisions/](../docs/decisions/) when genuine alternatives exist.
4. Update this document and the owning module docs in the same change.
5. Run `node scripts/run-gates.mjs` and relevant crate tests; commit verified progress promptly in atomic commits.
