# 0010 — Per-Device Channel Isolation, Dedicated Read-Only `WS /v1/observe`, and Host `OracleHost` Overlays

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine sustains a single continuous cloud-authoritative personal AI (`Foreground` plus specialist `Bot`s) accessed concurrently by multiple heterogeneous surfaces — terminal CLI (`om`), future desktop and mobile apps, IM bridges, and headless scripts. Preparing the core microkernel and transport layer for multi-surface operation raises three tightly coupled architectural decisions where plausible alternatives lead to incompatible security, concurrency, and UX contracts:

1. **Multi-device channel history semantics**: When a user pairs a laptop CLI, a desktop app, and a mobile app to the same `oms` instance, should their `Timeline::Channel` transcripts mirror one another like a shared chat room, or remain isolated per device (`SourceId`) like independent SMS phone numbers talking to the same continuous mind?
2. **Multi-window live observation vs extension registration**: Clients need real-time visibility into running specialist `Bot` streams (`om bot watch`), committed `Bot`/`Skill` lifecycle events, and live configuration/capability/oracle invalidations without polling `POST /v1/control`. Should clients reuse the existing `WS /v1/extension` (`UpcallKind::Observe`) socket, or dial a dedicated read-only Control Plane observation endpoint?
3. **Remote LLM provider, route, and secret management**: Paired clients (`om model`, future desktop/mobile settings screens) must add, edit, probe, and remove LLM providers and routes remotely without SSHing into the server host. Should remote edits rewrite `config.toml` and `secrets.env` on disk, reuse generic `secret.*` RPCs, or run as a host-side overlay namespace with an isolated AEAD vault?

## Decision Drivers

- **Independent surface semantics without chat-sync complexity**: Each client surface has different form factors, local attachments, and notification contexts while sharing one continuous `Foreground` consciousness and shared operational resources (`Bot`s, `Skill`s, `Capability`s, `Oracle` models).
- **Least-privilege plane boundaries and multi-window concurrency**: Watching live telemetry or `Bot` progress from N concurrent browser tabs or terminals under the same paired token must never grant `ExtensionPlane` registration authority (`Hook` / `Capability` / `Control`) and must never kick or collide with active `WS /v1/extension` sessions.
- **Operator-owned `config.toml` immutability and secret isolation**: Container mounts and declarative GitOps configs often keep `config.toml` read-only and preserve operator comments; LLM API keys must stay encrypted at rest outside SQLite backups and strictly unreachable by extensions via generic `secret.*` RPCs.
- **Zero-`kernel` and zero-`oracle` client purity**: `gateway[client]`, `sdk[client]`, and `apps/cli` (`om`) must share canonical typed contracts without pulling microkernel execution or vendor HTTP drivers into client binaries.
- **Single-track determinism**: Deleting a bootstrap (`env`/`config`) provider or route remotely must persist cleanly across restarts instead of silently reviving on reboot, while remaining explicitly recoverable.

## Considered Options

1. **Per-device `Timeline::Channel(source_id)` isolation (no cross-device chat mirroring), dedicated non-exclusive read-only `WS /v1/observe` on the Control Plane with coarse-grained `ObserveTopic::Runtime` invalidation, and host-side `OracleHost` (`oracle.*`) backed by `StateStore` overlays, isolated AEAD `oracle.vault`, bootstrap `Disabled` tombstones + `reset`, and pure `proto::oracle` DTOs** (Chosen)
2. **Cross-device mirrored `Timeline::Channel` chat rooms (shared `SourceId` or unified omni-channel sync across all paired devices)**
3. **Overloading `WS /v1/extension` (`UpcallKind::Observe`) for client UI live watching, or periodic Control Plane polling**
4. **Mutating `config.toml` and `secrets.env` directly on disk from remote `oracle.*` RPCs (or storing LLM API keys inside generic `secret.*` namespaces)**

## Decision Outcome

Chosen option: **Option 1** — lock in three orthogonal multi-surface boundaries across `proto`, `kernel`, `gateway`, `sdk`, `apps/server`, and `apps/cli`:

### 1. Per-Device `Timeline::Channel(source_id)` Isolation (Independent Phone-Number Model)

- Every paired device surface receives its own distinct `SourceId` (e.g., `cli:<slug>`, `desktop:<slug>`, `mobile:<slug>`) and therefore its own isolated `Timeline::Channel(source_id)` stream.
- Desktop, mobile, and CLI surfaces **do not** mirror each other's channel chat transcripts. All surfaces talk to the same singleton `Foreground` consciousness (`Timeline::Foreground`), which explicitly replies to the relevant target via `send(target, parts)`.
- Cross-surface shared state lives strictly on the Control Plane (`status`, `capability.list`, `skill.*`, `bot.*`, `oracle.*`, `config.*`, `slot.*`, `usage.*`, `event.list`) plus `WS /v1/observe`. Every client can inspect any specialist `Bot`'s trajectory (`event.list("bot:<id>")`), live stream (`WS /v1/observe`), and shared configuration uniformly without coupling personal channel history across devices.

### 2. Dedicated Non-Exclusive Read-Only `WS /v1/observe` & `ObserveTopic::Runtime` Invalidation

- `Gateway` exposes `open_observe_stream` / `resubscribe_observe` over `WS /v1/observe` on the **Control Plane**, completely separate from `WS /v1/extension`:
  - **Authorization**: Requires `planes.control && policy.extension.is_none()`. Least-privilege extension tokens cannot open `/v1/observe`, and Control Plane clients never need `planes.extension` or `UpcallKind` permissions.
  - **Non-exclusive concurrency**: Multiple windows, tabs, or `om bot watch` terminals authenticated with the same `SourceId` hold independent `ObserveSubscription`s simultaneously without evicting one another or colliding with `ExtensionPlane` sessions.
  - **Live filter hot-swap & immediate revocation**: Clients update subscriptions in place via `ObserveClientFrame::Subscribe(ObserveFilter)` (`ObserveServerFrame::{Subscribed, Event, Lagged, Error}`) and are terminated immediately with WebSocket `Close(1008)` upon bearer-token revocation (`ResilientObserveConnection` treats `1008` as terminal rather than reconnecting).
  - **Coarse-grained push invalidation**: `ObserveBus` publishes `ObserveEvent::RuntimeChanged { kind: RuntimeChangeKind::{Capabilities, Config, ControlNamespaces, Oracle, Slots} }` on `ObserveTopic::Runtime` (`ObserveChannel::Fact`), letting UIs re-fetch authoritative snapshots only when state actually changes while avoiding bloated diff payloads or polling loops.
- `WS /v1/extension`'s `UpcallKind::Observe` remains the dedicated server-to-extension telemetry hook for out-of-process extensions (`extensions/workspace`, future `extensions/memory`, `extensions/channels`) whose permissions are audited via `extension.toml`.

### 3. Host `OracleHost` (`oracle.*`) with `StateStore` Overlays, Isolated AEAD `oracle.vault`, and Pure `proto::oracle` Contracts

- Pure LLM management DTOs (`WireProtocol`, `ModelPricing`, `ModelOverride`, `RouteTarget`, `ProbeReport`, and zeroized/redacted `oracle.*` request/response types) live once in `crates/proto/src/oracle.rs` and are re-exported by `crates/oracle`, keeping `gateway[client]`, `sdk[client]`, and `apps/cli` (`om model`) 100% free of `kernel` and `oracle`.
- `apps/server/src/oracle_host.rs` (`OracleHost`) registers the reserved `"oracle"` Control Plane namespace (`oracle.{provider.{list,get,put,delete,reset}, route.{list,put,delete,reset}, catalog.{providers,models,refresh}, probe}`) without ever mutating `config.toml` or `secrets.env`:
  - **Non-secret overlays** persist in `StateStore` (`host:oracle:providers`, `host:oracle:routes`, `host:oracle:catalog`) and are recovered on boot before kernel startup, layered over the startup `OracleBaseline` (`env` + `config.toml`).
  - **Encrypted secret isolation**: Remote provider API keys and secret headers live exclusively in `<data-dir>/secrets/oracle.vault` (`FsSecretStore` namespace `"oracle"`, allowed by `is_valid_secret_namespace`). Generic `secret.*` RPCs continue enforcing `is_valid_extension_id`, making `"oracle"` strictly unreachable to extensions and non-oracle RPC paths.
  - **Bootstrap tombstones & explicit reset**: Deleting a bootstrap (`env` or `config`) provider or route writes a `Disabled` tombstone so it never silently revives on restart; `oracle.{provider,route}.reset` clears the overlay/tombstone and restores the bootstrap baseline cleanly.
  - **Live saved & draft probing**: `oracle.probe` runs timeout- and `CancelToken`-bounded live streaming verification (`OracleRouter::probe_model_with_cancel`) against either saved routes or unsaved `draft_provider` configs (supporting server-side `reuse_secrets_from_provider` so UIs never round-trip stored secrets back to the client).

### Positive Consequences

- **Zero cross-device chat entanglement**: Adding desktop, mobile, voice, and IM surfaces scales cleanly with zero distributed read-receipt, cursor-merge, or multi-device chat conflict machinery.
- **Safe multi-window reactive UIs**: Any number of desktop/web/CLI windows can watch `Bot` streams and invalidate cached settings views in real time under least-privilege Control Plane auth.
- **Immutable config files & hard secret boundaries**: Operators keep read-only `config.toml` files and comments intact in containers while full remote LLM management works across restarts with AEAD-encrypted secrets isolated from extensions.
- **Lean, zero-kernel client SDK**: `sdk[client]` and `om` expose complete typed management (`oracle()`, `skills()`, `bots()`, `runtime()`, `connect_observe_resilient()`) with zero compile-time dependency on `kernel` or `oracle`.

### Negative Consequences

- Users who explicitly want the same message history mirrored across two devices must connect through a third-party IM channel bridge (e.g., Feishu or Telegram) rather than expecting native `Timeline::Channel` mirroring between paired `om`/desktop/mobile clients.
- Operators inspecting `config.toml` alone will not see remote `oracle.*` overlays; they inspect effective live state via `om model provider list` / `om model route list` (which explicitly tag `ProviderOrigin::{Env, Config, Managed}` plus `overridden` and `enabled` flags).

## Pros and Cons of the Options

### Option 1: Per-Device Channel Isolation + Dedicated `WS /v1/observe` + Host `OracleHost` Overlays

- Good, because each boundary preserves strict least privilege, zero-restart durability, read-only container compatibility, and zero-kernel client purity without introducing speculative sync protocols.
- Bad, because operators have two explicit configuration origins (bootstrap `config.toml`/`secrets.env` plus live `StateStore` + `oracle.vault` overlays), requiring transparent `ProviderOrigin` / `overridden` reporting and `reset` verbs.

### Option 2: Cross-Device Mirrored `Timeline::Channel` Chat Rooms

- Good, because switching mid-conversation from desktop to mobile would show prior messages automatically in the same channel view.
- Bad, because it breaks the clean `SourceId`-per-endpoint model, forces multi-writer optimistic echoes, cross-device read cursors, and attachment caching semantics into `crates/kernel`, and conflates transient device ergonomics (e.g., terminal vs voice vs mobile) into one stream.

### Option 3: Overloading `WS /v1/extension` for UI Observation or Polling Control RPCs

- Good, because it avoids adding one WebSocket route (`WS /v1/observe`).
- Bad, because `WS /v1/extension` enforces single-owner `(source_id, epoch)` exclusivity (second window kicks the first) and couples passive observation to extension registration permissions, while polling wastes bandwidth and adds visible UI lag for live `Bot` streams.

### Option 4: Mutating `config.toml` / `secrets.env` Remotely or Reusing Generic `secret.*` RPCs

- Good, because disk files stay the sole source of provider configuration.
- Bad, because in-place TOML rewriting fails on read-only container ConfigMaps, risks corrupting operator comments/formatting, and exposing LLM API keys inside generic `secret.*` namespaces weakens isolation between host inference credentials and third-party extensions.

## Links

- Architecture overview: [Architecture](../architecture.md)
- Related ADR: [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md)
- Related ADR: [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md)
- Related ADR: [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md) (unifies `WS /v1/observe` / `ObserveBus` into `WS /v1/signal` / tri-channel `SignalBus`)
- Owning specs: [0001 — Proto Contracts](../specs/0001-proto-contracts.md), [0002 — Kernel Core](../specs/0002-kernel-core.md), [0004 — Oracle Providers](../specs/0004-oracle-providers.md), [0005 — Gateway Transport](../specs/0005-gateway-transport.md), [0006 — Identity, Pairing, and Headless Server](../specs/0006-identity-pairing-server.md), [0007 — Shared Host, SDK, and CLI](../specs/0007-cli-client.md)
