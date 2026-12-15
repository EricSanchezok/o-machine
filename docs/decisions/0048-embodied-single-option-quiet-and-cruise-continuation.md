# 0048 — Single-Option Quiet Continuation and Event-Driven Cruise Throttling in `oms-ext-embodied`

## Status

Accepted
Class: architecture

## Context and Problem Statement

[0044](0044-embodied-steady-state-decision-continuation.md) eliminated redundant remote Cerebellum calls when a Body's full normalized substantive perception stayed constant for 8 consecutive ticks (`STEADY_STATE_THRESHOLD = 8`). Live production traces of `oms-ext-embodied` (`openrouter_decisions` / `liquid/d1.3-ultra`) revealed two large remaining classes of provably redundant remote calls where the substantive fingerprint still churned on nearly every 500 ms perception tick:

1. **Single-option quiet menus with ambient background drift**: When a Body offered only a single action option (`options.len() == 1`), zero topics, and zero sensory cues, but retained a multi-choice decision axis (such as `gaze`), [0042](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md)'s full local short-circuit could not fire, and any minor ambient telemetry drift outside the menu (distant background entities, companion movement, or per-second countdown fields like `despawn_eta_s` / `~297s`) repeatedly reset the 8-tick substantive streak. In one 12-minute live trace, 72% of all remote Cerebellum calls (365/507 requests) occurred on `option_count == 1` frames returning the exact same decision every 500 ms.
2. **Smooth continuous execution ("cruise")**: While a Body actively executed a multi-second movement or continuous task (`active_execution.action_id == committed.option_id`), its own changing position/distance broke `substantive` equality on every tick even though the available options, decision axes, topics, and cues were unchanged and no hazard or dialogue had appeared. Polling the remote Cerebellum every 500 ms during uninterrupted travel accounted for another ~22% of remote calls (110/507 requests), returning the exact same choice on 96.3% of consecutive ticks.

Both gaps are structural to any discrete/structured Embodied Body (games, mobile robots, drones) and must be solved inside `oms-ext-embodied` without introducing domain-specific heuristics or sacrificing `0 ms` event responsiveness.

## Decision Drivers

- Keep `oms-ext-embodied` 100% domain-agnostic (zero Body-specific action names, entity types, or heuristics).
- Cut redundant remote Cerebellum token burn across quiet single-option holding and smooth active cruise while keeping `0 ms` immediate wakeup on any newly appearing option, cue, topic, urgency escalation, axis-choice change, stall, or revision bump.
- Preserve [0044](0044-embodied-steady-state-decision-continuation.md)'s guarantee that an unexpected state shift while stationary (such as knockback during a multi-option hold) wakes the remote Cerebellum immediately on that tick.
- Preserve vision/tensor fidelity: never bypass remote evaluation on vision (`frames`) or continuous `tensors` streams via structural-only shortcuts.
- Keep trace-ring telemetry legible by recording one entry note distinguishing `steady-state`, `single-option quiet`, and `cruise` continuation without flooding the 512-entry `SessionRecorder`.

## Considered Options

1. **Three-tier domain-agnostic continuation in `SteadyStateTracker` (Chosen)**
   - Expand volatile countdown normalization (`despawn_eta_s`, `directive_ttl_remaining_s`, `*_eta_s`, `*_remaining_s`, and `~<digits>s` in `summary_text` and option labels) and lower `STEADY_STATE_THRESHOLD` from `8` to `3`.
   - Add **Single-Option Quiet Continuation** (`SINGLE_OPTION_QUIET_THRESHOLD = 1`): when `options.len() == 1`, `topics.is_empty()`, `cues.is_empty()`, `frames.is_empty()`, `tensors.is_empty()`, and `!stalled`, compute a structural `single_option_quiet` fingerprint over `(directive_revision, control_revision, cerebellum_id, mode, options[0].id, decision_axes names + choice keys, escalation_codes)`. After 1 remote confirmation, hold `(option_id, axis_choices, params)` locally with 5 s keepalives; wake in `0 ms` if a 2nd option, topic, cue, axis-choice key, stall, or revision change appears.
   - Add **Event-Driven Smooth-Cruise Continuation** (`CRUISE_STREAK_THRESHOLD = 2`, `CRUISE_RECHECK_MS = 2_000 ms`): when `active_execution` is non-stalled, `committed.option_id == exec.action_id`, `cues.is_empty()`, zero `High`/`Urgent` topics, `frames.is_empty()`, `tensors.is_empty()`, and `substantive` state is actively progressing across consecutive remote ticks under an identical `cruise` fingerprint (sorted option IDs/flags, topic keys/urgencies, decision-axis names + choice keys, escalation codes), throttle routine remote re-evaluation to `2_000 ms` while waking in `0 ms` on any structural change, cue, high-urgency topic, completion, or stall.
2. **Global fixed rate-limit (e.g., cap `max_rate_hz` to 0.5 Hz)**
   - Rejected: introduces up to 2 s reaction latency on sudden hazards, attacks, dialogue cues, or stalls.
3. **Aggressive Body-side state stripping and menu pruning**
   - Rejected: hides real environmental context from Brain/Cerebellum inspection, requires duplicating brittle heuristics in every Body adapter, and still leaves multi-option smooth locomotion polling at 2 Hz.

## Decision Outcome

Chosen option: **Option 1 — Three-tier domain-agnostic continuation in `SteadyStateTracker`**, implemented in `extensions/embodied/src/session/steady_state.rs` and wired through `extensions/embodied/src/session/mod.rs` and `extensions/embodied/src/session/control_loop.rs`.

### Consequences

- **Cold-start standby cost drops 62.5%**: stationary sessions enter zero-token continuation after 3 ticks instead of 8.
- **Quiet single-option holding drops to 1 remote call per structural state**: ambient background jitter no longer triggers continuous 2 Hz remote inference while `options.len() == 1`, yet any new option, cue, topic, or newly available gaze choice wakes in `0 ms`.
- **Smooth continuous movement drops from 2 Hz to 0.5 Hz routine rechecks with `0 ms` hazard/event interrupts**: active locomotion retains full responsiveness to newly spawned threats, dialogue cues, stalls, or menu transitions.
- **Stationary disturbance safety preserved**: `cruise_streak` advances only when `substantive` fingerprints actively change across remote confirmations, so a stationary multi-option hold that suddenly shifts position wakes immediately on that exact tick.
- **Vision/VLA safety preserved**: non-empty `frames` or `tensors` disable `single_option_quiet` and `cruise`, falling back exclusively to exact `substantive` matching.

## Pros and Cons of the Options

### Option 1: Three-tier domain-agnostic continuation in `SteadyStateTracker`

- Good, because all three mechanisms are 100% domain-agnostic and share one clean, auditable state machine with zero Body-specific identifiers.
- Good, because `0 ms` event-driven wakeups preserve combat, survival, and conversational responsiveness while removing provably redundant calls.
- Good, because trace notes explicitly distinguish `steady-state`, `single-option quiet`, and `cruise` entries without flooding `SessionRecorder`.
- Bad, because a Body that deliberately relies on `summary_text`-only changes while keeping `options`, `topics`, `cues`, and `decision_axes` structurally identical during smooth active motion waits up to `2_000 ms` for the next routine cruise recheck (mitigated by Bodies surfacing urgent shifts as options, topics, or cues).

### Option 2: Global fixed rate-limit (`0.5 Hz`)

- Good, because it requires no fingerprint logic.
- Bad, because it degrades reaction latency on sudden hazards, stalls, and speech cues across every scenario.

### Option 3: Aggressive Body-side state stripping

- Good, because it keeps `oms-ext-embodied` unchanged.
- Bad, because every Body adapter must reinvent fragile suppression logic and still pays 2 Hz remote calls whenever its own coordinates change during travel.

## Links

- [0042 — Embodied Turn-Scoped S1/S2 Yield, Emergency Release Parity, Non-Actuating Domain Tools, and Single-Option Short-Circuit](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md)
- [0044 — Domain-Agnostic Steady-State Decision Continuation](0044-embodied-steady-state-decision-continuation.md)
