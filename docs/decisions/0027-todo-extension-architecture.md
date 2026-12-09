# 0027 — Standalone `extensions/todo` Architecture: Zero-Syscall Single-Bot Todo List, `set` + `update` Surface, Per-Step Notes/Refs, and Honest `Paused` Turn-End Semantics

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine executes long-horizon, tool-heavy work inside persistent specialist `Bot`s operating on isolated `Timeline::Bot` streams with sliding `Heartbeat` watchdogs, step-synchronous rolling compaction (re-running `BeforeInfer` via unified `project_bot_items`), and multi-hour or multi-day `Idle` sleep/wake cycles (`extensions/scheduler`, `extensions/browser` handoff).

Running multi-step specialist work without a dedicated working-state checklist surfaces three coupled failure modes:

1. **Attention drift across long tool chains**: After 15–50 tool outputs (`workspace` logs, `browser` ARIA trees, errors), the original plan sinks into the middle of context, causing missed steps or redundant re-checks.
2. **Loss of intermediate outcomes across compaction and sleep**: `BotRecord.anchor` preserves only the initial/latest `User` prompt and `compacted_summary` is free-form prose. When a Bot compacts mid-turn or wakes hours later, knowing a step was "done" without its key findings or `BlobId` / file references forces expensive rework.
3. **Forgotten final check-offs vs. legitimate Bot sleep**: Naive harnesses that hard-block `final_response` whenever unfinished todo items remain waste expensive extra inference turns on mere bookkeeping lag, induce fake check-offs, and actively break O-Machine's normal `Idle` sleep pattern (where a Bot sets a `scheduler` wake or `browser` handoff and intentionally ends its turn with unfinished items).

## Decision Drivers

- **Zero microkernel or core app changes**: Build strictly as a hot-pluggable first-party extension (`extensions/todo`, package `om-ext-todo`: `oms-ext-todo` + `om-todo`) on `crates/sdk`, `crates/host`, and `crates/proto` with zero edits to `crates/*` or `apps/*`.
- **Smallest possible privilege surface (`syscalls = []`)**: Require zero kernel syscalls (`timeline_read`, `bot_control`, `storage`, `inference`, `secrets`, `prompt`) by storing durable state in a private `0700` WAL SQLite database (`todo.db`) under `OMACHINE_EXT_DATA_DIR` and observing only `SignalTopic::{Bots, Turns}`.
- **Strictly single-Bot scope with zero Foreground tool clutter**: Expose no Foreground tools and inject `0` bytes into Foreground's `BeforeInfer`; expose only a Bot capability group (`AgentExposure::Bot`) while keeping full operator/UI observability on Control Plane (`todo.*`), `SignalBus` (`todo.*`), and `om-todo`.
- **Agent-Native surface discipline ([ADR 0022](0022-dynamic-capability-linking-and-surface-driven-prompts.md), [ADR 0023](0023-agent-native-tool-surface-and-output-projections.md))**: Zero polymorphic `oneOf` traps, zero hardcoded tool names (`{{tool:set}}`, `{{tool:update}}`, `{{builtin:talk}}`), hybrid unescaped text tool projections decoupled from lossless Control Plane DTOs, and monotonic per-Bot `revision` numbers so post-compaction `<todo_list>` injections and recent tool receipts never conflict.

## Considered Options

1. **Standalone zero-syscall `extensions/todo` with two Bot tools (`set` + `update`), per-item `note`/`refs`, `<1 ms` in-memory `BeforeInfer` `<todo_list>` projection, honest `Paused` turn-end state, and `todo.*` Control Plane/CLI** (Chosen)
2. **Embed a first-class `BotTodo` field and built-in tool inside `crates/proto`, `crates/storage`, and `crates/kernel`**
3. **Single polymorphic Bot tool (`todo(mode: "set" | "update" | "clear", ...)`) or full-overwrite-only `todo_write(items: [...])`**
4. **Shared cross-Bot task board / DAG extension exposing Foreground tools and blocking `final_response` until all items are closed**

## Decision Outcome

Chosen option: **Option 1** — build `extensions/todo` (`om-ext-todo`) as a standalone, zero-syscall single-Bot working-state extension with the following commitments:

1. **Two zero-ambiguity Bot tools (`set` + `update`) under `AgentExposure::Bot` group `"todo"`**:
   - `set(goal?, items)`: creates or replaces the calling Bot's todo list (passing `items: []` clears and archives it), assigns sequential short IDs `1..=N`, and advances a strictly monotonic per-Bot `revision`.
   - `update(goal?, updates?, add?)`: updates existing items in place by integer `id` (preserving any omitted `title`/`status`/`note`/`refs` so earlier conclusions and `blob:<id>` handles are never accidentally wiped) and optionally inserts (`after_id`) or appends new items.
   - Five intuitive item statuses (`pending`, `in_progress`, `blocked`, `done`, `skipped`), optional `note` (`<= 400` chars), and optional `refs` (`<= 5` artifact paths/`blob:<id>`/URLs).
2. **Compact hybrid Agent-Native projection & `<1 ms` `BeforeInfer` awareness**:
   - Both tool results and `BeforeInfer` (`todo_awareness`, `FailOpen`, `100 ms`, empty for Foreground and plan-less Bots) render one unified unescaped `<todo_list rev="N" state="..." progress="done/total">` projection within `min(remaining_bytes, config.max_inject_bytes)`, preserving prefix KV-caching and surviving mid-turn compaction via `project_bot_items`.
   - Tool instructions use link-time symbols (`{{tool:set}}`, `{{tool:update}}`, `{{builtin:talk}}`) and guide Bots to close the final step in parallel with `{{builtin:talk}}`.
3. **Honest zero-LLM lifecycle transitions (`SignalTopic::{Bots, Turns}`)**:
   - On `TurnFinished` / `BotStatus::Idle`: if unfinished items remain, transition list state to `Paused` (preserving individual item statuses so UIs stop spinning honestly and waking Bots know their active step without blocking legitimate sleep). If all items are terminal (`Done` / `Skipped`), auto-archive to `todo_history` (`ArchiveReason::Completed`) so the next task starts at `0` bytes while still keeping completed notes visible throughout the finishing turn before `TurnFinished`.
   - On `BotStatus::Closed`: archive any remaining list (`ArchiveReason::BotClosed`) and evict from the in-memory cache.
4. **Private SWMR WAL SQLite (`todo.db`), hot-reload `[config]`, full bidirectional Control Plane (`todo.*`, `interface = "todo"`, 10 RPCs with CAS), zero-N+1 typed signals (`todo.list.{changed,archived}`), and `om-todo` CLI**:
   - Exposes `todo.{status,test_config,list,get,set,update,clear,history.list,history.get,export}` with lossless typed DTOs, actor attribution (`updated_by`), optional `expected_revision` optimistic CAS, `last_archive` fallback on `todo.get`, batch `bot_ids`/`has_blocked`/`include_items` queries on `todo.list`, typed `TodoListChangedSignal` (with `has_blocked`, `change_kind`, `changed_item_ids`, and embedded `list` under `48 KiB`) / `TodoListArchivedSignal`, declarative `[config]` (`max_items`, `max_inject_bytes`, `archive_retention_days`), and `om todo {status|list|show|set|add|mark|watch|history {list|show}|clear|export}` with `--json`.

### Positive Consequences

- Zero changes to `crates/*` or `apps/*`; zero kernel syscalls (`syscalls = []`) yield the tightest security boundary in the extension ecosystem.
- Separating `set` from `update` eliminates polymorphic schema errors and prevents models from wiping prior steps' `note` and `refs` during routine progress updates.
- Honest `Paused` turn-end semantics work seamlessly with `extensions/scheduler` wakeups and `extensions/browser` human handoff without burning extra LLM turns or fabricating completion.

### Negative Consequences

- Does not force-intercept a Bot that forgets to call `update` on its final step (mitigated by parallel `{{tool:update}}` + `{{builtin:talk}}` guidance and honest `Paused` UI status).
- Because `syscalls = []` intentionally omits `SyscallScope::BotControl`, `oms-ext-todo` cannot reconcile `todo_lists` against `bot.list` after a missed `SignalTopic::{Bots, Turns}` event during an extension disconnect or signal lag burst; operators can clear any orphaned row explicitly via `todo.clear` (`om todo clear <bot_id>`).
- Multi-Bot shared task boards remain intentionally out of scope for `extensions/todo`, keeping the single-Bot UX fast and minimal.

## Pros and Cons of the Options

### Option 1: Standalone Zero-Syscall `extensions/todo` with `set` + `update` and Honest `Paused` Semantics

- Good, because it preserves microkernel purity, leverages unified post-compaction `BeforeInfer`, protects per-step `note`/`refs` from overwrite loss, and keeps Foreground's tool surface completely clean.
- Bad, because it maintains a small extension-private SQLite file (`todo.db`) rather than storing checklist fields on `BotRecord`.

### Option 2: Kernel-Embedded `BotTodo` Field and Built-in Capability

- Good, because every bare kernel has built-in checklists without installing an extension.
- Bad, because it violates [0008](0008-extension-plane-and-hot-plug-architecture.md)'s domain-agnostic microkernel boundary, requires a `storage` migration and `proto`/`kernel` edits, and prevents independent iteration or `BotPolicy` opt-out.

### Option 3: Single Polymorphic Tool (`mode`) or Full-Overwrite-Only `todo_write`

- Good, because it exposes only one tool name.
- Bad, because a `mode` enum creates mutually-exclusive parameter traps violating [0023](0023-agent-native-tool-surface-and-output-projections.md), while full-overwrite forces models to re-emit every prior step's `note` and `blob:<id>` references on every step (wasting output tokens and risking truncation/typos).

### Option 4: Cross-Bot Shared DAG Board with Foreground Tools and Mandatory Turn-End Interception

- Good, because it adds cross-Bot orchestration primitives.
- Bad, because it bloats Foreground's tool surface, duplicates `talk` + `scheduler` `until_signal` coordination, and breaks legitimate Bot sleep when intercepting unfinished turns.

## Links

- Governing spec: [0027 — First-Party Single-Bot Todo Extension (`extensions/todo`)](../specs/0027-todo-extension.md)
- Related ADRs: [0005](0005-unified-runtime-and-bot-architecture.md), [0008](0008-extension-plane-and-hot-plug-architecture.md), [0011](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0012](0012-declarative-extension-configuration-and-lifecycle.md), [0017](0017-symmetric-extension-authorization-and-external-sidecars.md), [0019](0019-semantic-capability-error-architecture.md), [0021](0021-core-primitives-labels-ext-directory-and-reasoning.md), [0022](0022-dynamic-capability-linking-and-surface-driven-prompts.md), [0023](0023-agent-native-tool-surface-and-output-projections.md)
- External design references:
  - Anthropic, *Effective context engineering for AI agents* — https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents
  - Anthropic, *Writing effective tools for agents* — https://www.anthropic.com/engineering/writing-tools-for-agents
