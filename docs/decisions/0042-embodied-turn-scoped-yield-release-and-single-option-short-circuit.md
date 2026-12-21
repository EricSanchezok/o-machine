# 0042 — Embodied Turn-Scoped S1/S2 Yield, Emergency Release Parity, Non-Actuating Domain Tools, and Single-Option Short-Circuit

## Status

Accepted
Class: architecture

## Context and Problem Statement

Live end-to-end operation of `extensions/embodied` with a real Brain (`System 2`) and high-frequency Cerebellum (`System 1`, e.g. `jev-latest` / `openrouter_liquid_d13`) exposed four interacting coordination and protocol defects:

1. **Emergency-hold split-brain deadlock**: When a Brain called `stop(emergency=true)`, OMS transitioned the session to `SessionState::EmergencyHold` and sent `BodyControlMode::EmergencyHold` (setting `remoteHold = true` on the Body). When the Brain subsequently called `stop(emergency=false)`, OMS transitioned its own state back to `ReadyIdle` while sending `BodyControlMode::SoftPause` — which Bodies intentionally preserve `remoteHold` across. Worse, `detach -> attach` only sent `SafetyLock` / `EmergencyHold` / `HumanTakeover` during `sync_control_hold`, never `BodyControlMode::Release` when OMS was unlocked. As a result, a single self-initiated emergency stop permanently deadlocked the Body (`Control changed` / dropped directives) even across re-attaches, while `read_only` tools were also blocked during `EmergencyHold` / `SafetyLocked`, blinding the Brain from diagnosing the hazard.
2. **Mid-turn S1/S2 tug-of-war**: `ToolLeaseGuard::drop` resumed `SessionState::CerebellumActive` the instant an individual mutating domain tool returned — even while the Brain was still mid-turn inspecting the tool result and issuing its next tool call. During those few seconds between tool calls in the same Brain turn, S1 fired uncoordinated actions, collided with Brain's second tool call, and caused repeated arbitration churn.
3. **Non-physical domain tools needlessly interrupting S1**: Domain tools that mutate non-physical state (such as social chat, waypoint memory, or blueprint drafting) do not actuate Body motors, yet treating every non-`read_only` tool as motor-actuating suspended S1 locomotion and triggered unnecessary control-revision handoffs.
4. **Single-option menu provider 422 circuit-breaking**: When a Body projects a single physically valid discrete option (for example, `params: { allowed: ["hold"] }`), forwarding a 1-choice request to decision providers that require `>= 2` choices (such as OpenRouter `liquid/d1.3-ultra`) triggers HTTP 422 errors and trips the Cerebellum circuit breaker despite the decision being mathematically deterministic.

## Decision Drivers

- Preserve strict domain-neutrality in `extensions/embodied` (zero Minecraft or domain-specific tool names or axis names in Rust).
- Guarantee S1 never fights the Brain mid-turn AND never dies permanently after a Brain turn finishes.
- Preserve operator safety invariants: a Brain's `stop(emergency=false)` must never clear an operator `SafetyLocked`, `operator_emergency_stop`, or `PausedByHuman` state.
- Keep `read_only` observation available during holds so the Brain can inspect sensors and recover safely.
- Avoid unnecessary network latency and provider 422 failures when a discrete choice is degenerate (`options.len() == 1`).

## Considered Options

1. **Turn-Scoped Yield + `Release` parity + `BodyHandshake::non_actuating_tools` + 1-option short-circuit (Selected)**
   - Keep `BrainToolActive` active after a motor-actuating tool completes until `Signal::BotStatusChanged(Idle | Failed | Cancelled)`, an explicit `set_directive`, or a `25s` safety cap expires (`turn_reservation_deadline_ms`), then resume if the current binding and assignment permit it.
   - Emit `BodyControlMode::Release` on Brain-initiated `stop(emergency=false)`, on detaching from a clearable `EmergencyHold`, and on `attach`/reconnect whenever OMS is unlocked (`ReadyIdle`/`CerebellumActive`); allow `read_only` domain tools while held/locked.
   - Add an optional `non_actuating_tools: Vec<String>` list on `BodyHandshake` (validated against `domain_tools`, defaulting empty) so Bodies declare non-motor mutating tools without hardcoding domain names in OMS.
   - Short-circuit `DiscreteChoice` frames with `options.len() == 1` deterministically at `latency_ms = 0` before calling the remote Cerebellum HTTP driver.
2. **Pause S1 indefinitely after any Brain tool until next `set_directive`**
   - Eliminates mid-turn collisions, but permanently silences S1 whenever the Brain performs a brief helper action (e.g. equipping gear or eating) without re-issuing `set_directive`.
3. **Keep immediate per-tool S1 resume and rely purely on Body-side debouncing**
   - Leaves a multi-second mid-turn race window between sequential Brain tool calls where OMS dispatches new `body.execute` commands against stale Brain intent.
4. **Pad 1-option frames with a synthetic dummy option before calling remote Cerebellum**
   - Wastes network RTT and risks the remote model selecting or assigning probability mass to a non-existent synthetic choice.

## Decision Outcome

Chosen option: **Option 1** — Turn-Scoped Yield, `BodyControlMode::Release` parity, `non_actuating_tools` handshake declaration, and deterministic single-option short-circuit.

### Live Contract

- **`extensions/embodied/src/contract/wire.rs` & `validation.rs`**: `BodyHandshake` carries optional `non_actuating_tools: Vec<String>` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`). Every entry must match a declared `domain_tool` with no duplicates.
- **`extensions/embodied/src/session/state.rs`, `mod.rs`, `directive.rs`, `control_loop.rs`, `handler/mod.rs`**:
  - `invoke_body_domain_tool` allows `CapabilityEffect::ReadOnly` tools during `EmergencyHold`, `SafetyLocked`, and `PausedByHuman` (still enforcing lease ownership).
  - Non-actuating tools (`read_only` or listed in `non_actuating_tools`) execute without transitioning to `BrainToolActive` or interrupting S1.
  - Motor-actuating tools transition to `BrainToolActive`; when the last in-flight motor tool's `ToolLeaseGuard` drops while a directive is active and unlocked, the session remains in `BrainToolActive` with `turn_reservation_since_ms` set to the time of settlement. The deadline is 25 seconds later.
  - `EmbodiedHandler::on_signal` routes `Signal::BotStatusChanged { status: Idle | Failed | Cancelled }` to `SessionCoordinator::on_bot_turn_ended`, ending the reservation once physical tools have settled. A valid assignment with a bound controller resumes and wakes `LatestPerceptionSlot`. `set_directive` and the control-loop deadline timer also release yield cleanly.
- **`extensions/embodied/src/session/mod.rs` & `reconnect.rs`**:
  - `stop(emergency=false)` clears a Brain-initiated `EmergencyHold` back to `ReadyIdle` and sends `BodyControlMode::Release`; it strictly rejects attempts to clear `operator_emergency_stop`, `is_safety_locked()`, or `PausedByHuman`.
  - `sync_control_hold` sends `BodyControlMode::Release` on `attach` / reconnect when OMS is in `ReadyIdle` or `CerebellumActive` so stale Body `remoteHold` flags can never persist across sessions.
- **`extensions/embodied/src/cerebellum/driver/decision/mod.rs`**:
  - Inside `DecisionDriver::step` (covering all 5 decision protocols: OpenRouter Decisions, TypeSafe SystemOne, Gemini Decisions, OpenAI Decisions, and Decision Evaluate), every prepared question (`action`, hierarchical `group*`, `axis:*`, `escalation`) with `choices.len() == 1` is deterministically resolved locally (`p = 1.0`, `entropy = 0.0`, `candidate_mass = 1.0`) and omitted from the remote HTTP payload. If other questions still have `>= 2` choices, only those are sent remotely and merged with the local deterministic answers; if all questions are single-option, the HTTP round-trip is skipped entirely (`latency_ms = 0`, 0 tokens).

## Pros and Cons of the Options

### Option 1 (Selected)

- Good, because Brain multi-tool turns run without S1 interruption while S1 resumes automatically within milliseconds of turn completion.
- Good, because `Release` parity eliminates split-brain `remoteHold` deadlocks without weakening operator kill-switches.
- Good, because `non_actuating_tools` keeps `extensions/embodied` 100% domain-agnostic while letting Bodies separate speech/memory/drafting from motor actuation.
- Good, because 1-option short-circuit eliminates HTTP 422 circuit-breaker trips and saves latency/tokens.
- Bad, because Bodies upgrading to declare `non_actuating_tools` must also update their SDK transport gating to match (optional field remains backward-compatible with older Bodies).

### Option 2 (Indefinite pause until `set_directive`)

- Good, because implementation is trivial.
- Bad, because it breaks continuous S1 autonomy whenever the Brain invokes a one-off tool without rewriting the directive.

### Option 3 (Immediate per-tool resume)

- Good, because S1 resumes slightly earlier after single-tool turns.
- Bad, because multi-tool Brain turns repeatedly collide with S1 ticks between tool calls.

### Option 4 (Synthetic dummy option padding)

- Good, because remote providers receive `>= 2` options.
- Bad, because it wastes an inference round-trip and contaminates confidence/entropy telemetry.

## Links

- [0025 — Standalone `extensions/embodied` architecture](0025-embodied-extension-architecture.md)
- [0034 — Bind execution to the Body control revision](0034-body-control-revisions.md)
- [0039 — Agent-Native Embodied Surface and Static Body Context Projection](0039-agent-native-embodied-surface-and-static-body-context.md)
