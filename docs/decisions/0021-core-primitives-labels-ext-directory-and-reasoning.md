# 0021 — Pure-Kernel Primitives: `Bot.labels`, Kernel-Owned Single-Track `ext.*` with `ExtensionSupervisor`, Exhaustive `ReasoningEffort` & `route_aliases`, and Normalized `Event.idempotency_key`

## Status

Accepted
Class: architecture

## Context and Problem Statement

As O-Machine scales from single-node CLI chat to multi-machine personal agent topologies (concurrent multi-instance `workspace` / `browser` / device nodes, multi-surface Desktop/Web/Mobile/CLI consoles, cognitive memory, schedulers, and pluggable governance hooks), four structural microkernel gaps surfaced across its core subsystems:

1. **Process table blindness (`BotStore`)**: `BotRecord` carried only an immutable single-valued `owner: Option<SourceId>`, forcing every extension (`workspace`, `scheduler`, `channels`, `memory`) to maintain private shadow `bot_id` maps in isolated `ext:<id>:` `StateStore` sandboxes (creating cross-node split-brain on migration, preventing `bot.query` filtering, and leaving `BotPool::{spawn, patch}` silent on `SignalBus`).
2. **Inverted extension directory layering & missing interface reflection (`Gateway` vs `ExtensionHost`)**: `ControlServiceSpec` carried only instance routing `namespace` without an orthogonal protocol `interface`, while `ext.list`/`ext.get` lived strictly inside `apps/server::ExtensionHost` (invisible to embedded kernels, blind to external sidecars and remote paired nodes, and forcing `ExtensionSummary` to expose flat supervised-only fields).
3. **Asymmetric Oracle scheduling & stringly-typed reasoning (`Oracle` & `RuntimeConfig`)**: `reasoning_effort` remained a bare string across `proto`/`kernel`/`oracle` (with string-guessing fallbacks that erroneously enabled Anthropic thinking on `"none"`), `RuntimeConfig` and `BotRecord` lacked symmetric reasoning and per-Bot model controls, `ModelSpec` dropped `supports_reasoning`, and `Oracle::models()` mixed full `models.dev` catalogs without exposing logical `route_aliases()`.
4. **Hidden tape idempotency keys (`EventStore`)**: `EventStore` persisted `idempotency_key` for deduplication but omitted it from `Event`, while `Timeline::Foreground` `event.append` stored internal length-prefixed `"{len}:{source_id}:{key}"` strings directly in the column.

## Decision Drivers

- **Zero domain contamination in the microkernel**: Keep `crates/proto` and `crates/kernel` 100% ignorant of `Project`, `Workspace`, `Git`, `Approval`, `Tab`, or `Cron`.
- **Single-track canonical vocabulary & zero dual namespaces**: Uphold [0017](0017-symmetric-extension-authorization-and-external-sidecars.md) and `docs/development.md` — one `ext.*` namespace, one `ext:<id>:` extension isolation prefix, one `ReasoningEffort` enum (`Off` <-> `"off"`), and one `route_aliases` term.
- **Correct microkernel dependency direction**: `crates/kernel::gateway` owns Extension Plane state and `ext.*` routing; `apps/server::ExtensionHost` plugs into a pure-data optional `ExtensionSupervisor` port rather than forcing the kernel to depend on the OS process host.
- **Zero KV-cache regression & zero hot-path bloat**: Keep `Bot.labels` out of static `Zone B0` and out of `Hook*Payload` structs (propagating via `Arc` execution contexts), keep `Oracle::models()` catalog out of Foreground `Zone 0B` (rendering only concise `route_aliases`), and keep compaction at `reasoning_effort: None`.

## Considered Options

1. **Four minimal pure-kernel primitives — K1 `Bot.labels` + context-envelope `ctx.bot_labels()` + `Signal::BotUpdated`; K2 kernel-owned single-track `ext.*` + `ExtensionSupervisor` port + `ControlServiceSpec.interface`; K3 exhaustive `ReasoningEffort` (`"off"`..`"max"`) + `supports_reasoning` + `Oracle::route_aliases()` + symmetric Foreground/Bot overrides; K4 normalized `Event.idempotency_key`** (Chosen)
2. **Keep `BotRecord` label-free and push multi-node bindings, offline directory reads, and LWW reconciliation into per-extension `StateStore` (`ext:<id>:*`) + introduce a second `"extension.*"` Control Plane namespace alongside `"ext.*"`**
3. **Introduce first-class `Project` / `Workspace` / `Approval` domain structs inside `crates/kernel` and pass `bot_labels` inside each `Hook*Payload` variant**

## Decision Outcome

Chosen option: **Option 1** — add four strictly semantic-free microkernel primitives while deleting superseded flat/string/duplicate host-routing paths in the same pre-1.0 mainline:

- **K1 (`Bot.labels` & `Signal::BotUpdated`)**: Bounded flat `BTreeMap<String, String>` (`MAX_BOT_LABELS = 32`, `ExtensionId::label_prefix() == "ext:<id>:"`), dual-written atomically in SQLite (`bots.labels_json` for `O(1)` reads + `bot_labels` table for `O(log N)` `EXISTS` filtering), write-protected against `"kernel:*"` and foreign `"ext:<other>:"` via symmetric `BotPool::{spawn, patch}(&self, sender: &BotSender, ...)`, propagated via `InvokeContext`/`HookContext` `Arc` -> `ExtensionServerFrame::{CapabilityInvoke, HookInvoke}` -> `sdk::ExtensionCallContext::bot_labels()`, with `Signal::BotUpdated` emitted on `spawn` and `patch`.
- **K2 (Single-track kernel `ext.*` & `interface`)**: `ControlServiceSpec.interface` decouples protocol family from instance `namespace`; `Gateway` natively serves `ext.*` by merging `ExtensionSupervisor` (optional `Weak` host port implemented by `apps/server::ExtensionHost`, deleting `impl ControlNamespace for ExtensionHost`), `TokenStore` (`External` tokens visible even before first connect), and persisted `StateStore["kernel:ext:peer:<id>"]` handshake summaries (auto-GC'd on `TokenRevoked`), exposing `ext.list`/`ext.get` as public read-only introspection while stripping `stderr_tail` for extension callers.
- **K3 (`ReasoningEffort` & `route_aliases`)**: Exhaustive `ReasoningEffort::{Off, Low, Medium, High, Max}` (`"off"`..`"max"`), three-state `ModelSpec.supports_reasoning: Option<bool>`, `Oracle::route_aliases(&self)` for concise Foreground `Zone 0B` awareness, independent `default_reasoning_effort` / `bot_reasoning_effort` on `RuntimeConfig`, per-Bot `{ model, reasoning_effort }` overrides, and explicit `reasoning_effort: None` isolation on history compaction.
- **K4 (Normalized `Event.idempotency_key`)**: Surface `Event.idempotency_key` zero-migration from existing `events.idempotency_key` column across all three timelines via `proto::event::expose_event_idempotency_key`, deterministically unwrapping `Timeline::Foreground`'s internal `"{len}:{source_id}:"` deduplication prefix.

### Positive Consequences

- Eliminates cross-node split-brain and private `StateStore` scraping across multi-instance extensions while keeping `crates/kernel` 100% domain-agnostic.
- Removes ~135 lines of duplicated manual `ControlNamespace` dispatch from `apps/server::ExtensionHost` and deletes string-guessing reasoning fallbacks across `crates/oracle`.
- Unlocks Coding desktops, multi-device fleets, label-aware memory/approval hooks, and optimistic multi-surface clients from one minimal OS primitive set.

### Negative Consequences

- Pre-1.0 breaking changes to `ExtensionSummary` (flat fields moved into `ExtensionManagement::Supervised`), `ExtensionDetail` (`manifest`/`installed_at_ms` become `Option`), `InferenceGenerateRequest.reasoning_effort` (typed enum with `"off"`), and `BotPool::{spawn, patch}` Rust signatures require atomic updates across workspace crates, tests, and CLI renderers.
- Adds SQLite forward migration `0002_bot_labels_and_model.sql` (`PRAGMA user_version = 2`).

## Pros and Cons of the Options

### Option 1: Four Minimal Pure-Kernel Primitives (K1–K4)

- Good, because every primitive passes the semantic-free, multi-domain, and irreducibility tests; preserves single-namespace `ext.*` discipline; keeps KV-caches intact; and deletes legacy duplicate code cleanly.
- Bad, because it updates core DTOs across `proto`, `storage`, `oracle`, `kernel`, `gateway`, `sdk`, `server`, and `cli` in a coordinated rollout.

### Option 2: Label-Free `BotRecord`, Client Scraping of `ext:<id>:*`, and Parallel `"extension.*"` Namespace

- Good, because it avoids SQLite `0002` migration.
- Bad, because it creates competing `"ext.*"` vs `"extension.*"` namespaces violating `docs/development.md`, leaks private `ext:<id>:*` storage internals as cross-client wire contracts, leaves cross-node bindings split-brained during `BeforeInfer`, and leaves `apps/server::ExtensionHost` owning kernel bus discovery.

### Option 3: First-Class `Project`/`Workspace` Entities in Kernel & Per-Payload Hook Labels

- Good, because Coding desktop views map 1:1 to kernel types.
- Bad, because it pollutes the general personal-AI microkernel with domain concepts, locks out non-coding ecosystems, and duplicates `bot_labels` across every `Hook*Payload` clone.

## Links

- Governing Spec: [0022 — Core Microkernel Primitives](../specs/0022-core-primitives-labels-ext-directory-and-reasoning.md)
- Related ADR: [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md)
- Related ADR: [0012 — Declarative extension configuration and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md)
- Related ADR: [0017 — Symmetric least-privilege extension authorization across supervised, sidecar, token, and pairing paths](0017-symmetric-extension-authorization-and-external-sidecars.md)
- Related ADR: [0018 — Orthogonal `event.append` with Turn-boundary locking and first-class `Signal::TokenRevoked`](0018-passive-event-append-and-token-revocation-signals.md)
