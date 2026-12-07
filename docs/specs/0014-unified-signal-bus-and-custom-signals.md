# Unified Signal Bus (`Observe` → `Signal`) and Asynchronous Custom Signals

Artifact-Version: 1
Status: Implemented

## Intent

Unify O-Machine's asynchronous real-time notification and inter-extension Pub/Sub layer under a single neutral domain vocabulary (**`Signal`**) across the entire `om-ext/0-alpha` workspace with zero legacy `Observe` aliases, and deliver production-solid **Channel 2 (Asynchronous Custom Signal Bus)** on the shortest logical path ([ADR 0011](../decisions/0011-unified-signal-bus-and-inter-extension-pubsub.md)):

1. **Workspace-Wide Canonical Unification (`Observe` → `Signal`)**: Replace `Observe*` symbols, `WS /v1/observe`, `UpcallKind::Observe`, and `ExtensionHandler::on_observe` everywhere with canonical `Signal*`, `WS /v1/signal`, `UpcallKind::Signal`, and `ExtensionHandler::on_signal`, keeping durable tape `Event` (`EventStore`) strictly separate from real-time asynchronous `Signal` (`SignalBus`).
2. **Tri-Channel Physical Blast-Radius Isolation (`Fact > Custom > Stream`)**: Upgrade both kernel `SignalBus` and SDK `SignalQueue` to three physically isolated bounded channels so runaway custom broadcasts can never evict kernel facts and LLM token streams can never evict custom signals.
3. **Production-Solid Custom Signal Pub/Sub (`signal.emit`, `signal.list`, `om signal`)**: Provide namespace-owned `signal_emit = ["<ns>"]` permissions, CloudEvents-aligned `Signal::Custom(Box<CustomSignal>)` envelopes, `exclude_self` echo suppression, `64 KiB` payload cap, hot-reloadable `signal_max_hops` causal-chain loop protection, deterministic `Clock`-backed sliding-window `signal_max_emits_per_minute` rate limiting, live `signal.list` catalog introspection, ergonomic `ExtensionSignalContext` auto-propagating `parent_signal_id`, and first-class `om signal { list | emit | watch }` CLI commands.

Non-goals: durable/persisted signal queues in SQLite (durable state stays in `StateStore` / `EventStore`; guaranteed request/reply commands use Channel 1 `control_call` / `bot.talk --idempotency-key`), legacy `Observe` wire/SDK shims, or domain-specific memory/scheduler logic in `crates/kernel`.

## Contract

1. **Canonical `proto::signal` & `proto::permissions` Contracts**:
   - `SignalChannel::{Fact, Custom, Stream}`, `SignalTopic::{Events, Turns, Bots, Usage, Skills, Runtime, Custom, Stream}`, `RuntimeChangeKind::Signals`, `Signal::Custom(Box<CustomSignal>)` (`id`, `name`, `source`, `ts_ms`, `payload`, `hop`, `parent_signal_id`, `correlation_id`), `SignalSpec`, `SignalSummary`, `SignalEmitRequest`, `SignalEmitReceipt`, and `DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES = 65_536`.
   - `SignalFilter` supports `topics`, `channel_prefix`, `bot_ids`, `custom_patterns`, and `exclude_self`, with `validate()`, `wants_facts()`, `wants_custom()`, `wants_stream()`, and `matches_for(&signal, subscriber)`.
   - `RESERVED_CONTROL_NAMESPACES` and `RESERVED_CLI_COMMANDS` include `"signal"`; `UpcallKind::Signal` (`"signal"`) replaces `Observe`; `ExtensionPermissions.signal_emit: BTreeSet<String>` authorizes emission for non-reserved `<ext_id>` / `<ext_id>-*` namespaces (valid without `UpcallKind::Signal` for emit-only extensions); `ExtensionRegistration` carries `signal_filter: Option<SignalFilter>` and `signal_specs: Vec<SignalSpec>`.
   - `RuntimeConfigView` / `RuntimeConfigPatch` expose hot-reloadable `signal_max_hops` (`1..=32`, default `4`) and `signal_max_emits_per_minute` (`0` = unlimited, default `600`).
2. **Kernel 3-Ring `SignalBus` & Control Plane `signal.{emit,list}`**:
   - `kernel::signal::SignalBus` maintains three physically isolated broadcast rings (`fact` cap `2_048`, `custom` cap `2_048`, `stream` cap `512`) with strict `Fact > Custom > Stream` priority in `SignalSubscription::{recv, try_recv}` and per-channel `SignalRecv::Lagged`.
   - `kernel::gateway::control::signal` implements:
     - Public read-only `"signal.list"` returning live extension-declared `SignalSummary` specs (mounted/unmounted transactionally by `(source_id, epoch)` with `RuntimeChangeKind::Signals`).
     - `"signal.emit"` validating `is_valid_signal_name`, enforcing `perms.allows_signal_emit` (for extensions), `64 KiB` serialized payload ceiling, deterministic `Clock`-backed 60s sliding-window `SignalEmitLimiter` (`KernelError::SignalRateLimited` -> `GatewayError::RateLimited`), and bounded `SignalCausalTracker` (`4_096` entries, monotonic `sig_<n>` IDs, `signal_max_hops` -> `KernelError::SignalHopLimitExceeded`), stamping authoritative `source: Actor` and `ts_ms` before non-blocking `SignalBus::publish_custom`.
   - `Gateway::{open_signal_stream, resubscribe_signals}` validate `SignalFilter` and pass `Some(auth.policy.to_actor())` so `exclude_self` applies uniformly on `WS /v1/signal` and `WS /v1/extension`.
3. **Gateway Transport (`WS /v1/signal`), SDK (`SignalQueue` & `ExtensionSignalContext`), Host & CLI (`om signal`)**:
   - `crates/gateway` serves `WS /v1/signal` (`PATH_SIGNAL`), maps `SignalRateLimited` / `"signal_rate_limited"` to `GatewayError::RateLimited`, and exposes `OMachineClient::{signals(), connect_signals(), connect_signals_resilient()}` + `ExtensionSender::subscribe_signals()`.
   - `crates/sdk` upgrades `SignalQueue` to 3 isolated pipes (`Fact > Custom > Stream`), exposes `ExtensionHandler::{on_signal(&self, signal: Signal, ctx: ExtensionSignalContext), on_signal_lagged(&self, channel: SignalChannel, skipped: u64)}`, auto-propagates `parent_signal_id` in `ExtensionSignalContext::emit_signal`, and provides `ExtensionCallContext::emit_signal`.
   - `apps/server` rejects cross-extension `signal_emit` namespace collisions at install time in `ExtensionDiskRegistry::check_namespace_conflicts`, updates `OracleHost` to `Weak<SignalBus>`, and updates `scripts/build-extension-bundle.mjs` to include `signal_emit`.
   - `apps/cli` adds `om signal { list | emit <name> [payload_json] [--parent <id>] | watch [--topic ...] [--pattern ...] [--bot ...] [--channel-prefix ...] [--exclude-self] [--limit <N>] }`, extends `om config patch` with `--signal-max-hops` and `--signal-max-emits-per-minute`, renders `Signal Max Hops` / `Signal Emit Rate` in `om config show`, and renders `Signal Emit` in extension permission cards.

## Plan

1. Replace `proto::observe` with `proto::signal`, add `signal_emit` permissions/validators, runtime config guardrails, and wire frame renames (`crates/proto`).
2. Implement 3-ring `kernel::signal::SignalBus`, `SignalCausalTracker`, `SignalEmitLimiter`, `signal.{emit,list}`, and `Gateway` signal catalog & subscription hooks (`crates/kernel`).
3. Rename gateway `WS /v1/observe` -> `WS /v1/signal`, add `SignalsApi`, upgrade `sdk` `SignalQueue` to 3 pipes, and introduce `ExtensionSignalContext` (`crates/gateway`, `crates/sdk`).
4. Update `host`, `apps/server` (`OracleHost` + install-time `signal_emit` conflict guard), `apps/cli` (`om signal`, `om config`, `om bot watch`, permission cards), `extensions/{workspace,mcp}`, and `scripts/build-extension-bundle.mjs`.
5. Record ADR 0011 and Spec 0014, synchronize all living docs and specs, audit zero leftover `Observe*` symbols, and run full verification gates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features server -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features client -- -D warnings`
- `cargo clippy -p om-ext-mcp --no-default-features --features client --all-targets -- -D warnings`
- `cargo clippy -p om-ext-mcp --no-default-features --features host --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Proto `Signal` contracts, `signal_emit` permissions, runtime config guardrails, & unit tests: [crates/proto/src/signal.rs](../../crates/proto/src/signal.rs), [crates/proto/src/permissions.rs](../../crates/proto/src/permissions.rs), [crates/proto/src/extension.rs](../../crates/proto/src/extension.rs), [crates/proto/src/runtime.rs](../../crates/proto/src/runtime.rs), [crates/proto/src/wire.rs](../../crates/proto/src/wire.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs)
- Kernel 3-ring `SignalBus`, `SignalCausalTracker`, `SignalEmitLimiter`, `signal.{emit,list}`, & integration suites: [crates/kernel/src/signal.rs](../../crates/kernel/src/signal.rs), [crates/kernel/src/gateway/control/signal.rs](../../crates/kernel/src/gateway/control/signal.rs), [crates/kernel/src/gateway/control/authorize.rs](../../crates/kernel/src/gateway/control/authorize.rs), [crates/kernel/src/gateway/extension/mod.rs](../../crates/kernel/src/gateway/extension/mod.rs), [crates/kernel/src/runtime/config.rs](../../crates/kernel/src/runtime/config.rs), [crates/kernel/tests/unit/hook.rs](../../crates/kernel/tests/unit/hook.rs), [crates/kernel/tests/integration/extension_primitives.rs](../../crates/kernel/tests/integration/extension_primitives.rs)
- Gateway `WS /v1/signal` + `SignalsApi` & SDK 3-pipe `SignalQueue` + `ExtensionSignalContext`: [crates/gateway/src/server/signal.rs](../../crates/gateway/src/server/signal.rs), [crates/gateway/src/client/signal.rs](../../crates/gateway/src/client/signal.rs), [crates/gateway/src/client/api/signals.rs](../../crates/gateway/src/client/api/signals.rs), [crates/gateway/tests/integration/signal_plane.rs](../../crates/gateway/tests/integration/signal_plane.rs), [crates/sdk/src/ext/signal.rs](../../crates/sdk/src/ext/signal.rs), [crates/sdk/src/ext/mod.rs](../../crates/sdk/src/ext/mod.rs), [crates/sdk/tests/integration/extension_client.rs](../../crates/sdk/tests/integration/extension_client.rs)
- Server install-time conflict check, CLI `om signal` & `om config`, extensions, & bundler: [apps/server/src/extensions/registry.rs](../../apps/server/src/extensions/registry.rs), [apps/server/tests/integration/extension_host.rs](../../apps/server/tests/integration/extension_host.rs), [apps/cli/src/cli/signal.rs](../../apps/cli/src/cli/signal.rs), [apps/cli/src/cli/config.rs](../../apps/cli/src/cli/config.rs), [apps/cli/src/cli/ui/runtime.rs](../../apps/cli/src/cli/ui/runtime.rs), [apps/cli/tests/integration/cli_end_to_end.rs](../../apps/cli/tests/integration/cli_end_to_end.rs), [extensions/workspace/extension.toml](../../extensions/workspace/extension.toml), [extensions/workspace/src/handler.rs](../../extensions/workspace/src/handler.rs), [scripts/build-extension-bundle.mjs](../../scripts/build-extension-bundle.mjs)
