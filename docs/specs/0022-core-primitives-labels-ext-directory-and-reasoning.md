# Core Microkernel Primitives: `Bot.labels`, Single-Track `ext.*` Directory & `interface` Reflection, `ReasoningEffort` + Per-Bot Models, and `Event.idempotency_key`

Artifact-Version: 1
Status: Implemented

## Intent

Upgrade O-Machine's pure microkernel (`crates/proto`, `crates/kernel`, and backing adapters `crates/storage` / `crates/oracle`) with four minimal, orthogonal, semantic-free OS primitives while eliminating dual-track paths and inverted host dependencies:

1. **K4 (`Event.idempotency_key`)**: Surface normalized caller idempotency correlation keys on `Event` across all three timelines (`Channel`, `Foreground`, `Bot`) with zero SQLite schema migration, deterministically stripping `Timeline::Foreground`'s internal `"{len}:{source_id}:"` deduplication prefix.
2. **K2 (Unified kernel-owned `ext.*`, `ExtensionSupervisor` port, and `ControlServiceSpec.interface`)**: Decouple instance routing `namespace` from protocol family `interface`; move authoritative `ext.*` dispatch and online/offline extension directory into `crates/kernel::gateway` backed by `TokenStore`, `ExtensionPlaneState`, and `StateStore["kernel:ext:peer:<id>"]`, with `apps/server::ExtensionHost` attached via a pure-data `Weak<dyn ExtensionSupervisor>` port; replace flat supervised-only fields on `ExtensionSummary` with tagged `ExtensionManagement::{Supervised, External}` and optional `ExtensionDetail.{manifest, installed_at_ms}`.
3. **K3 (Single-track `ReasoningEffort`, `ModelSpec.supports_reasoning`, `Oracle::route_aliases`, and symmetric Foreground/Bot overrides)**: Replace all bare-string `reasoning_effort` fields and fallback heuristics with one exhaustive `ReasoningEffort::{Off, Low, Medium, High, Max}` enum (`"off"`..`"max"`), expose three-state `ModelSpec.supports_reasoning: Option<bool>`, separate `Oracle::route_aliases()` from full catalog `Oracle::models()` to protect Foreground `Zone 0B` KV-Cache, and support `default_reasoning_effort`, `bot_reasoning_effort`, and per-Bot `{ model, reasoning_effort }` overrides (keeping compaction at `reasoning_effort: None`).
4. **K1 (`Bot.labels`, `ctx.bot_labels()`, and `Signal::BotUpdated`)**: Add bounded semantic-free `labels: BTreeMap<String, String>` (`<= 32` entries) with normalized SQLite index table `bot_labels`, `BotQuery.labels` exact-`AND` filtering, `ext:<other>:` / `kernel:*` write guards via symmetric `BotPool::{spawn, patch}(&self, sender: &BotSender, ...)`, zero-copy `Arc` propagation on `InvokeContext` / `HookContext` -> `ExtensionServerFrame::{CapabilityInvoke, HookInvoke}` -> `sdk::ExtensionCallContext::bot_labels()`, and real-time `Signal::BotUpdated` broadcasts on `spawn` and `patch`.

Non-goals:
- Introducing business-domain entities (`Project`, `Workspace`, `Repo`, `Approval`, `Folder`) into `crates/proto` or `crates/kernel`.
- Adding speculative cross-extension snapshot RPCs (`ext.snapshot.*`) or modifying `Hook*Payload` structs.
- Adding `bot.reopen`, `bot.fork`, or label filtering on high-frequency `SignalFilter` streaming paths.

## Contract

1. **K4 — `Event.idempotency_key`**:
   - `proto::event::Event` exposes `#[serde(default, skip_serializing_if = "Option::is_none")] pub idempotency_key: Option<String>`.
   - `proto::event::expose_event_idempotency_key(stream, source, stored_key)` strips `"{source.id.len()}:{source.id}:"` strictly for `EventStream::Foreground` and preserves raw keys on `Channel` and `Bot`.
   - `SqliteEventStore` and `InMemoryEventStore` populate `Event.idempotency_key` uniformly across `append`, `list_since`, `list_before`, `range`, and `Signal::EventAppended`.
2. **K2 — Single-Track `ext.*`, `ExtensionSupervisor`, & `interface`**:
   - `ControlServiceSpec` and `ControlServiceSummary` carry `interface: Option<String>` validated by `proto::permissions::is_valid_control_interface` (`1..=30` `[a-z0-9-]`).
   - `ExtensionRegistration` carries optional self-descriptive `name`, `description` (<=512 bytes), `version`, and `platform`.
   - `ExtensionSummary` replaces flat supervised fields with `management: ExtensionManagement::{Supervised { .. }, External { persisted, token_ids }}` and surfaces `platform`, `last_seen_at`, `control_namespaces`, and `interfaces`; `ExtensionDetail` sets `manifest: Option<ExtensionManifest>` and `installed_at_ms: Option<i64>`.
   - `Gateway` owns `ext.*` dispatch (`ext.list` and `ext.get` public read-only via `is_public_readonly_control_op`, stripping `stderr_tail` for extension callers; `TokenRevoked` GC; `RuntimeChangeKind::Extensions` on connect/disconnect) and delegates supervision actions to `Option<Weak<dyn ExtensionSupervisor>>`.
3. **K3 — `ReasoningEffort`, `supports_reasoning`, `route_aliases`, & Symmetric Overrides**:
   - `proto::oracle::ReasoningEffort::{Off, Low, Medium, High, Max}` serializes 1:1 as `"off" | "low" | "medium" | "high" | "max"`.
   - `ModelSpec.supports_reasoning: Option<bool>` (`Some(false)` explicitly rejects non-`Off` effort; `None` permits passthrough and `ModelOverride.supports_reasoning` overrides).
   - `KernelConfig` / `RuntimeConfigView` / `RuntimeConfigPatch` carry four independent `*_reasoning_effort` knobs (`default_reasoning_effort`, `bot_reasoning_effort`, `utility_reasoning_effort`, `arbiter_reasoning_effort`, unified under `proto::oracle::ModelSlot` per [ADR 0031](../decisions/0031-four-slot-model-routing-and-explicit-inference-target.md)); `BotRecord` / `BotSummary` / `BotSpawnRequest` / `BotPatch` carry `model` and `reasoning_effort`.
   - Bot inference, window sizing, multimodal MIME checks, and step compaction use `effective_model`; history compaction always passes `reasoning_effort: None`, while `status_note` distillation uses `ModelSlot::Utility` (`utility_model`, `utility_reasoning_effort`).
   - `Oracle::route_aliases(&self) -> Vec<String>` powers `StatusSnapshot.route_aliases`, `model.list`, and Foreground's `# Available Bot Model Routes` via `TurnSurface` / `runtime/prompt.rs` without dumping full catalog models.
4. **K1 — `Bot.labels`, `ctx.bot_labels()`, & `Signal::BotUpdated`**:
   - `MAX_BOT_LABELS = 32`, key `1..=64` ASCII `[a-z0-9_.:/-]` (alphanumeric ends, no `..` or `//`), value `1..=128` trimmed non-control UTF-8; `ExtensionId::label_prefix()` returns `"ext:<id>:"`.
   - `BotPool::spawn(&self, sender: &BotSender, req: BotSpawnRequest)` and `BotPool::patch(&self, sender: &BotSender, bot_id: &BotId, patch: BotPatch)` reject `"kernel:*"` for all external callers and `"ext:<other>:"` for extension callers, persist `bots.labels_json` + `bot_labels` index table atomically (SQLite Migration `0002`), and emit `Signal::BotUpdated { bot: Box<BotSummary> }`.
   - `InvokeContext.bot_labels` / `HookContext.bot_labels` (`Arc<BTreeMap<String, String>>`), `ExtensionServerFrame::{CapabilityInvoke, HookInvoke}.bot_labels`, and `sdk::ExtensionCallContext::bot_labels()` deliver read-only Bot labels at `0ms` without polluting `Zone B0` or `Hook*Payload`.
   - Built-ins `spawn`, `patch_bot`, and `query_bots` plus `foreground/prompt.rs` / `bot/prompt.rs` expose `model`, `reasoning_effort`, and `labels` symmetrically.

## Plan

Execute in four atomic verified commits on `main` followed by full-chain reconciliation:
1. Commit 1: Spec `0022`, ADR `0021`, and K4 (`Event.idempotency_key` across `proto`, `storage`, `kernel`).
2. Commit 2: K2 (`ControlServiceSpec.interface`, `ExtensionManagement`, kernel `ext.*` + `ExtensionSupervisor`, `apps/server` `ControlNamespace` deletion, first-party extension `.with_interface(...)`, CLI rendering).
3. Commit 3: K3 (`ReasoningEffort`, `ModelSpec.supports_reasoning`, SQLite Migration `0002`, 4 Oracle protocol adapters, `Oracle::route_aliases`, symmetric Foreground/Bot overrides, builtins & CLI).
4. Commit 4: K1 (`Bot.labels`, SQLite `bot_labels` indexing, `BotPool::{spawn, patch}` symmetry, `ctx.bot_labels()` envelope propagation, `Signal::BotUpdated`, builtins, prompts, CLI).
5. Reconciliation: Line-by-line audit against design matrix, dead-code purge, flip Spec `0022` to `Implemented` with repository evidence links, push and verify CI green.

## Verification

- `cargo fmt --all -- --check`
- `node scripts/run-gates.mjs`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo test --doc --workspace --all-features`
- Dedicated unit and integration suites covering K1–K4 across `proto`, `storage` (canonical pre-1.0 SQLite schema), `oracle` (all 4 protocols), `kernel`, `gateway`, `sdk`, `apps/server`, and `apps/cli`.

## Evidence

- Decision record: [ADR 0021](../decisions/0021-core-primitives-labels-ext-directory-and-reasoning.md)
- K4 (`Event.idempotency_key` & `expose_event_idempotency_key`):
  - Contract & unit tests: [crates/proto/src/event.rs](../../crates/proto/src/event.rs), [crates/proto/tests/unit/event.rs](../../crates/proto/tests/unit/event.rs)
  - SQLite & in-memory parity + conformance: [crates/storage/src/sqlite/event.rs](../../crates/storage/src/sqlite/event.rs), [crates/storage/src/in_memory/event.rs](../../crates/storage/src/in_memory/event.rs), [crates/storage/tests/integration/conformance/event_store.rs](../../crates/storage/tests/integration/conformance/event_store.rs)
- K2 (Single-track `ext.*`, `ExtensionSupervisor`, `ExtensionManagement`, & `ControlServiceSpec.interface`):
  - Protocol & validators: [crates/proto/src/control.rs](../../crates/proto/src/control.rs), [crates/proto/src/extension/mod.rs](../../crates/proto/src/extension/mod.rs), [crates/proto/src/wire.rs](../../crates/proto/src/wire.rs)
  - Kernel-owned `ext.*` router, 3-source merge, `TokenRevoked` GC & `ExtensionSupervisor` port: [crates/kernel/src/gateway/control/ext.rs](../../crates/kernel/src/gateway/control/ext.rs), [crates/kernel/src/gateway/extension/supervisor.rs](../../crates/kernel/src/gateway/extension/supervisor.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
  - Host adapter & first-party `.with_interface(...)`: [apps/server/src/extensions/mod.rs](../../apps/server/src/extensions/mod.rs), [apps/server/src/oracle_host.rs](../../apps/server/src/oracle_host.rs), [apps/cli/src/cli/ext.rs](../../apps/cli/src/cli/ext.rs)
- K3 (`ReasoningEffort`, `ModelSpec.supports_reasoning`, `Oracle::route_aliases`, per-Bot overrides, & SQLite `v2` migration):
  - Enum & protocol adapters (4 vendors): [crates/proto/src/oracle.rs](../../crates/proto/src/oracle.rs), [crates/oracle/src/router.rs](../../crates/oracle/src/router.rs), [crates/oracle/tests/integration/anthropic.rs](../../crates/oracle/tests/integration/anthropic.rs), [crates/oracle/tests/integration/gemini.rs](../../crates/oracle/tests/integration/gemini.rs), [crates/oracle/tests/integration/openai_chat.rs](../../crates/oracle/tests/integration/openai_chat.rs), [crates/oracle/tests/integration/openai_responses.rs](../../crates/oracle/tests/integration/openai_responses.rs), [crates/oracle/tests/integration/router.rs](../../crates/oracle/tests/integration/router.rs)
  - SQLite schema & backup safety test (squashed into canonical pre-1.0 `0001_initial.sql`): [crates/storage/src/sqlite/migrations/sql/0001_initial.sql](../../crates/storage/src/sqlite/migrations/sql/0001_initial.sql), [crates/storage/tests/integration/sqlite_fs.rs](../../crates/storage/tests/integration/sqlite_fs.rs)
  - Kernel validation, Foreground `Zone 0B`, Bot overrides & compaction isolation: [crates/kernel/src/oracle.rs](../../crates/kernel/src/oracle.rs), [crates/kernel/src/bot/pool.rs](../../crates/kernel/src/bot/pool.rs), [crates/kernel/tests/integration/bot_lifecycle.rs](../../crates/kernel/tests/integration/bot_lifecycle.rs)
- K1 (`Bot.labels`, `bot_labels` index, `ctx.bot_labels()`, & `Signal::BotUpdated`):
  - Validators, `ExtensionId::label_prefix()`, & `Signal::BotUpdated`: [crates/proto/src/store.rs](../../crates/proto/src/store.rs), [crates/proto/src/id.rs](../../crates/proto/src/id.rs), [crates/proto/src/signal.rs](../../crates/proto/src/signal.rs), [crates/proto/tests/unit/id.rs](../../crates/proto/tests/unit/id.rs)
  - Dual-write storage & `AND` query conformance: [crates/storage/src/sqlite/bot.rs](../../crates/storage/src/sqlite/bot.rs), [crates/storage/src/in_memory/bot.rs](../../crates/storage/src/in_memory/bot.rs), [crates/storage/tests/integration/conformance/bot_store.rs](../../crates/storage/tests/integration/conformance/bot_store.rs)
  - Kernel guards, zero-copy `Arc` propagation, builtins, prompts, SDK `ctx.bot_labels()`, & CLI: [crates/kernel/src/bot/pool.rs](../../crates/kernel/src/bot/pool.rs), [crates/kernel/src/builtins.rs](../../crates/kernel/src/builtins.rs), [crates/sdk/src/ext/context.rs](../../crates/sdk/src/ext/context.rs), [crates/sdk/tests/integration/extension_client.rs](../../crates/sdk/tests/integration/extension_client.rs), [apps/cli/src/cli/bot.rs](../../apps/cli/src/cli/bot.rs)
