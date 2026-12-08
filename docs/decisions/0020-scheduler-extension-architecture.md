# 0020 — Standalone `extensions/scheduler` Architecture: Event-Driven SQLite Engine, Exposure-Split Tools, Default-ON Proactive Heartbeat, and Full-Client Control API

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine operates as a continuous personal AI agent built on a cloud-authoritative Rust microkernel with three-timeline event isolation (`Timeline::Foreground`, `Timeline::Bot`, `Timeline::Channel`), 100% explicit human communication via `send(target, parts)`, four-tier `PriorityInbox` (`Urgent > High > Normal > Low`), persistent zero-RAM-idle specialist `Bot`s, a unified `5 Upcalls × 10 Syscalls` `ExtensionPlane` with global singleflight crash-safe idempotent `bot.talk` and inter-extension `control_call` ([Spec 0013](../specs/0013-inter-extension-control-rpc-and-general-primitives.md)), a tri-channel `SignalBus` (`Fact > Custom > Stream`) with custom Pub/Sub ([0011](0011-unified-signal-bus-and-inter-extension-pubsub.md)), declarative hot-reloadable `[config]` ([0012](0012-declarative-extension-configuration-and-lifecycle.md)), cognitive long-term memory (`extensions/memory`, [0015](0015-memory-extension-architecture.md)), and symmetric least-privilege `TokenPolicy::extension` authorization across supervised subprocesses, sidecars, and remote nodes ([0017](0017-symmetric-extension-authorization-and-external-sidecars.md)).

Enabling temporal continuity and proactive agency across personal reminders, proactive check-ins, background research, and multi-day autonomous Bot runs surfaces five coupled engineering tensions that naive OS `cron` scripts or single-session polling loops fail to solve:

1. **Conflated temporal archetypes**: Calendar reminders ("remind me every Friday at 17:00"), prospective memory cues ("check Tokyo weather 24 hours before departure"), open-ended proactive check-ins (Dot, Grok Bot Chief of Staff, Meta Muse, ChatGPT Pulse), and adaptive multi-day experiment monitoring (`5m -> 30m -> 2h` self-pacing or zero-LLM process-exit watches) share one durable timing substrate yet carry fundamentally different lifecycle, SLA, and context-isolation requirements.
2. **Production agent scheduler failure modes**: Unchecked scheduled LLM loops suffer from runaway 24/7 token burn, overlapping concurrent runs corrupting state, restart catch-up thundering herds, prompt-cache TTL thrashing across polling intervals, silent failures, and inappropriate nighttime interruptions (violating mixed-initiative interruption economics and the 3T proactive principles of Task Capability, Temporal Allocation, and Trust).
3. **Foreground vs Bot privilege and schema asymmetry**: Exposing full calendar/multi-target orchestration schemas (`foreground`, `bot`, `ephemeral_bot`, `signal`, `cron`, `idle`, `quiet_policy`) to specialist `Bot`s bloats every Bot step's tool schema and creates prompt-injection escalation risk, whereas routing Bot self-wakeups through `Foreground` pollutes `Timeline::Foreground` and wastes primary-model tokens.
4. **Wall-clock blindness & KV-cache preservation**: Kernel contexts inject only raw epoch milliseconds (`now_ms`) to `Foreground` and omit wall-clock time on `Bot`s, causing weekday/timezone calculation errors and duplicate scheduling; mutating `Zone 0` `StaticSlot`s with countdowns would continuously invalidate provider prefix KV-caches.
5. **Multi-client calendar ergonomics & cross-extension composability**: Future Desktop, Mobile, Web, and CLI clients cannot reliably duplicate DST-safe IANA cron expansion and quiet-hour deferral rules client-side, while sibling extensions (`memory`, `workspace`, `browser`, future `channels`) require clean ownership-isolated Control RPCs and real-time `SignalBus` sync without granting `scheduler` high-privilege `control_call = ["*"]` or `timeline_read`.

## Decision Drivers

- **Zero kernel, server, or CLI coupling**: Implement scheduling strictly as a first-party hot-pluggable out-of-process extension (`extensions/scheduler`, package `om-ext-scheduler`) on `crates/sdk`, using existing `timeline_submit`, global idempotent `bot_control`, `BeforeInfer`, `SignalBus`, `Control`, and declarative `[config]` primitives with zero edits to `crates/*`, `apps/server`, or `apps/cli`.
- **Strict least-privilege boundary**: Never request `timeline_read` (no transcript access), `inference` (zero LLM inference inside the scheduler daemon), `prompt` (zero `Zone 0` mutations), `secrets`, or `control_call = ["*"]`.
- **Single durable engine underneath distinct conceptual workflows**: Persist all ordinary jobs, Bot self-wakeups, signal watches, and the config-managed proactive `Heartbeat` in one private `0700` WAL SQLite database (`scheduler.db`, auto-included in `oms backup`/`oms restore`) driven by a single zero-polling `tokio::select!` loop and `jiff` bundled IANA TZDB (`tzdb-bundle-always`), eliminating split engines and split-brain state.
- **Role-separated, stutter-free capability surfaces**: Split Foreground orchestration (`jobs` -> `ext_scheduler_jobs__*`) from Bot self-pacing (`wake` -> `ext_scheduler_wake__*`) via `AgentExposure`, enforcing strict actor scoping in Rust and one canonical repository vocabulary (`key`, `title`, `prompt`, `cancel`).
- **Default-ON, spam-free proactive agency**: Ship proactive `Heartbeat` enabled by default (`heartbeat_enabled = true`) paired with host-timezone auto-detection, default nighttime `quiet_hours` (`23:00`–`08:00`), automatic idle-inactivity skipping (`heartbeat_skip_if_idle_days = 7`), and a structured five-step proactive triage protocol leveraging O-Machine's 100% explicit `send()` silence-by-default guarantee.
- **Client-ready and cross-extension-ready control plane**: Expose server-side calendar expansion (`scheduler.calendar`), dry-run trigger preview (`scheduler.job.preview`), aggregated analytics (`scheduler.stats`), scoped batch cancellation (`scheduler.job.cancel_batch`), export, and real-time `scheduler.*` signals for zero-polling UIs and sibling extensions.

## Considered Options

1. **Standalone `extensions/scheduler` (`om-ext-scheduler`) with private WAL SQLite + `jiff` bundled IANA TZDB + 5 triggers (`at`/`cron`/`every`/`idle`/`signal`) × 4 targets (`foreground`/`bot`/`ephemeral_bot`/`signal`) + exposure-split `jobs` (`Foreground`) & `wake` (`Bot`) groups + read-only `Zone 3A` awareness + default-ON config-managed `Heartbeat` + 15-action client-ready Control API** (Chosen)
2. **Single `AgentExposure::Both` capability group backed by kernel KV `StateStore` (`state.*`) without `signal` triggers, `Heartbeat`, or client calendar APIs**
3. **Separate `extensions/cron` (deterministic jobs) and `extensions/heartbeat` (proactive assistant) extensions**
4. **Embed the scheduler engine directly inside `crates/kernel` / `oms`, or wrap an external workflow engine (Temporal / Inngest / OS `cron`)**

## Decision Outcome

Chosen option: **Option 1** — build `extensions/scheduler` (`om-ext-scheduler`: `extension.toml` + `oms-ext-scheduler` + `om-scheduler`) on `crates/sdk` as a self-contained, zero-LLM, least-privilege durable scheduling and wake engine with the following core architectural commitments:

1. **Private WAL SQLite (`scheduler.db`) + `jiff` Bundled IANA TZDB + Event-Driven Engine**:
   - Persists `scheduler_meta`, `jobs` (indexed by `(status, next_fire_at_ms)`), and immutable `job_runs` audit history inside the host-assigned `0700` data directory (`OMACHINE_EXT_DATA_DIR`), automatically covered by `oms backup` / `oms restore`.
   - Uses `jiff` with `tzdb-bundle-always` (MIT/Unlicense, pure Rust) for host timezone auto-detection (`TimeZone::system()`, fallback `UTC`), calendar-aware `Span` stepping across DST transitions (spring-forward gaps and fall-back folds resolved deterministically via `.compatible()` without skipped or double fires), and zero system `tzdata` dependency inside minimal Linux containers.
   - Runs a single event-driven `tokio::select!` loop (`sleep_until(earliest_due)` + `Notify` + `CancelToken`) with crash-safe deterministic `idempotency_key` dispatch (`sched:{job_id}:{scheduled_for_ms}` / `sched:{job_id}:sig:{signal_id}`) aligned 1:1 with `timeline.submit` (`source_id = "ext:scheduler"`) and global idempotent `bot.talk`.
2. **Five Orthogonal Triggers × Four Orthogonal Targets with Strict Invariants**:
   - Triggers: `at` (normalized UTC `at_ms`), `cron` (5-field + IANA `tz`), `every` (`interval_secs >= min_interval_secs` + optional `jitter_secs`), `idle` (driven by external non-scheduler `Foreground` activity tracked via `BeforeInfer` + `Signal::TurnFinished`, firing at most once per real activity window so idle vacations never self-loop), and `signal` (reusing `SignalBus` Channel 2 `Custom` with `exclude_self: true`, rejecting `scheduler.*` self-patterns, propagating `parent_signal_id` into `Target::Signal`, matching via `proto::permissions::signal_pattern_matches` + flat dot-path `payload_match`, and enforcing strict mutual exclusion: `timeout_at_ms` strictly for `one_shot = true` race watches, `cooldown_secs` strictly for `one_shot = false` standing listeners).
   - Targets: `foreground` (`timeline.submit`), `bot` (global idempotent `bot.talk` with `on_bot_close: cancel | pause`), `ephemeral_bot` (fresh isolated `bot.spawn` with `in_roster = false`, naturally sandboxed under `extensions/memory`'s Default-Deny Bot ACL and auto-closed on `BotStatusChanged { Idle | Failed | Cancelled }` plus startup `active_ephemeral_bot_id` reconciliation), and `signal` (zero-LLM `signal.emit("scheduler.tick.<slug>", data)`).
   - Scoping guardrails: `quiet_policy` (`defer` / `run_silent` / `bypass`) applies exclusively to `foreground` so multi-day `bot`/`ephemeral_bot`/`signal` workloads run 24/7 uninterrupted; `overlap_policy` (`skip` / `coalesce` / `queue`), `misfire_policy` (`skip_stale` / `run_once` / `skip_all`), per-actor quotas, consecutive-failure circuit breaking, and `BotStatus::Closed` auto-reaping protect against all five production failure modes.
3. **Exposure-Split, Stutter-Free Capability Groups & KV-Cache-Safe `Zone 3A` Awareness**:
   - Registers two focused groups under `ext:scheduler` (respecting `namespace_remote_group`): `jobs` (`AgentExposure::Foreground` -> `ext_scheduler_jobs__{create,list,update,cancel}`) and `wake` (`AgentExposure::Bot` -> `ext_scheduler_wake__{set,list,cancel}`, enforcing `target = Bot(self_id)`, `one_shot = true`, `key = "default"` replacement, and explicit instructions bridging `bot_kernel_protocol.md` rules #4 and #7).
   - Registers one `<1 ms` in-memory `fail_open` `BeforeInfer` hook (`scheduler_awareness`, `<= 1_024 B` in `Zone 3A`) injecting local wall-clock time/timezone/quiet-hours state and strictly read-only pending `title` summaries (never exposing full `prompt` text, preventing premature execution and preserving `Zone 0..2` prefix KV-caching).
4. **Default-ON Single-Source Managed `Heartbeat`**:
   - Ships `heartbeat_enabled = true` (`heartbeat_cron = "0 9,14,20 * * *"`, `quiet_hours_enabled = true` `23:00–08:00`, `heartbeat_skip_if_idle_days = 7`) reconciled one-way from declarative `[config]` onto a single `jobs` row (`key = "system:heartbeat"`, `managed_by = "config:heartbeat"`, `priority = low`, `quiet_policy = run_silent`, `overlap = skip`, `misfire = skip_stale`), immutable via ordinary tools/RPCs to eliminate split-brain state.
   - Ships a curated five-step proactive triage prompt synthesized from Dot / OpenAI Dots (open-loop follow-ups), Grok Bot (Chief of Staff Bot delegation), Meta Muse (proactive ideas & active focus), ChatGPT Pulse (overnight research & hard-stop anti-spam), and Horvitz interruption economics (silence-by-default via O-Machine's explicit `send()`).
5. **Rich Client-Ready Control Plane (`scheduler.*`), Signals & Companion CLI (`om-scheduler`)**:
   - Exposes 15 self-described `scheduler.*` RPCs (`status`, `stats`, `test_config`, `calendar`, `export`, `job.{list,get,create,update,cancel,cancel_batch,preview,trigger}`, `run.{list,get}`) with `tags`/`metadata` support, unified `"user"` `owner_scope` across `Actor::Foreground` and `Actor::Control` (so CLI/Desktop/Mobile and Foreground share keys cleanly), and strict `owner_scope = "ext:<id>"` isolation + `bot`/`ephemeral_bot` target prohibition for sibling extensions calling via `control_call` (preventing `bot_control` privilege laundering).
   - Emits 4 lifecycle `SignalSpec`s (`scheduler.job.changed`, `scheduler.run.{fired,skipped,failed}`) plus dynamic `scheduler.tick.<slug>` broadcasts for zero-polling Desktop/Mobile/Web UI sync and decoupled extension consumers.

### Positive Consequences

- **Zero microkernel bloat and full deployment parity**: Ships as a single hot-pluggable bundle (`om ext install scheduler`) obeying `TokenPolicy::extension` identically across supervised subprocesses and external sidecars, with zero external database or broker dependencies.
- **Eliminates all major autonomous-scheduling pitfalls by construction**: Explicit `send()` eliminates `HEARTBEAT_OK` spam hacks; `Zone 3A` title-only previews prevent premature prompt firing and KV-cache busts; `quiet_policy` scoping protects multi-day experiment Bots; external-activity gating eliminates vacation `idle` loops; `ephemeral_bot` eliminates shadow persistent-Bot state machines.
- **First-class multi-client & ecosystem readiness**: Server-side `scheduler.calendar` and `scheduler.job.preview` free Desktop/Mobile/Web clients from duplicating cron/DST logic, while `tags`/`metadata`/`cancel_batch` and `SignalBus` watches compose cleanly with `memory`, `workspace`, `browser`, and future `channels`.

### Negative Consequences

- Maintaining a private SQLite database (`scheduler.db`) adds lightweight schema migration ownership (`rusqlite_migration`) inside `extensions/scheduler`, though it matches the proven pattern established by `extensions/memory`.
- Default-ON `Heartbeat` invokes `Foreground` up to three times daily when active (mitigated by `heartbeat_skip_if_idle_days = 7`, `quiet_hours_enabled = true`, silence-by-default short turns, and one-command disable via `om scheduler heartbeat disable`).
- V1 covers standard 5-field cron expressions plus `at`/`every`/`idle`/`signal`; complex calendar recurrences (such as RFC 5545 `RRULE` "last weekday of month" or biweekly schedules) remain deferred to a future additive trigger variant if concrete user demand emerges.

## Pros and Cons of the Options

### Option 1: Standalone `extensions/scheduler` with WAL SQLite, `jiff`, 5×4 Engine, Exposure-Split Tools, Default-ON Managed `Heartbeat`, and 15-RPC Client API

- Good, because it keeps `crates/kernel`/`oms`/`om` untouched, enforces minimal permissions, unifies all four temporal archetypes onto one crash-safe engine without split-brain state, protects Bots from schema bloat and quiet-hour misfires, and delivers turnkey multi-client calendar/preview/signal APIs.
- Bad, because it introduces a richer extension crate than a toy cron script and defers full RFC 5545 `RRULE` syntax beyond V1.

### Option 2: Single `AgentExposure::Both` Group over Kernel `StateStore` KV without `signal` Triggers, `Heartbeat`, or Client APIs

- Good, because it minimizes initial code volume and avoids a local SQLite file.
- Bad, because KV scans lack indexed `next_fire_at_ms` and paginated run-history queries, exposes Foreground-only schema fields to every Bot (wasting tokens and risking prompt-injection misuse), omits zero-LLM `SignalBus` watches for long-running experiments, leaves O-Machine passive by default, and forces every future Desktop/Mobile client to reimplement cron/DST expansion.

### Option 3: Split `extensions/cron` and `extensions/heartbeat` into Two Separate Extensions

- Good, because proactive prompt policy is packaged separately from raw job storage.
- Bad, because both extensions duplicate SQLite scheduling loops, timezone/DST math, quiet-hours windows, overlap/misfire/circuit-breaker guardrails, and CLI/UI surfaces, fragmenting operator visibility across two disconnected schedules.

### Option 4: Kernel-Embedded Scheduler or External Workflow Orchestrator (Temporal / Inngest / OS `cron`)

- Good, because in-process scheduling avoids ~0.2 ms loopback IPC and Temporal provides enterprise distributed workflow orchestration.
- Bad, because kernel embedding violates [0008](0008-extension-plane-and-hot-plug-architecture.md)'s pure microkernel boundary, while Temporal/Inngest require external clusters outside `oms backup` and break single-binary personal installation; OS `cron` lacks agent overlap/misfire semantics, `BotStatus::Closed` reaping, and `SignalBus` integration.

## Links

- Governing spec: [0021 — First-Party Persistent Scheduler & Proactive Wake Extension (`extensions/scheduler`)](../specs/0021-scheduler-extension.md)
- Related ADRs: [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md), [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md), [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0012 — Declarative extension configuration (`[config]` / `[[config.fields]]`), isolated `ext.vault` storage, and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md), [0015 — Tape-native, sleep-time consolidated, dual-tier `extensions/memory` architecture](0015-memory-extension-architecture.md), [0017 — Symmetric least-privilege extension authorization across supervised, sidecar, token, and pairing paths](0017-symmetric-extension-authorization-and-external-sidecars.md), [0019 — Unified semantic capability error architecture](0019-semantic-capability-error-architecture.md)
- External research & design references:
  - Jio Oh et al., *Foundations of Proactive Agents: Principles, Technical Layers, and Proactivity-Gym* (`arXiv:2609.37267`, 3T principles: Task Capability, Temporal Allocation, Trust): https://arxiv.org/abs/2609.37267
  - Eric Horvitz, *Principles of Mixed-Initiative User Interfaces* (CHI 1999) and interruption deferral economics: https://erichorvitz.com/chi99horvitz.pdf
  - Yuanchen Bei et al., *Prospective Memory for Proactive LLM Agents* (`arXiv:2611.05731`): https://arxiv.org/abs/2611.05731
  - Kevin Lin, Charles Packer, Ion Stoica et al. (Letta & UC Berkeley), *Sleep-time Compute: Beyond Inference Scaling at Test-time* (`arXiv:2504.13171`): https://arxiv.org/abs/2504.13171
  - Yifei She et al., *Learning to Wait: Synchronizing Agents with the Physical World* (`arXiv:2512.16262`): https://arxiv.org/abs/2512.16262
  - Xiangyue Zhang, *Deep Researcher Agent: An Autonomous Framework for 24/7 Deep Learning Experimentation with Zero-Cost Monitoring* (`arXiv:2604.05854`): https://arxiv.org/abs/2604.05854
  - `jiff` (MIT/Unlicense pure-Rust datetime and bundled IANA TZDB library): https://docs.rs/jiff
  - OpenAI ChatGPT Pulse (overnight proactive research & hard-stop briefing cards): https://openai.com/index/introducing-chatgpt-pulse/
  - OpenClaw Heartbeat & Cron architecture (isolated sessions, active hours, and token-burn mitigations): https://docs.openclaw.ai/
  - Anthropic Claude Code scheduled loops, `ScheduleWakeup`, `Monitor`, and prompt-cache TTL trade-offs: https://docs.anthropic.com/
