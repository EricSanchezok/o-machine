# First-Party Single-Bot Todo Extension (`extensions/todo`)

Artifact-Version: 1
Status: Implemented

## Intent

Deliver O-Machine's first-party hot-pluggable single-Bot working-state todo extension (`extensions/todo`, package `om-ext-todo`: `extension.toml` + `oms-ext-todo` + `om-todo`) on top of `crates/sdk`, `crates/host`, and `crates/proto` ([ADR 0027](../decisions/0027-todo-extension-architecture.md), [ADR 0021](../decisions/0021-core-primitives-labels-ext-directory-and-reasoning.md), [ADR 0022](../decisions/0022-dynamic-capability-linking-and-surface-driven-prompts.md), [ADR 0023](../decisions/0023-agent-native-tool-surface-and-output-projections.md)) with zero changes to `crates/*` or `apps/*`.

Non-goals:
- Adding any Foreground LLM tool or injecting Foreground `BeforeInfer` context (strictly single-Bot working state; operator/UI visibility lives on Control Plane, `SignalBus`, and `om-todo`).
- Requesting any kernel syscall (`syscalls = []`) or performing LLM inference inside `oms-ext-todo`.
- Cross-Bot shared task boards, dependency DAGs, or hard-blocking `final_response` when unfinished items remain.

## Contract

### 1. Manifest, Least-Privilege Permissions, `[config]`, & Crate Layering

- `extensions/todo/extension.toml` declares `id = "todo"`, `protocol = "om-ext/0-alpha"`, `upcalls = ["capability", "hook", "signal", "control"]`, `hook_points = ["before_infer"]`, `control_provide = ["todo"]`, `signal_emit = ["todo"]`, and `syscalls = []`.
- Declarative hot-reload `[config]` (`schema_version = 1`, `reload = "hot"`, `test_action = "todo.test_config"`, zero required fields):
  - `max_items` (`integer`, `1..=50`, default `15`)
  - `max_inject_bytes` (`integer`, `512..=16384`, default `4096`)
  - `archive_retention_days` (`integer`, `1..=365`, default `30`)
- Crate `om-ext-todo` splits `host` (`oms-ext-todo`) and `client` (`om-todo`) features, sets `[lib] test = false`, enforces `unsafe_code = "forbid"`, centralizes all `std::env` access in `src/env.rs` (`OMACHINE_TODO_*`, `pub const ENV_SPECS`), has zero `kernel`/`gateway`/`axum` production dependencies, and stores durable state exclusively under `0700` `OMACHINE_EXT_DATA_DIR/todo.db`.

### 2. Canonical Domain Model & SWMR WAL SQLite (`todo.db`)

- `TodoItemStatus`: `pending | in_progress | blocked | done | skipped`.
- `TodoListState`: `active | paused | completed`.
- `ArchiveReason`: `completed | replaced | cleared | bot_closed | operator_cleared`.
- `TodoItem`: `{ id: u32, title: String (1..=160 chars, single-line), status, note?: String (<= 400 chars), refs: Vec<String> (<= 5 unique, 1..=256 chars each), updated_at_ms: i64 }`.
- `TodoList`: `{ bot_id: BotId, goal?: String (<= 200 chars, single-line), revision: u64, state: TodoListState, updated_by: String, next_item_id: u32, items: Vec<TodoItem>, created_at_ms: i64, updated_at_ms: i64 }`.
- `TodoArchiveRecord`: `{ archive_id: String, bot_id: BotId, reason: ArchiveReason, updated_by: String, goal?: String, revision: u64, items: Vec<TodoItem>, created_at_ms: i64, archived_at_ms: i64 }`.
- Tables in `todo.db` (`rusqlite` bundled + `rusqlite_migration`, `tokio-rusqlite` single writer + `deadpool-sqlite` reader pool): `bot_revisions`, `todo_lists` (with indexed `has_blocked` and `updated_by`), and `todo_history`, enforcing atomic `expected_revision` CAS inside SQLite `BEGIN IMMEDIATE` transactions and automatic retention pruning beyond `archive_retention_days`.

### 3. Bot Capability Surface (`AgentExposure::Bot`, Group `"todo"`) & Agent-Native Projection

- Registers one `CapabilityGroup` (`name = "todo"`, `exposure = AgentExposure::Bot`) guarded strictly to `Actor::Bot { id }` via `ctx.actor()`:
  - `set(goal?, items)`: creates, replaces, or clears (`items: []`) the calling Bot's todo list, archiving any previous non-empty list (`Replaced` / `Cleared`), assigning sequential IDs `1..=N`, and incrementing per-Bot `revision` monotonically.
  - `update(goal?, updates?, add?)`: updates existing items in place by `id` (preserving omitted fields so earlier `note`/`refs` are never wiped; `note: ""` / `refs: []` explicitly clears), optionally inserts (`after_id`) or appends new items within `max_items`, and requires at least one change on an existing list.
- Declarative `claim`, `instructions`, and schema descriptions use exclusively link-time tokens (`{{tool:set}}`, `{{tool:update}}`, `{{builtin:talk}}`), carry zero internal architecture jargon, and return actionable `format_capability_error` diagnostics on invalid IDs or missing lists.
- Both tool receipts and `<todo_list rev="N" state="..." progress="done/total">` `BeforeInfer` projections emit compact, unescaped plain text (status glyphs `[ ]`, `[>]`, `[!]`, `[x]`, `[-]`, optional `Goal:`, and indented `note:` / `refs:` lines) bounded safely on UTF-8 boundaries by `min(remaining_bytes, config.max_inject_bytes)`.

### 4. Lifecycle Hook (`BeforeInfer`) & Signal State Machine (`SignalTopic::{Bots, Turns}`)

- `BeforeInfer` hook `todo_awareness` (`FailOpen`, timeout `100 ms`, `<1 ms` in-memory `RwLock` cache, zero SQLite I/O):
  - Returns empty (`Vec::new()`) for `Actor::Foreground` and for any `Bot` with no active/paused/completed list.
  - Injects `<todo_list ...>` for Bots with a live list; when `state == Paused`, appends one concise footer naming the linked `update` and `set` capabilities via `encode_remote_capability_name`.
- Signal transitions (`SignalTopic::{Bots, Turns}`):
  - `TurnFinished { actor: Bot { id, .. }, .. }` or `BotStatusChanged { bot_id, status: Idle }`: if `state == Completed`, archive (`ArchiveReason::Completed`) and evict from active state; if `state == Active`, transition list `state` to `Paused` without mutating individual item statuses.
  - `BotStatusChanged { bot_id, status: Closed }`: archive any live list (`ArchiveReason::BotClosed`) and evict from active state.

### 5. Control Plane (`todo.*`, `interface = "todo"`), Typed Signals, & Companion CLI (`om-todo`)

- Self-described Control service `todo` (`ControlServiceSpec::new("todo", ...).with_interface("todo")`) with 10 lossless RPCs, all carrying explicit JSON `input_schema` and restricted via explicit allowlist to `Actor::Control` and `Actor::Extension` callers (rejecting `Actor::Bot`, `Actor::Foreground`, and unauthenticated calls):
  - Read & diagnostics: `todo.status`, `todo.test_config`, `todo.list` (supports `state`, `bot_id`, batch `bot_ids` up to 100, `has_blocked`, `include_items`, cursor pagination), `todo.get` (supports `include_last_archive = true` fallback so UIs smoothly display just-completed runs after turn-end archival), `todo.history.list`, `todo.history.get` (point lookup by `archive_id`), and `todo.export` (multi-page pagination with explicit `truncated: bool`).
  - Bidirectional writes with optimistic CAS (`expected_revision` → `TodoError::Conflict` / `"conflict"`) and `ctx.actor().label()` attribution (`updated_by`): `todo.set`, `todo.update`, `todo.clear`.
- Strongly typed custom `SignalSpec`s emitted strictly after releasing per-Bot mutex locks:
  - `todo.list.changed` (`TodoListChangedSignal`: `bot_id`, `revision`, `change_kind`, `state`, `updated_by`, `goal`, `done_count`, `finished_count`, `blocked_count`, `has_blocked`, `total_count`, `remaining_count`, `current_item`, `changed_item_ids`, and zero-N+1 embedded `list` when serialized JSON <= `48 KiB`).
  - `todo.list.archived` (`TodoListArchivedSignal`: `archive_id`, `bot_id`, `revision`, `reason`, `updated_by`, `goal`, progress counts).
- Companion CLI `om-todo` (`om todo {status|list|show|set|add|mark|watch|history {list|show}|clear|export}`, all supporting `--json`).

## Plan

1. Scaffold `extensions/todo` (`Cargo.toml`, `extension.toml`, `contract/{mod,rpc}.rs`, `config.rs`, `env.rs`, `render.rs`, `store/{mod,migrations,sqlite}.rs`).
2. Implement `service/{mod,mutations,queries}.rs`, `handler/{mod,schema}.rs`, `client.rs`, `cli/{mod,ui}.rs`, `lib.rs`, and `bin/{oms_ext_todo,om_todo}.rs`.
3. Add modular unit tests (`tests/unit/`) and loopback `GatewayServer` integration tests (`tests/integration/main.rs`) covering post-compaction `BeforeInfer` re-projection, zero-syscall permissions, Control Plane writes with CAS, `last_archive`, batch `list`, typed signals, and full lifecycle transitions.
4. Wire workspace `Cargo.toml`, `.github/workflows/release.yml`, and repository docs (`architecture.md`, `roadmap.md`, `development.md`, `testing.md`, `decisions/README.md`), run all gates, and promote ADR 0027 + Spec 0027.

## Verification

- `node scripts/run-gates.mjs`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p om-ext-todo --no-default-features --features host --all-targets -- -D warnings`
- `cargo clippy -p om-ext-todo --no-default-features --features client --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p om-ext-todo --edges normal | grep -E "kernel|axum"` (empty)
- Loopback `GatewayServer` E2E tests proving: zero Foreground tools/injection, `set`/`update` field preservation, mid-turn compaction `<todo_list>` re-projection, `TurnFinished` pause/archive, `BotStatus::Closed` reaping, `todo.*` Control RPCs + signals, hot config reload, and `build-extension-bundle.mjs pack`.

## Evidence

Implemented in [`extensions/todo/`](../../extensions/todo/Cargo.toml) (`om-ext-todo`: [`oms-ext-todo`](../../extensions/todo/src/bin/oms_ext_todo.rs), [`om-todo`](../../extensions/todo/src/bin/om_todo.rs), [`extension.toml`](../../extensions/todo/extension.toml)) and wired into workspace packaging ([`Cargo.toml`](../../Cargo.toml), [`.github/workflows/release.yml`](../../.github/workflows/release.yml)), with zero modifications to `crates/*` or `apps/*`.

Verified by:
- Modular unit suite ([`extensions/todo/tests/unit/main.rs`](../../extensions/todo/tests/unit/main.rs)): `contract_and_config`, `render`, `sqlite_store`, `service`, and `cli_ui`.
- Loopback `GatewayServer` integration suite ([`extensions/todo/tests/integration/main.rs`](../../extensions/todo/tests/integration/main.rs)) enforcing `TokenPolicy::extension(manifest.to_permissions())` (`syscalls = []`), zero Foreground tools/injection, linked `ext_todo_todo__{set,update}` schemas, mid-turn compaction `<todo_list>` re-projection, `TurnFinished` `Paused` & `Completed` auto-archival, `last_archive` fallback on `todo.get`, `BotStatus::Closed` reaping, multi-Bot isolation, bidirectional Control Plane writes (`todo.set`, `todo.update`) with CAS `expected_revision` and `updated_by` attribution, batch `todo.list(bot_ids, has_blocked, include_items)`, `todo.history.{list,get}`, typed `TodoListChangedSignal` / `TodoListArchivedSignal` delivery, and hot config reload.
- Full workspace formatting, clippy (including `--no-default-features --features host` and `--features client`), `cargo test --workspace --all-features`, `cargo tree` zero-coupling check, `node scripts/run-gates.mjs`, and `build-extension-bundle.mjs pack`.
