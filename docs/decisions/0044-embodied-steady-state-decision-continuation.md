# 0044 — Domain-Agnostic Steady-State Decision Continuation

## Status

Accepted
Class: architecture

## Context and Problem Statement

Live field runs of `oms-ext-embodied` with remote Decision Cerebellums (`openrouter_decisions` / `liquid/d1.3-ultra`) revealed that even when a Body is completely stationary (e.g., holding position, waiting for a player, or idling inside shelter) and emits identical substantive state every tick, any multi-choice `options[]`, `decision_axes[]`, or `topics` forces a full remote inference request on every perception heartbeat (2–5 Hz). Over minutes of calm standby, this burned hundreds of thousands of redundant prompt tokens and rapidly overwrote the bounded 512-entry `SessionRecorder` trace ring with identical standby entries.

Naive byte-equality caching over raw `CerebellumStepRequest` payloads never triggers in practice because every live Body advances monotonic frame telemetry on every heartbeat (`sequence`, `timestamp_ms`, `revision`, `time_of_day`, `age_ms`, `elapsed_ms`, `look_angles_radians`, ticking duration prose such as `(t=12340)` or `for 4.5s`, and sub-0.1 physics dust). Conversely, hardcoding Body-specific special cases (such as pruning axes when a Minecraft menu only contains `hold_position` without danger) creates fragile domain coupling and reduces gaze expressiveness during standby.

## Decision Drivers

- Keep `oms-ext-embodied` 100% domain-agnostic with zero game- or robot-specific pruning hacks.
- Eliminate redundant remote Cerebellum inference during genuinely unchanging periods without halting the Body's active behavior.
- Keep Body-side System-0 deadman watchdogs (e.g., 20 s without `body.execute`) satisfied while preserving instant safety fail-stop on real transport or daemon failures.
- Wake the remote Cerebellum immediately (`< 10 ms`, on the very next perception frame) whenever any substantive state, sensory cue, option, decision axis, topic, execution status, stall flag, or control/directive revision changes.
- Prevent coasting frames from flooding the 512-entry `SessionRecorder` black-box trace ring.

## Considered Options

1. **Domain-agnostic 8-tick steady-state continuation ("coasting") with normalized substantive SHA-256 fingerprint and 5 s local keepalive (Chosen)**
   - Compute a deterministic SHA-256 fingerprint over all semantically substantive fields of `CerebellumStepRequest` (directive, `body_guidance`, normalized `summary_text`, sorted canonical `state` stripped of purely volatile clock/age keys and quantized to `0.1` with a `0.085` zero deadband, quantized `tensors`, `frames` digest, `cues` `(source, text)`, `active_execution` `(action_id, interruptible, stalled)`, `options`, `decision_axes` `(name, choices)`, `topics`, and `escalation_codes`).
   - After `STEADY_STATE_THRESHOLD = 8` consecutive unchanged ticks producing the exact same discrete/structured decision with zero stalls and zero pending escalations, continue holding the committed `(option_id, axis_choices, params)` locally (`0 ms`, `0` tokens).
   - Emit one `HysteresisDecisionKind::SteadyStateContinued` trace record on entry (never flooding the trace ring on subsequent coasted ticks), increment `SessionSnapshot.steady_state_continued_ticks`, and dispatch a lightweight local `body.execute` keepalive every `5_000 ms` (resetting steady state immediately if the Body returns a non-`Accepted` ack).
   - Never apply to `ActionMode::ActionChunk` (open-loop VLA horizons always re-plan).
2. **Hard-stop the Body or pause the Cerebellum loop after N identical ticks**
   - Rejected: stopping the Body interrupts continuous hold/guard/watch actions and breaks Body-side posture/ambient controllers; continuing the committed decision preserves natural continuity.
3. **Body-specific axis/option pruning for stationary hold states**
   - Rejected: introduces fragile domain-specific "no danger" predicates into Body projection layers, duplicates steady-state logic per Body, and strips valid `gaze` choices during standby.
4. **Raw byte-equality comparison on `CerebellumStepRequest`**
   - Rejected: monotonic clocks (`sequence`, `timestamp_ms`, `time_of_day`, `age_ms`, `elapsed_ms`) change on every tick, so raw comparison would never activate.

## Decision Outcome

Chosen option: **Option 1 — Domain-agnostic 8-tick steady-state decision continuation with normalized substantive SHA-256 fingerprint and 5 s local keepalive**, implemented in `extensions/embodied/src/session/steady_state.rs` and wired into `SessionCoordinator` and `control_loop.rs`.

### Consequences

- **Zero remote standby token burn across all Bodies**: Any discrete/structured Body settles to `0` remote LLM calls after 8 unchanged ticks regardless of how many options, axes, or topics remain visible in its menu.
- **Zero false System-0 watchdog halts**: The `5_000 ms` local keepalive keeps Body deadman timers alive while `oms-ext-embodied` is healthy and still trips immediately on a real crash or disconnect.
- **Full black-box trace visibility**: Recording a single `steady_state_continued` entry on entry plus the `steady_state_continued_ticks` counter keeps `embodied.session.trace` focused on real decision transitions.
- **Zero-delay reactivity**: Any real movement (`>= 0.1`), health/food/phase/inventory/cue/option/axis/topic change, stall flag, `BrainToolActive` transition, `set_directive`, `control_revision` bump, or rejected keepalive ack resets the tracker and evaluates the remote Cerebellum on that exact tick.

## Pros and Cons of the Options

### Option 1: Domain-agnostic 8-tick steady-state continuation + 5 s local keepalive

- Good, because one universal mechanism in `oms-ext-embodied` covers Minecraft, future robotics, drones, and desktop Bodies with zero per-Body special cases.
- Good, because continuing the committed decision keeps continuous hold/guard actions smooth and preserves System-0 deadman watchdog semantics.
- Good, because `0` trace-ring spam preserves hours of real decision history inside the 512-entry ring buffer.
- Bad, because Bodies with custom volatile clock key names outside standard `*age_ms`/`*timestamp_ms`/`revision`/`time_of_day` conventions simply stay in normal remote evaluation until those keys stop changing (safe fail-open degradation).

### Option 2: Hard-stop on unchanged context

- Good, because it requires no local keepalive dispatch.
- Bad, because halting breaks continuous hold/idle behaviors and forces extra transitions when waking.

### Option 3: Body-side stationary axis pruning

- Good, because a quiet hold could short-circuit on tick 1.
- Bad, because it pushes fragile "no danger" heuristics into every Body adapter and removes valid gaze choices.

### Option 4: Raw request byte equality

- Good, because it avoids normalization rules.
- Bad, because monotonic timestamps and age counters prevent it from ever triggering in real deployments.

## Links

- [0025 — Standalone `extensions/embodied` architecture](0025-embodied-extension-architecture.md)
- [0042 — Embodied Turn-Scoped S1/S2 Yield, Emergency Release Parity, Non-Actuating Domain Tools, and Single-Option Short-Circuit](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md)
- [0043 — Body-Declared Static Cerebellum Guidance and Bounded `ControlAck` Halt Barrier](0043-body-declared-cerebellum-guidance-and-control-ack-barrier.md)
