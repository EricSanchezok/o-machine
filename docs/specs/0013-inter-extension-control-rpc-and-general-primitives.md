# Inter-Extension Control RPC and General Microkernel Primitives

Artifact-Version: 1
Status: Implemented

## Intent

Equip O-Machine's `om-ext/0-alpha` microkernel with three orthogonal, domain-neutral primitives enabling composable out-of-process extension ecosystems without leaking any domain-specific policy (`memory`, `scheduler`, etc.) into kernel code:

1. **Cross-Extension Control Plane RPC + Live Service Introspection (`control_provide` / `control_call` / `control.list`)**: Extensions expose self-described `<namespace>.*` services and invoke other extensions' Control Plane services through the kernel gateway with single-track authorization, unforgeable `Actor::Extension` identity, `<1ms` cycle detection, and configurable `control_max_hops`.
2. **Minimalist Global `SyscallScope::BotControl` + Crash-Safe `bot.talk` Idempotency**: Eliminate hardcoded per-owner bot mutation guards so `bot_control` maps 1:1 to global `bot.*` operations (while keeping `event.list` transcript privacy gated by `timeline_read`), and add optional `idempotency_key` deduplication to `bot.talk` backed by the existing `EventStore` unique index.
3. **Unified `AgentExposure` Across `CapabilityGroup` and `StaticSlot`**: Replace `CapabilityExposure` with canonical `AgentExposure { Foreground, Bot, Both }` and mount `StaticSlot.exposure` (default `Both`) symmetrically across Foreground `Zone 0C` and Bot `Zone B0D` (intersected with Stage-2 `BotPolicy::static_slots`).

## Contract

1. **Symmetric Control Permissions (`extension.toml` & `ExtensionPermissions`)**:
   - `control_provide`: non-reserved namespaces this extension registers under `UpcallKind::Control` (each equal to `<ext_id>` or `<ext_id>-*`; `"control"` is reserved alongside `"ext"`, `"oracle"`, `"signal"`, etc.).
   - `control_call`: allowed non-reserved external Control Plane call patterns (`"*"`, `"<ns>.*"`, or `"<ns>.<action>"`). Strictly disjoint from `RESERVED_CONTROL_NAMESPACES` so `syscalls` remains the single authority for kernel built-ins even when `control_call` contains `"*"`, and does NOT implicitly authorize self-calls into the extension's own `control_provide` namespace.
   - `ExtensionRegistration.control_services: Vec<ControlServiceSpec>` (bounded by `MAX_CONTROL_SERVICES_PER_EXTENSION`, `MAX_CONTROL_ACTIONS_PER_SERVICE`, `MAX_CONTROL_DESCRIPTION_BYTES`, `MAX_CONTROL_SCHEMA_BYTES`) declares service `description` and `actions: Vec<ControlActionSpec>` (including populated 13-action `oracle` and 7-action `ext` host specs), exposed via public read-only `"control.list"`, `StatusSnapshot.control_services`, and `om control list`.
   - `ControlRequest.{parent_call_id, parent_signal_id}` (auto-propagated by `ExtensionCallContext` and `ExtensionSignalContext` via `ControlCallMeta`) binds child calls to verified active `ActiveControlFrame`s: forged caller IDs fail with `unauthorized`, synchronous cycles and direct self-calls (`A -> ... -> A`) fail in `<1ms` with `control_cycle_detected`, chains exceeding `[kernel].control_max_hops` (`4` default, `1..=32`) fail with `control_hop_limit_exceeded`, root `CancelToken` / revocation / disconnect cascades `ControlCancel` through every hop, and downstream hops inherit the remaining deadline (`timeout_at`).
   - `GatewayError::Control { op, code, message, retryable }` preserves exact kernel/extension error codes and retryability losslessly (including retryable `KernelError::ControlOverloaded` from SDK `UpcallDispatcher` admission shedding).
2. **Global `BotControl` & Singleflight Crash-Safe `bot.talk` Idempotency**:
   - `SyscallScope::BotControl` authorizes `bot.{roster,get,query,spawn,patch,talk,stop,close}` across all Bots regardless of `BotRecord.owner` (`owner` remains attribution metadata and still bounds `event.list("bot:<own_id>")` when `SyscallScope::TimelineRead` is absent).
   - `BotTalkRequest.idempotency_key` deduplicates concurrent in-flight requests via singleflight `IdempotencyState::{InFlight, Accepted}` (preventing false `delivered: true` when a leader fails), RAII `UnpersistedEnvelopesGuard`, atomic `BotSlot::{Activating, Active}` activation, and durable `EventStore::contains_idempotency_key` (zero DB migrations), returning `BotTalkReceipt { bot_id, delivered, created }`.
3. **Unified `AgentExposure` & Operator-First `StaticSlot` Quotas**:
   - Single `proto::AgentExposure { Foreground, Bot, Both }` enum governs both `CapabilityGroup` (default `Bot`) and `StaticSlot` (default `Both`).
   - `slot.put` and `om slot set [--exposure <foreground|bot|both>]` preserve existing exposure when `--exposure` is omitted on update, render operator slots strictly before `ext:*` slots within `max_static_slot_bytes` (`96 KiB` default), enforce per-extension `MAX_SLOTS_PER_EXTENSION (16)` and `MAX_SLOT_BYTES_PER_EXTENSION (16 KiB)` quotas (advertised to extensions via `ExtensionFeature::SlotQuota16k`; legacy `oms <= v0.1.6` hosts enforce `LEGACY_MAX_SLOT_BYTES_PER_EXTENSION` `8 KiB`), and return extension-scoped `slots_count`.

## Plan

1. Update `crates/proto` contracts and validators: replace legacy namespace APIs with unified `ControlService*` (`control_provide`, `control_call`, `ControlServiceSpec`, `ControlActionSpec`, `ControlServiceSummary`, `StatusSnapshot.control_services`), add `ControlRequest.{parent_call_id, parent_signal_id}`, `RuntimeConfigView::control_max_hops`, `BotTalkRequest::idempotency_key`, `BotTalkReceipt`, and unify `CapabilityExposure` -> `AgentExposure` across `CapabilityGroup` and `StaticSlot`.
2. Add zero-migration `EventStore::contains_idempotency_key` in `crates/kernel` and `crates/storage` (`InMemoryEventStore` and `SqliteEventStore` backed by existing `idx_events_stream_idem`) with conformance tests.
3. Implement kernel Control RPC routing, live `control.list` introspection, unforgeable `ActiveControlFrame` cycle/hop guards, global `SyscallScope::BotControl` (deleting `ensure_extension_owns_bot` and owner list filters), causal-order-preserving `BotPool::talk` deduplication, and `StaticSlot` exposure filtering in `Foreground` (`Zone 0C`) and `Bot` (`Zone B0D`).
4. Update `crates/gateway`, `crates/sdk` (`ExtensionCallContext::call_control`), `apps/server`, `apps/cli` (`om control list`, `om slot set --exposure`, `om bot talk --idempotency-key`), built-in extensions (`extensions/mcp`, `extensions/workspace`), bundle tooling, and documentation.
5. Verify formatting, strict clippy across feature permutations, full workspace tests, and governance/hygiene gates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features server -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features client -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Proto contracts & validators: [crates/proto/src/permissions.rs](../../crates/proto/src/permissions.rs), [crates/proto/src/extension/mod.rs](../../crates/proto/src/extension/mod.rs), [crates/proto/src/control.rs](../../crates/proto/src/control.rs), [crates/proto/src/capability.rs](../../crates/proto/src/capability.rs), [crates/proto/src/runtime.rs](../../crates/proto/src/runtime.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs)
- Kernel router, cycle/hop guard, global `BotControl`, `bot.talk` idempotency, & `StaticSlot` exposure: [crates/kernel/src/gateway/control/mod.rs](../../crates/kernel/src/gateway/control/mod.rs), [crates/kernel/src/gateway/control/authorize.rs](../../crates/kernel/src/gateway/control/authorize.rs), [crates/kernel/src/gateway/control/bot.rs](../../crates/kernel/src/gateway/control/bot.rs), [crates/kernel/src/bot/pool.rs](../../crates/kernel/src/bot/pool.rs), [crates/kernel/src/gateway/extension/pending.rs](../../crates/kernel/src/gateway/extension/pending.rs), [crates/kernel/tests/integration/extension_primitives.rs](../../crates/kernel/tests/integration/extension_primitives.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs), [crates/kernel/tests/integration/observability.rs](../../crates/kernel/tests/integration/observability.rs), [crates/kernel/tests/integration/bot_lifecycle.rs](../../crates/kernel/tests/integration/bot_lifecycle.rs)
- Storage zero-migration idempotency check: [crates/storage/src/in_memory/event.rs](../../crates/storage/src/in_memory/event.rs), [crates/storage/src/sqlite/event.rs](../../crates/storage/src/sqlite/event.rs), [crates/storage/tests/integration/conformance/event_store.rs](../../crates/storage/tests/integration/conformance/event_store.rs)
- Gateway client, SDK `ExtensionCallContext::call_control` / `UpcallDispatcher`, & CLI (`om control list`, `om slot set --exposure`, `om bot talk --idempotency-key`): [crates/sdk/src/ext/context.rs](../../crates/sdk/src/ext/context.rs), [crates/sdk/src/ext/dispatch.rs](../../crates/sdk/src/ext/dispatch.rs), [crates/sdk/src/ext/mod.rs](../../crates/sdk/src/ext/mod.rs), [crates/sdk/tests/integration/extension_client.rs](../../crates/sdk/tests/integration/extension_client.rs), [apps/cli/src/cli/control.rs](../../apps/cli/src/cli/control.rs), [apps/cli/src/cli/slot.rs](../../apps/cli/src/cli/slot.rs), [apps/cli/src/cli/bot.rs](../../apps/cli/src/cli/bot.rs)
