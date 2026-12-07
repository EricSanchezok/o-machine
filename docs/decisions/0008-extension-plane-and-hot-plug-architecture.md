# 0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` Contract, and Hot-Pluggable Out-of-Process Extensions

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's microkernel (`crates/kernel`) already isolates domain logic behind abstract traits (`Capability`, `ContextHook`, `ControlNamespace`, `StateStore`, `BlobStore`, `Oracle`), and [0007](0007-mcp-adapter-and-control-namespaces.md) validated the first `extensions/mcp` crate against those seams. However, two structural tensions remain if O-Machine is to become a genuine plugin ecosystem rather than a compile-time monolith:

1. **Compile-time coupling prevents runtime hot-plugging**: First-party extensions such as `extensions/mcp` are currently compiled directly into `oms` (`apps/server`) and `om` (`apps/cli`), and `KernelDeps::hooks` accepts only a startup-frozen `Vec<Arc<dyn ContextHook>>`. End users cannot install, upgrade, reload, or remove extensions without recompiling and restarting `oms`.
2. **Incomplete primitives and plane fragmentation risk long-term rot**: Without an explicit, minimal, orthogonal extension contract designed up front, future extensions (`memory`, `scheduler`, `channels`, `approval`, `dlp`, `skills`) risk either forcing ad-hoc special cases into `crates/kernel` or coupling to internal kernel structs (freezing evolution under layers of backward-compatibility glue). Meanwhile, keeping `/v1/capability` separate from a new extension transport would introduce a redundant double-track WebSocket plane for overlapping concepts ("remote capability node" vs "extension").

## Decision Drivers

- **Zero double-track railways**: Unify local hot-plug extensions and remote device nodes (`omn`) onto a single transport plane and single SDK rather than maintaining parallel capability and extension planes or dual UDS/WS stacks.
- **True orthogonality with minimal primitives**: Derive kernel/extension boundaries strictly from the irreducible topology of Turing's Oracle Machine, separating direction (**Upcalls**: kernel/operator -> extension) from host services (**Syscalls**: extension -> kernel).
- **Long-term kernel evolvability**: Never expose internal Rust structs or rely on unstable Rust `cdylib` (`.so`/`.dylib`) ABIs; enforce pure `proto` data contracts, capability negotiation, and edge-only version adaptation so kernel core always implements `vLatest` exclusively.
- **Defense in depth & fault isolation**: Isolate every extension in its own OS process with manifest-declared least-privilege tokens (`extension.toml`), deterministic crash cleanup across all kernel registries, and strict timeouts/`fail_open` vs `fail_closed` guardrails.
- **First-class CLI ergonomics without core coupling**: Keep `om` decoupled from concrete extensions while preserving rich local client interactions (such as `om mcp auth`'s local loopback OAuth callback).

## Considered Options

1. **Single-track `ExtensionPlane` (`/v1/extension` over WebSocket), `5 Upcalls × 9 Syscalls` microkernel contract, `oms` `ExtensionHost` with `extension.toml` least-privilege tokens, `om ext` + `om-<name>` CLI dispatch, and migrating `extensions/mcp` out of `oms`/`om`** (Chosen)
2. **Keep `/v1/capability` and add a separate 4th `/v1/extension` plane (or separate UDS listener for local extensions)**
3. **In-process WebAssembly Component Model (`wasmtime` + WIT) as the sole extension runtime**
4. **Keep compile-time Cargo feature assembly (`oms` + `extensions/*` compiled together) without runtime hot-plugging**

## Decision Outcome

Chosen option: **Option 1** — establish a clean, symmetric **`5 Upcalls × 9 Syscalls`** out-of-process extension architecture over a single unified **`ExtensionPlane` (`/v1/extension`)**, turning `oms` and `om` into minimal cores and migrating `extensions/mcp` into the first standalone hot-pluggable extension.

### 1. Symmetric `5 Upcalls × 9 Syscalls` Microkernel Contract

**Upcalls (Extension -> Kernel slots; zero domain terms in `proto`)**:

1. **`Capability`** (on-demand actuation): Model-invoked tools registered in `CapabilityRegistry` (long-running, cancellable, `Heartbeat`-monitored, total-order `Resource` leases, Stage-1 `Foreground | Bot | Both` exposure).
2. **`Skill`** (ephemeral remote skill catalog): Session-scoped `agentskills.io`-aligned skills registered via `ExtensionRegistration.skills` / `ExtensionClientFrame::SkillsSync` into `SkillRegistry` with epoch-scoped `BlobStore` pins (`kernel:remote_skill:<source_id>:<epoch>`) and cloud-authoritative precedence, automatically reclaimed on disconnect.
3. **`Hook`** (synchronous in-path boundary interception): Replaces startup-frozen `ContextHook` with a hot-reloadable `HookRegistry` anchored strictly to the **4 immutable topological crossings** of the Oracle Machine — never internal kernel mechanics:
   - `BeforeInput`: filter, normalize, or intercept external input prior to tape ingestion.
   - `BeforeInfer`: strictly additive, quota-bounded `Zone 3A` dynamic context enrichment prior to LLM inference (mandatory `fail_open`; physically unable to mutate `Zone 0..2`).
   - `BeforeCapability`: allow, deny, normalize arguments, short-circuit, or pause with `Heartbeat` + `CancelToken` (e.g., human-in-the-loop approval) prior to any external side-effect — covering tools, `send`, `spawn`, and `talk` uniformly through one seam (supports `fail_closed`).
   - `AfterCapability`: synchronous sanitization / DLP redaction of capability results prior to tape persistence and LLM ingestion (supports `fail_closed`).
   Hooks execute deterministically in `(priority, ext_id)` order with explicit timeouts and `on_error` policy.
4. **`Observe`** (asynchronous out-of-path read-only stream): Dual-channel cursor-resumable subscription (`ObserveBus` separating durable `Fact` ring from ephemeral `Stream` ring + `EventStore` bidirectional `list_since`/`list_before` pagination + dual-channel client `ObserveQueue`) to committed facts (`EventAppended`, `TurnFinished`, `BotStatusChanged`, `UsageRecorded`, `SkillsChanged`, `RuntimeChanged`) and live agent `Stream { actor, turn_id, frame }` frames (covering Foreground and on-demand zero-alloc specialist `Bot` streams) with topic, `channel_prefix`, and `bot_ids` filtering plus channel-attributed `ObserveLagged { channel, skipped }`. Strictly non-blocking so slow or crashed observers never stall agent turns and token-streaming bursts never evict committed facts.
5. **`Control`** (operator-facing service surface): Isolated `<namespace>.*` RPC surface routed centrally through `Gateway` (`RemoteControlNamespace`), eliminating ad-hoc per-extension HTTP ports.

**Syscalls (Kernel -> Extension permission-gated host services via Control Plane; declarative `BTreeSet<SyscallScope>` with transparent server-side `ext:<id>:` scoping)**:

1. **`storage`**: Transparently scoped KV (`state.*` with relative keys mapped server-side to `ext:<id>:*` and true keyset cursor pagination) plus content-addressed `BlobStore`.
2. **`timeline_submit`, `timeline_read` & `bot_control`**: Fine-grained split between priority input submission / owned-turn cancellation (`timeline.submit` scoped to `ext:<id>` and `ext:<id>:*` sub-channels with `BeforeInput` re-entrancy guards; `timeline.cancel` scoped strictly to extension-owned channels/turns), read-only event/bot queries (`event.list` with bidirectional `since_id` / `before_id` + `has_more`, `bot.{roster,get,query}`), and opt-in specialist Bot orchestration (`bot_control`: `bot.{spawn,patch,talk,stop,close}` attributed via authentic `BotSender::Source` with `[source: ext:<id> (extension)]` and per-extension `BotRecord.owner` isolation). Non-sensitive read-only introspection (`status`, `model.list`, `capability.list`, `hook.list`, `identity.get`, `usage.summary`, `skill.list`, `skill.get`) is open to any authenticated extension.
3. **`prompt`**: Extension-scoped `StaticSlot` updates (`Zone 0C` / `Zone B0D`, transparently scoped to `ext:<id>:*`, with operator writes to `ext:*` slots rejected) preserving prefix KV-caching.
4. **`inference`**: Controlled invocation of kernel-configured models (omitting `model` defaults to `utility_model`; empty `permissions.inference_models` permits any configured model while a non-empty list acts as an opt-in allowlist) routed through `Oracle` with unified failover, `Telemetry` billing, end-to-end cancellation propagation (HTTP disconnect, server shutdown, token revocation, active session disconnect), and host-owned hot-reloadable `ExtensionInferenceGuardrails` (default concurrency cap `4`, opt-in `max_output_tokens` / RPM / TPM where `0` = unlimited, and optional cold-start `Telemetry`-seeded 24h token/USD budgets).
5. **`secrets`**: Host-managed encrypted `0600` per-namespace credential vault (`XChaCha20-Poly1305` + `HKDF-SHA256` + AAD in `<data-dir>/secrets/<id>.vault`, `O_NOFOLLOW`/`fstat`/`fchmod`, `secret.{get,set,cas,delete,list_keys}`, uniform quotas), deterministically wiped on extension removal.
6. **`identity_sign`**: Domain-separated Ed25519 HSM signing (`identity.sign`) under the machine's active signing key without exposing private key material.
7. **`skills`**: Cloud-authoritative skill write access (`skill.put`, `skill.delete`) for explicitly trusted extensions such as `extensions/workspace`, while read-only `skill.{list,get}` stays open to all authenticated extensions.

### 2. Single-Track Three-Plane Topology & Transport Unification

- O-Machine retains **exactly three planes**: **`Data`**, **`Control`**, and **`Extension`** (deleting the legacy `/v1/capability` endpoint in-place).
- Inside `crates/kernel`, the five Upcall responsibilities remain cleanly separated into peer registries (`CapabilityRegistry`, `SkillRegistry`, `HookRegistry`, `Control` namespace table, `ObserveBus`), connected to external processes via symmetric thin bridges (`RemoteCapability`, `RemoteHook`, `RemoteControlNamespace`, epoch-scoped `RemoteSkillSpec` mounting, and `Observe` streaming) and atomically torn down by `(owner_id, epoch)` on disconnect.
- **Both** server-supervised local extensions (`ws://127.0.0.1:<port>/v1/extension` using ephemeral in-memory least-privilege tokens minted by `ExtensionHost` and revoked immediately on process exit) **and** remote device extensions such as `omn` (`wss://<host>/v1/extension` using paired tokens) share the exact same WebSocket protocol and `ExtensionClient` SDK across macOS, Linux, and Windows.

### 3. Minimal `oms` / `om`, Least-Privilege Manifests, and Anti-Rot Evolution

- **`oms` (`ExtensionHost`)**: Sheds compile-time extension dependencies; supervises `<data-dir>/extensions/<id>/` (`extension.toml` manifest with validated kebab-case `ExtensionId`, multi-arch `[runtime.targets.<os>-<arch>]` binary resolution, declarative `upcalls`/`syscalls`/`hook_points`/`control_provide`/`control_call`/`inference_models` sets, `expected_manifest_sha256` verification, install-time `control_provide` conflict rejection, isolated `0700` data dir) via `process-wrap` process groups, sanitized `env_clear()`, graceful `ExtensionServerFrame::Shutdown` + `SIGTERM` drain before revoking ephemeral memory tokens, transactional stop-before-swap upgrades with `.rollback-*` automatic rollback on failed readiness, event-driven `watch` readiness probing, automatic `BlobStore::delete_unpinned` cleanup of temporary upload bundles, non-UTF-8-safe bounded pipe draining (`host::process`), jittered crash backoff, and built-in `ext.*` hot install/enable/disable/reload/remove RPCs.
- **`om` CLI**: Sheds both compile-time extension dependencies and `kernel` completely; provides built-in `om ext { list | inspect | install | remove | enable | disable | reload | call }` (prompting permission confirmation over all declared `UpcallKind`/`SyscallScope` values on `install` unless `--yes`, pre-checking server `<os>-<arch>` platform compatibility before upload, binding `expected_manifest_sha256` to the audited manifest, caching companion CLIs immutably under `~/.o-machine/extensions/cache/<id>/<version>/<sha256>/om-<id>` with per-machine `bindings.toml` and refcounted GC on remove) plus `git`/`kubectl`-style external subcommand dispatch (`om <name> ...` -> SHA-256-verified cached `om-<name>` or `$PATH`) with full comma-separated multi-endpoint failover `OMACHINE_ENDPOINT`, `OMACHINE_MACHINE_ID`, and `OMACHINE_TOKEN` injection.
- **Unified `crates/sdk` & `extensions/mcp` (`om-ext-mcp`)**: Unified `sdk` (`client` / `ext` / `ext-daemon` / `ext-cli` composable features, zero `kernel` dependency) owns the client facade, high-level `ExtensionClient`/`ExtensionHandler`/`ObserveQueue` runtime, daemon bootstrap, and companion CLI helpers, while `crates/gateway` remains a pure symmetric HTTP/WS transport layer; both `apps/cli` (`om`) and `extensions/mcp` (`om-ext-mcp` shipping `extension.toml` + `oms-ext-mcp` + `om-mcp`) depend exclusively on `sdk` with zero direct `gateway` or `kernel` production dependency.
- **Protocol Evolution**: Handshake capability negotiation starts at `om-ext/0-alpha` during `v0.x` and freezes to `om-ext/1` at `v1.0` after validating `mcp`, `workspace`/`approval`, `memory`, and `scheduler` against the live protocol. Kernel core implements `vLatest` exclusively; any future protocol compatibility adapters stay confined to `crates/gateway` edge layers.

### Positive Consequences

- **True hot-plug ecosystem**: Any language (Rust, TypeScript, Python, Go) can implement an extension and hot-reload in milliseconds without recompiling or restarting `oms`.
- **Zero kernel bloat**: High-risk features such as human-in-the-loop approval, DLP redaction, long-term memory, cron scheduling, IM channels, and MCP all compose cleanly from the same `5 × 9` primitives with zero kernel special cases.
- **Fault & security isolation**: A crashing or misbehaving extension terminates only its own OS process, triggers atomic registry cleanup, and cannot access undeclared Syscalls or internal kernel memory.
- **Uniform local and remote model**: Remote `omn` device nodes inherit `Hook`, `Observe`, and `Control` capabilities automatically on the same plane as local extensions.

### Negative Consequences

- Local extension invocations cross a local loopback WebSocket boundary (~0.1–0.3 ms RTT per IPC call), which is negligible relative to LLM inference and I/O but requires disciplined batching and strict hook timeouts.
- Shipping a complete turnkey experience requires bundling standalone extension binaries (e.g. `oms-ext-mcp`, `om-mcp`) alongside minimal `oms`/`om` in release archives or providing a one-command installer.
- Migrating `extensions/mcp` requires replacing direct in-process `Arc<CapabilityRegistry>` / `Arc<dyn StateStore>` calls with `ExtensionClient` / `OMachineClient` adapters across four staged implementation layers.

## Pros and Cons of the Options

### Option 1: Single-Track `ExtensionPlane` (WS) + `5 × 9` Out-of-Process Contract + Minimal `oms`/`om`

- Good, because it achieves true runtime hot-plug/hot-reload across all languages, supports OS-level child processes (`stdio` MCP, shell/device nodes), eliminates dual-plane/dual-transport maintenance, and protects kernel evolution via pure data contracts.
- Bad, because it introduces an explicit multi-layer migration across `proto`, `kernel`, `gateway`, `server`, `cli`, and `extensions/mcp`.

### Option 2: Separate `/v1/capability` + `/v1/extension` Planes or Dual UDS/WS Listeners

- Good, because `/v1/capability` requires no immediate refactor and local traffic avoids loopback TCP.
- Bad, because it fractures overlapping node/extension lifecycles into duplicate WebSocket/session/cleanup code paths and adds cross-platform UDS/named-pipe listener complexity for negligible (~0.05 ms) latency gain.

### Option 3: WebAssembly Component Model (`wasmtime` + WIT) Only

- Good, because it offers deterministic sandboxing and single-artifact cross-platform `.wasm` binaries.
- Bad, because WASI cannot natively supervise host OS child-process trees (`npx`/`uvx` `stdio` MCP servers, device shells), adds ~15–25 MB VM overhead to minimal `oms`, and imposes heavy WIT boilerplate. (WASM remains an optional future *execution wrapper* for pure-compute extensions behind the same `5 × 9` contract.)

### Option 4: Compile-Time Cargo Features Only

- Good, because it requires minimal plumbing and zero IPC overhead.
- Bad, because end users cannot install or hot-reload extensions without a Rust toolchain and full daemon rebuilds, capping ecosystem adoption.

## Links

- Related ADR: [0004 — O-Machine v1.0 microkernel baseline](0004-microkernel-v1-baseline.md)
- Related ADR: [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md)
- Related ADR: [0007 — First-party MCP adapter (`rmcp 3.12`), single-track dynamic config, and `ControlNamespace` seam](0007-mcp-adapter-and-control-namespaces.md)
- Related ADR: [0010 — Per-device channel isolation, dedicated read-only `WS /v1/observe`, and host `OracleHost` overlays](0010-remote-oracle-readonly-observe-and-channel-isolation.md)
- Related ADR: [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md) (renames Upcall `Observe` to `Signal` and adds `signal_emit` + Channel 2 custom signals)
- Related ADR: [0012 — Declarative extension configuration (`[config]` / `[[config.fields]]`), isolated `ext.vault` storage, and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md) (adds manifest `[config]` / `[[config.fields]]`, isolated `ext.vault`, `NeedsConfig` supervision, and `ConfigChanged` hot reload without adding new Upcalls or Syscalls)
- Architecture overview: [Architecture](../architecture.md)
- Linux Netfilter hook architecture (fixed topological boundary model): https://www.netfilter.org/documentation/HOWTO/netfilter-hacking-HOWTO-3.html
- Language Server Protocol capability negotiation model: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#initialize
