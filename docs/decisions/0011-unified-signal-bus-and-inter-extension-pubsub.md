# 0011 — Unified `Signal` Bus (`Observe` → `Signal`), Tri-Channel Blast-Radius Isolation, and Asynchronous Inter-Extension Pub/Sub

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's `om-ext/0-alpha` microkernel originally named its asynchronous server-to-client push stream `Observe` (`ObserveBus`, `ObserveEvent`, `UpcallKind::Observe`, `WS /v1/observe`, `ExtensionHandler::on_observe`). While `Observe` was clear for passive telemetry consumption, adding **Channel 2 (Asynchronous Inter-Extension Pub/Sub)** alongside Channel 1 (synchronous inter-extension Control Plane RPC from [Spec 0013](../specs/0013-inter-extension-control-rpc-and-general-primitives.md)) exposed a deep conceptual tension:

1. **Naming asymmetry**: `Observe` is a consumer-biased verb ("only watch"), whereas a real-time Pub/Sub fabric has symmetric publishers and reactive subscribers (for example, `memory` emitting `memory.entry.created` and `scheduler` or `channel` bridges subscribing and reacting). Keeping `Observe` for kernel facts while introducing `signal.emit` for extension broadcasts would split one unified bus into two overlapping vocabularies ("kernel uses Observe, extensions use Signal").
2. **Blast-radius isolation**: A two-ring bus (`Fact` vs `Stream`) leaves critical kernel lifecycle facts (`EventAppended`, `SkillsChanged`, `RuntimeChanged`, `BotStatusChanged`) sharing buffer space with untrusted extension broadcasts if custom signals land on `Fact`, or leaves custom signals evicted by high-frequency LLM token deltas if they land on `Stream`.
3. **Shortest-path authorization & loop safety**: Publishers need namespace anti-spoofing, emit-only capability (without forcing them to subscribe), echo suppression, payload bounds, causal relay loop prevention, and runaway flood protection—without introducing redundant `SyscallScope` variants or SQLite write amplification on the hot broadcast path.

## Decision Drivers

- **Single neutral domain vocabulary**: Eliminate the `Observe` vs `Signal` split across `proto`, `kernel`, `gateway`, `sdk`, `host`, `apps/server`, `apps/cli`, `extensions/*`, and `docs/`, while keeping durable tape **`Event`** (`EventStore`, `event.list`) strictly distinct from real-time asynchronous **`Signal`** (`SignalBus`, `signal.emit`, `signal.list`, `WS /v1/signal`).
- **Shortest logical path from producer to consumer**: One bus (`SignalBus`), one subscription filter (`SignalFilter`), one Control Plane emit verb (`signal.emit`), one live catalog verb (`signal.list`), and zero legacy shims during `om-ext/0-alpha`.
- **Hard physical blast-radius isolation**: Neither runaway extension broadcasts nor LLM streaming token bursts may ever drop a single kernel lifecycle fact, and LLM streaming bursts may never evict extension custom signals.
- **Least-privilege declarative symmetry**: Mirror `control_provide` / `control_call` with `signal_emit = ["<ns>"]` (restricted to non-reserved `<ext_id>` / `<ext_id>-*` namespaces) and `upcalls = ["signal"]`, keeping `SyscallScope` minimal with zero redundant `SyscallScope::SignalEmit`.
- **Zero-storage-amplification at-most-once delivery**: Keep `SignalBus` strictly non-blocking in-memory broadcast with explicit per-channel `Lagged` notices (durable state stays in `StateStore`/`EventStore`, guaranteed commands use Channel 1 `control_call` / `bot.talk --idempotency-key`).

## Considered Options

1. **Workspace-wide unification onto neutral `Signal` (`Observe` → `Signal`, zero legacy aliases), 3-ring physically isolated `SignalBus` (`Fact > Custom > Stream`), Control Plane `signal.emit` / `signal.list`, declarative `signal_emit = ["<ns>"]` ownership, CloudEvents-aligned `Signal::Custom(Box<CustomSignal>)`, `exclude_self`, `SignalCausalTracker` (`signal_max_hops`), and deterministic `SignalEmitLimiter` (`signal_max_emits_per_minute`)** (Chosen)
2. **Keep `Observe` for kernel subscriptions and add `signal.emit` only for custom broadcasts (hybrid naming)**
3. **Add a second dedicated `CustomSignalBus` separate from `ObserveBus`, or persist custom signals into SQLite `EventStore`**
4. **Gate custom signal emission with a new `SyscallScope::SignalEmit` alongside `signal_emit = ["<ns>"]`**

## Decision Outcome

Chosen option: **Option 1** — unify the entire asynchronous push and Pub/Sub stack under the canonical **`Signal`** vocabulary on the shortest logical path:

1. **Canonical `Signal` Vocabulary (Zero Legacy Aliases)**:
   - Transport & Upcalls: `WS /v1/signal` (`PATH_SIGNAL`), `UpcallKind::Signal` (`"signal"`), `ExtensionClientFrame::SignalSubscribe`, `ExtensionServerFrame::{Signal, SignalLagged}`, `SignalClientFrame` / `SignalServerFrame`.
   - Core & SDK types: `SignalBus`, `Signal`, `CustomSignal`, `SignalChannel`, `SignalTopic`, `SignalFilter`, `SignalSpec`, `SignalSummary`, `SignalEmitRequest`, `SignalEmitReceipt`, `SignalSubscription`, `SignalSession`, `SignalCatalog`, `SignalRecv`, `SignalConnection`, `ResilientSignalConnection`, `SignalStreamEvent`, `SignalDispatcher`, `SignalsApi`, `ExtensionSignalContext`, `ExtensionHandler::{on_signal, on_signal_lagged}`, `ExtensionClient::subscribe_signals`.
   - Reserved domain protection: `"signal"` and `"control"` are in `RESERVED_CONTROL_NAMESPACES` and `RESERVED_CLI_COMMANDS` (backing `signal.emit`, `signal.list`, `control.list`, and `om signal { list | emit | watch }`).
2. **3-Channel Physical Blast-Radius Isolation (`Fact > Custom > Stream`)**:
   - Both kernel `SignalBus` (zero-copy `Arc<Signal>` broadcast rings `2_048 / 2_048 / 512`) and SDK `SignalDispatcher` (three independent bounded FIFO workers with immediate `CancelToken` shutdown) isolate `SignalChannel::Fact`, `SignalChannel::Custom`, and `SignalChannel::Stream` with per-channel `Lagged` accounting, paired with dual-lane prioritized `WS /v1/extension` outbound queues and oversized-signal lag degradation.
   - `Signal::Custom(Box<CustomSignal>)` keeps `Signal` compact in ring buffers while serializing flat on the wire (`{"type":"custom",...}`).
3. **Symmetric Declarative Permissions, Transcript Gating, & Live Catalog**:
   - Subscribe: `upcalls = ["signal"]` with runtime `SignalFilter` (`topics`, `channel_prefix`, `bot_ids`, `custom_patterns`, `exclude_self`), requiring `SyscallScope::TimelineRead` when subscribing to transcript topics (`Events`, `Stream`, or wildcard `all()`).
   - Emit: `signal_emit = ["<ns>"]` in `extension.toml` and `ExtensionPermissions`, strictly restricted to non-reserved `<ext_id>` / `<ext_id>-*` namespaces, valid for emit-only extensions without `upcalls = ["signal"]`, and checked for cross-extension conflicts at install time in `ExtensionHost`.
   - Introspection: Optional bounded `ExtensionRegistration.signal_specs: Vec<SignalSpec>` (validated against `perms.allows_signal_emit` and requiring `planes.control`) mounts/unmounts transactionally by `(source_id, epoch)`, fires `Signal::RuntimeChanged { kind: RuntimeChangeKind::Signals }`, and is queryable via public read-only `"signal.list"` and `om signal list`.
4. **CloudEvents-Aligned Envelope & Production Storm/Loop Guardrails**:
   - Control Plane `"signal.emit"` stamps authoritative boot-salted monotonic `id` (`sig_<boot8>_<seq>`), unforgeable `source: Actor`, and `ts_ms` (`Clock`), enforces zero-alloc `DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES` (`64 KiB`, keeping binaries on `BlobStore`), enforces hot-reloadable `signal_max_hops` (`4` default, `1..=32`) via bounded `SignalCausalTracker` (`16_384` entries) across both pure-Signal and cross-channel `Signal -> Control -> Signal` chains, and enforces hot-reloadable per-`SourceId` `signal_max_emits_per_minute` (`600` default, `0` disables; 10x safety ceiling for non-extension tokens) via deterministic `Clock`-backed sliding-window `SignalEmitLimiter` (returning exact `retry_after_secs` in `KernelError::SignalRateLimited` -> `GatewayError::RateLimited`).
   - `ExtensionSignalContext` passed into `ExtensionHandler::on_signal(signal, ctx)` exposes `cancel()` and automatically propagates `parent_signal_id` across both `ctx.emit_signal(...)` and `ctx.call_control(...)` in reaction to `Signal::Custom`.

### Positive Consequences

- **One clean mental model**: Durable history is `Event` (`EventStore`); real-time notifications and inter-extension Pub/Sub are `Signal` (`SignalBus`). Extensions and operators learn one filter, one wire path, and one CLI command (`om signal`).
- **Guaranteed kernel fact integrity**: A noisy or buggy extension flooding `Custom` signals can trigger `Lagged(Custom)` and hit `SignalEmitLimiter` without dropping a single kernel `Fact` (`SkillsChanged`, `BotStatusChanged`, `EventAppended`).
- **Minimal permission surface**: `signal_emit = ["<ns>"]` alone governs emission without duplicating a redundant `SyscallScope` flag, and emit-only extensions do not need `upcalls = ["signal"]`.
- **Deterministic loop & echo protection**: `exclude_self` stops direct self-echoes, `ExtensionSignalContext::emit_signal` auto-propagates `parent_signal_id`, and `signal_max_hops` terminates multi-extension ping-pong chains deterministically.

### Negative Consequences

- **Pre-1.0 breaking rename**: All `om-ext/0-alpha` manifests using `upcalls = ["observe"]` and clients dialing `WS /v1/observe` must migrate to `upcalls = ["signal"]` and `WS /v1/signal` (acceptable and preferred before `v1.0` to prevent permanent terminology debt).
- **At-most-once delivery**: Custom signals are ephemeral in-memory broadcasts; extensions requiring durable queues or replay after offline downtime must pair signals with `StateStore` / `EventStore` reconciliation (triggered on reconnect or `on_signal_lagged(Custom, _)`).

## Pros and Cons of the Options

### Option 1: Unified `Signal` Vocabulary + 3-Ring `SignalBus` + Declarative `signal_emit`

- Good, because it yields the shortest logical path, eliminates consumer-biased naming, physically isolates `Fact > Custom > Stream`, and aligns with CloudEvents (`id`, `source`, `type`/name, `time`, `data`), NATS subject wildcards, and D-Bus signal semantics.
- Bad, because it touches every crate and active spec in one coordinated pre-1.0 refactor.

### Option 2: Hybrid `Observe` (Kernel) + `Signal` (Extensions)

- Good, because it minimizes diff size in existing files.
- Bad, because it permanently fractures the mental model across the exact same transport, bus, and handler callbacks, forcing every developer to remember why `ObserveEvent::Custom` is emitted by `signal.emit`.

### Option 3: Separate `CustomSignalBus` or SQLite-Backed Signal Persistence

- Good, because persistence would survive subscriber restarts.
- Bad, because a second bus duplicates subscription routing, WS multiplexers, and SDK workers, while persisting high-frequency ephemeral signals in SQLite would cause write amplification and blur the architectural line with durable `EventStore` timelines.

### Option 4: Add Redundant `SyscallScope::SignalEmit`

- Good, because every RPC capability would appear in `syscalls`.
- Bad, because `signal_emit = ["<ns>"]` already encodes both permission and exact namespace scope (mirroring `control_provide` / `control_call`), so requiring an extra `syscalls = ["signal_emit"]` would create boilerplate and invalid half-configured manifests.

## Links

- Architecture overview: [Architecture](../architecture.md)
- Owning spec: [0014 — Unified Signal Bus (`Observe` → `Signal`) and Asynchronous Custom Signals](../specs/0014-unified-signal-bus-and-custom-signals.md)
- Related ADRs: [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md), [0010 — Per-device channel isolation, dedicated read-only `WS /v1/observe`, and host `OracleHost` overlays](0010-remote-oracle-readonly-observe-and-channel-isolation.md)
- Companion Channel 1 spec: [0013 — Inter-Extension Control RPC and General Microkernel Primitives](../specs/0013-inter-extension-control-rpc-and-general-primitives.md)
- External design references: [CNCF CloudEvents 1.0 Specification](https://github.com/cloudevents/spec/blob/v1.0.2/cloudevents/spec.md), [NATS Subject-Based Messaging](https://docs.nats.io/nats-concepts/subjects), [D-Bus Signal Semantics](https://dbus.freedesktop.org/doc/dbus-specification.html#message-protocol-types-signal)
