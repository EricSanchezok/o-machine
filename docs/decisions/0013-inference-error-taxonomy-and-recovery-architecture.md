# 0013 — Inference Error Taxonomy (`RecoveryClass`), Unified Oracle Retry+Failover Scheduling, and Decoupled Kernel Recovery

## Status

Accepted
Class: architecture

## Context and Problem Statement

Prior to this decision, O-Machine's inference error classification and recovery execution were split asymmetrically across `crates/kernel` and `crates/oracle`:

1. **Missing same-target backoff retry**: `OracleErrorKind` already classified `RateLimited { retry_after_ms }`, `Timeout`, and `Unavailable` as retryable and `crates/oracle/src/error.rs` already parsed RFC 9110 `Retry-After` / `retry-after-ms` headers, yet `OracleRouter::infer` only executed a single pass across route candidates. On single-target routes (or when the last failover target hit a transient 429/503 blip), `retry_after_ms` was discarded and the entire multi-step Bot or Foreground turn failed immediately.
2. **Lossy SSE stream error classification & post-delta upgrade gap**: All four streaming wire drivers discarded vendor `type`/`code`/`status` error fields and routed through a single `classify_sse_stream_error(msg)` helper that lumped every non-overflow error into `Unavailable`. Meanwhile, `dispatch_event` only upgraded `Unavailable` (not `RateLimited` or `Timeout`) to `StreamInterrupted` after emitting deltas.
3. **Conflated `InvalidRequest` error semantics**: `FinishReason::MaxTokens` tool-call truncation and `FinishReason::ContentFilter` safety refusals were both emitted as `OracleErrorKind::InvalidRequest`, obscuring operational telemetry and preventing clean downstream branching.
4. **Ad-hoc error branching inside `run_turn`**: `crates/kernel/src/runtime/turn.rs` directly hardcoded `infer_with_overflow_healing` and `if !err.is_context_overflow()` inline in the main step loop. Adding future recovery stages (such as Milestone B's zero-cost historical media pruning before LLM compaction) or new error kinds risked turning `turn.rs` into an unmaintainable `if/else` state machine.

## Decision Drivers

- **Single source of truth enforced by the Rust compiler**: Every `OracleErrorKind` variant must declare its recovery ownership in one exhaustive `match` (`OracleErrorKind::recovery_class`), deriving `is_retryable()` directly rather than maintaining parallel boolean switches.
- **Strict layer ownership with zero double-retry loops**: Transient transport retries and failover belong exclusively to `crates/oracle`; bounded context-mutation healing belongs exclusively to `crates/kernel::runtime::recovery`; `turn.rs` remains pure step control flow.
- **Fastest failover on multi-target routes + resilient backoff on single-target routes**: A single candidate scheduler must fail over in `0ms` when a healthy backup target is ready while cleanly backing off with Full Jitter and bounded `Retry-After` honoring when all candidates are cooling down.
- **Ironclad pre-first-delta invariant & cooperative cancellation**: Once any `InferDelta` is emitted, every transient failure upgrades to `StreamInterrupted` and never retries or splices; every backoff wait aborts immediately on `CancelToken` or `RunBudget::max_duration_ms`.
- **Unmasked live diagnostics**: Connectivity probes (`OracleRouter::probe_model_with_cancel`) must report real endpoint flakiness immediately rather than hiding transient failures behind retries.

## Considered Options

1. **Exhaustive `RecoveryClass` (`Transient | ContextHealing | Terminal`), semantic `OutputTruncated`/`ContentFiltered` variants, unified earliest-eligible `CandidateSchedule` (`RetryPolicy`) + structured `classify_stream_error` in `crates/oracle`, and dedicated `crates/kernel/src/runtime/recovery.rs` (`runtime.recovery` traces)** (Chosen)
2. **Sequential per-target retry exhaustion before failover**: Retry primary `N` times with backoff before trying backup targets.
3. **Move transient retry loop into `crates/kernel/src/runtime/turn.rs`**: Retry `is_retryable()` errors alongside `ContextOverflow` inside `run_turn`.
4. **Keep failover-only in `OracleRouter` and rely on external clients to retry failed turns**.

## Decision Outcome

Chosen option: **Option 1** — establish a clean, two-layer recovery architecture with one canonical error taxonomy and zero legacy shims:

1. **Canonical `RetryPolicy` Contract (`crates/proto/src/oracle.rs`)**:
   - Defines pure serializable `RetryPolicy` (`max_retries_per_target = 2`, `initial_delay_ms = 500`, `max_delay_ms = 10_000`, `max_retry_after_ms = 30_000`) with `disabled()`, `validate()`, and deterministic `compute_delay_ms(retry_attempt, retry_after_ms, jitter_unit)` using AWS Full Jitter bounded by `max_delay_ms` and honoring `retry_after_ms` as a floor up to `max_retry_after_ms` (disqualifying targets whose `Retry-After` exceeds the cap).
   - Exposed in `OracleConfig.retry_policy` and `[oracle.retry]` in `apps/server` `config.toml`.
2. **Exhaustive `RecoveryClass` & Semantic `OracleErrorKind` (`crates/kernel/src/error.rs`, `crates/kernel/src/oracle.rs`)**:
   - Adds `RecoveryClass::{Transient, ContextHealing, Terminal}` and `OracleErrorKind::{OutputTruncated, ContentFiltered}`.
   - `OracleErrorKind::recovery_class(self)` is the single exhaustive `match`; `is_retryable(self)` derives directly from `matches!(self.recovery_class(), RecoveryClass::Transient)`.
   - `InferCaller` emits `OutputTruncated` when `FinishReason::MaxTokens` truncates capability calls and `ContentFiltered` when `FinishReason::ContentFilter` blocks generation.
3. **Unified Earliest-Eligible Retry+Failover Scheduler & Structured Stream Errors (`crates/oracle`)**:
   - `crates/oracle/src/retry.rs` (`CandidateSchedule`) tracks `(attempts, eligible_at)` per candidate, always picking the lowest-index ready candidate (`0ms` failover) and sleeping under `CancelToken` until the earliest `eligible_at` only when every remaining candidate is cooling down.
   - `crates/oracle/src/error.rs` replaces the removed `classify_sse_stream_error` with structured `classify_stream_error(provider, StreamErrorPayload)` fed by vendor `type`/`code`/`status` fields from all four protocol drivers (`anthropic`, `openai_chat`, `openai_responses`, `gemini`).
   - `protocol/mod.rs` (`dispatch_event`) upgrades **any** post-first-delta `RecoveryClass::Transient` stream error to `OracleErrorKind::StreamInterrupted`.
   - `OracleRouter::probe_model_with_cancel` explicitly passes `RetryPolicy::disabled()`.
4. **Decoupled Declarative Context Healing (`crates/kernel/src/runtime/recovery.rs`)**:
   - Removes `infer_with_overflow_healing`, `run_single_infer_attempt`, and `MAX_OVERFLOW_RETRIES` from `turn.rs`.
   - `infer_with_recovery` dispatches strictly on `err.oracle_recovery_class()`: `ContextHealing` advances through ordered `ContextHealingStage::{EmergencyCompact, DeterministicTrim}` (emitting unified `"runtime.recovery"` telemetry traces with `{ actor, class, stage, attempt, remaining_items }`), while `Transient` and `Terminal` propagate immediately without double-retrying.

### Positive Consequences

- **Compiler-enforced maintainability**: Adding any new `OracleErrorKind` forces an explicit `RecoveryClass` assignment, and future healing stages (such as historical multimodal media pruning) extend `ContextHealingStage` inside `recovery.rs` without touching `turn.rs`.
- **Resilient single-target runs with zero multi-target failover penalty**: Transient 429/5xx blips self-heal automatically on single-model routes while multi-target routes retain instant `0ms` failover.
- **No blind stalls on quota exhaustion**: Oversized `Retry-After` hints disqualify only the affected target immediately, preserving responsiveness and failover reachability.

### Negative Consequences

- **Breaking telemetry event consolidation**: `runtime.context_overflow_compacted` and `runtime.context_overflow_trimmed` are replaced by the single structured `runtime.recovery` trace kind (acceptable pre-1.0 under O-Machine's single-track evolution rule).
- **Additional `rand` dependency in `crates/oracle`**: Uses the workspace-pinned `rand 0.10` crate already present in `crates/gateway` and `crates/kernel` for Full-Jitter sampling.

## Pros and Cons of the Options

### Option 1: `RecoveryClass` + Earliest-Eligible `CandidateSchedule` + `runtime/recovery.rs`

- Good, because retry and failover emerge from one pure, deterministically testable scheduler with clear layer boundaries and zero double-retry amplification.
- Bad, because it introduces a small new config section (`[oracle.retry]`) and replaces legacy overflow trace names.

### Option 2: Sequential Per-Target Retry Exhaustion Before Failover

- Good, because it preserves strict primary-model stickiness during short blips.
- Bad, because a single `429 Retry-After: 5s` on primary stalls the user for 15+ seconds before ever trying a healthy backup target, defeating the purpose of hot failover chains.

### Option 3: Put Transient Retries Inside `kernel::runtime::turn`

- Good, because all retries would live in one loop.
- Bad, because `kernel` cannot see route candidates, provider-specific `Retry-After` cooldowns, or `inference.generate` / compaction callers outside `run_turn`, leading to duplicate retry logic and bloated `turn.rs` state machines.

### Option 4: Failover-Only Without Backoff Retries

- Good, because it adds zero code.
- Bad, because single-provider deployments fail entire long-horizon Bot runs on routine 429/502 blips despite already parsing `retry_after_ms`.

## Links

- [0004 — O-Machine v1.0 microkernel baseline](0004-microkernel-v1-baseline.md)
- [0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md)
- [AWS Architecture Blog — Exponential Backoff And Jitter](https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/)
- [Anthropic API — Handling Errors & Stop Reasons](https://docs.anthropic.com/en/api/errors)
