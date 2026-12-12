# 0033 — Flat Single-Entry Agent-Native Scheduler Tool Surface and Ops-Knob Convergence

## Status

Accepted
Class: architecture

## Context and Problem Statement

`extensions/scheduler` exposes two distinct consumer surfaces over the same `SchedulerEngine`:

1. **Control Plane RPCs & CLI (`scheduler.job.*`, `om scheduler`)**: Used by operators, UIs, and sibling extensions that need lossless access to `TriggerInput`, `TargetSpec` (including zero-LLM `scheduler.tick.<slug>` signal ticks), `overlap_policy`, `misfire_policy`, `jitter_secs`, `cooldown_secs`, `on_bot_close`, and pass-through `metadata`.
2. **Foreground LLM Tools (`ext_scheduler_jobs__create`, `ext_scheduler_jobs__update`)**: Invoked by the conversational agent for reminders, recurring check-ins, Bot wakeups, ephemeral workers, and signal waits.

Previously, `ext_scheduler_jobs__create` mirrored the internal `JobCreateRequest` DTO directly through two nested tagged-union objects (`trigger: { kind, ... }` with 14 mutually exclusive fields and `target: { kind, ... }` with 11 mutually exclusive fields), while `ext_scheduler_jobs__update` duplicated all 14 `trigger` fields yet put `prompt` at top level, and Bot-side `ext_scheduler_wake__set` already used flat top-level `after_secs` / `at` / `prompt`. In live usage, this nested union surface inflated Foreground's per-turn schema token budget and caused avoidable argument-nesting errors on routine reminders.

## Decision Drivers

- **Zero nested union wrappers for common paths**: Common reminders (`title`, `after_secs` / `at` / `cron` / `every_secs`, `prompt`) must be flat 1-level JSON objects without redundant `trigger.kind` or `target.kind` discriminators.
- **Cross-tool symmetry**: `jobs__create`, `jobs__update`, and `wake__set` must share consistent top-level field names (`title`, `prompt`, `after_secs`, `at`, `key`, `priority`) and one shared trigger resolver.
- **Separate LLM surface from operational knobs**: Keep backend/ops tuning parameters and zero-LLM signal-tick targets strictly on Control Plane RPCs and CLI rather than burdening every LLM turn with low-frequency fields.
- **Single-entry simplicity**: Keep `jobs__create` as one entry point rather than fragmenting schedule creation across multiple overlapping tools.
- **Single-track pre-1.0 evolution**: Remove nested `trigger` and `target` wrappers completely from LLM tool schemas with zero dual-track compatibility shims.

## Considered Options

1. **Single-entry flat `ext_scheduler_jobs__create` & `ext_scheduler_jobs__update` with ops knobs converged to Control Plane/CLI and zero legacy shims** (Chosen)
2. **Split `ext_scheduler_jobs__create` into separate `schedule_reminder` and `schedule_event` tools**
3. **Keep nested `trigger` / `target` wire DTO mirrors on LLM tools with ergonomic defaulting shims**

## Decision Outcome

Chosen option: **Option 1**:

- **Flat Schedule & Target Fields (`extensions/scheduler/src/handler.rs`)**:
  - `ext_scheduler_jobs__create` requires `title` and `prompt`, accepts exactly one top-level schedule mode (`after_secs`, `at`, `cron` + optional `tz`, `every_secs`, `idle_secs`, or `on_signal: { pattern, payload_match?, one_shot? }`), defaults dispatch target to `Foreground`, and accepts optional mutually exclusive `bot_id` or `ephemeral_bot: { name, role, instructions?, groups?, skills? }`.
  - One-shot `on_signal` combines directly with top-level `after_secs` or `at` as a fallback timeout race (symmetric with `ext_scheduler_wake__set`'s `until_signal`), removing duplicate `timeout_secs`/`timeout_at` subfields.
  - `ext_scheduler_jobs__update` shares the exact same 7 flat trigger properties and single `resolve_flat_trigger` validator (keeping the existing trigger when all 7 are omitted) alongside flat `title`, `prompt`, `priority`, `quiet_policy`, `tags`, `paused`, `max_runs`, and `expires_at`.
- **Ops-Knob Convergence**: `overlap_policy`, `misfire_policy`, `jitter_secs`, `cooldown_secs`, `on_bot_close`, `metadata`, `TargetSpec::Signal` (`slug`, `data`), and `jobs__update.data` are removed from Foreground LLM tools and retained losslessly on Control Plane `scheduler.job.*` RPCs and `om scheduler` CLI. `ext_scheduler_jobs__list` retains `target_kind = "signal"` as a read-only filter so Foreground can inspect operator- or extension-created jobs.
- **Nullable Patch Fix (`extensions/scheduler/src/contract.rs`)**: `deserialize_nullable_patch` ensures explicit JSON `null` on `max_runs` and `expires_at` deserializes as `Some(None)` (clearing the field) rather than `None` (unchanged) across both Control Plane and LLM `update`.

### Positive Consequences

- 90%+ of Foreground scheduling calls drop from 2-level nested tagged unions to 3 flat fields (`title`, `after_secs`/`at`/`cron`/`every_secs`, `prompt`).
- Eliminates `jobs__create` vs `jobs__update` vs `wake__set` parameter asymmetry and deletes duplicated `trigger_schema` declarations and ad-hoc `target.kind` normalization patches.
- Cuts Foreground scheduler schema surface by more than half while leaving Control Plane RPCs, SQLite storage, and `om scheduler` CLI 100% untouched.

### Negative Consequences

- Foreground LLMs cannot directly tune `overlap_policy`, `misfire_policy`, `jitter_secs`, `cooldown_secs`, `on_bot_close`, `metadata`, or emit zero-LLM `scheduler.tick.<slug>` jobs without operator/CLI/extension involvement (intentional separation of concerns).
- Pre-1.0 breaking change on `ext_scheduler_jobs__create` and `ext_scheduler_jobs__update` tool arguments; any legacy `trigger` / `target` / ops fields fail closed pre-invoke via `CompiledSchema` listing allowed fields.

## Pros and Cons of the Options

### Option 1: Single-Entry Flat `jobs__create` & `jobs__update` with Ops Convergence

- Good, because common reminders are minimal flat JSON, all schedule creation stays behind one obvious tool, `jobs__create` / `jobs__update` / `wake__set` share identical field vocabulary, and engine/Control Plane DTOs stay cleanly decoupled.
- Bad, because rare combinations (`on_signal` + `after_secs`/`at` vs conflicting triggers) require handler-level mutual-exclusion validation rather than static `oneOf` JSON Schema constraints (which Gemini rejects anyway).

### Option 2: Split Into Multiple Create Tools

- Good, because the simplest reminder tool has fewer total properties.
- Bad, because adding tools increases tool-selection ambiguity for Foreground and complicates `jobs__update` symmetry across job kinds.

### Option 3: Keep Nested Wire DTO Mirrors

- Good, because `handle_jobs_create` deserializes directly into `JobCreateRequest` with zero translation layer.
- Bad, because it violates the repository's Agent-Native Surface boundary ([ADR 0023](0023-agent-native-tool-surface-and-output-projections.md), [ADR 0032](0032-flat-agent-native-message-tool-arguments.md)), wastes prompt tokens on ops fields every turn, and perpetuates nested-object tool call failures.

## Links

- Related ADR: [0020 — Standalone `extensions/scheduler` architecture](0020-scheduler-extension-architecture.md)
- Related ADR: [0023 — Agent-Native tool surface, per-entry exposure narrowing, and hybrid output projections](0023-agent-native-tool-surface-and-output-projections.md)
- Related ADR: [0032 — Flat Agent-Native Message Tool Arguments (`text` + `blobs`)](0032-flat-agent-native-message-tool-arguments.md)
- Related Spec: [0021 — Standalone Scheduler Extension](../specs/0021-scheduler-extension.md)
