# 0043 — Body-Declared Static Cerebellum Guidance and Bounded `ControlAck` Halt Barrier

## Status

Accepted
Class: architecture

## Context and Problem Statement

Live field runs of `oms-ext-embodied` with remote Decision Cerebellums (`openrouter_decisions` / `liquid/d1.3-ultra`) and external Body Adapters surfaced two runtime contract gaps:

1. **Zero trusted Body-level domain intuition in the System-1 prompt prefix**:
   `DecisionDriver::build_prompt_sections` placed only `Directive Intent / Rules / Params` in the static KV-cached prefix while wrapping all `BodyPerceptionFrame` fields inside `<untrusted_body_telemetry>`. Furthermore, `action_questions` instructed the decision model to `"Follow the directive and rules ... maintain continuity"`, causing System-1 to march straight into sudden hazards whenever the Brain's concise directive did not enumerate survival rules. At the same time, embedding domain-specific rules (e.g., health, armor, combat, or game mechanics) inside `oms-ext-embodied` would violate the microkernel's zero-prior universality across non-game Bodies (manipulator arms, humanoids, drones).
2. **Fire-and-forget `body.control` halt race (`stop()` → immediate `invoke_tool`)**:
   `SessionCoordinator::finalize_halt` dispatched `handle.control(cmd)` over WebSocket without awaiting `body.control_ack`. When a Body queued `SoftPause` behind active work while Brain immediately invoked a subsequent domain tool, the new tool could enter execution before the prior `SoftPause` ran and then be aborted by `SoftPause`'s cancellation sweep with an opaque interruption error.

## Decision Drivers

- Preserve strict zero-prior universality in `oms-ext-embodied` (zero hardcoded game, robotics, or domain boilerplate).
- Keep Body-level operational intuition trusted, static per connection, and KV-cache friendly (outside `<untrusted_body_telemetry>` and hashed into `prefix_cache_key`).
- Avoid artificially pruning valid discrete options from the Cerebellum menu; improve System-1 judgment via rich Body-owned context instead.
- Eliminate the `stop()` → `invoke_tool` control-ordering race without blocking indefinitely if a Body hangs or disconnects mid-halt.

## Considered Options

1. **Optional `BodyHandshake.cerebellum_guidance` static prefix passthrough + bounded `ControlAck` halt barrier (Chosen)**
   - Add optional `cerebellum_guidance?: String` (`1..=16_384` bytes, non-blank) to `BodyHandshake` (`om-body/0-beta`) and pass it through `CerebellumStepRequest.body_guidance`.
   - Prepend `body_guidance` verbatim at the start of the KV-cached prompt prefix (before `Directive Intent`, outside `<untrusted_body_telemetry>`) in `DecisionDriver` and in the static system message of `OpenAiChatDriver`, injecting nothing when `None`.
   - Remove the blind directive-continuity override bias from `action_questions` so immediate hazards compete fairly with active goals.
   - Track `ControlProgress` on `BodySession` through a `tokio::sync::watch` channel updated by `confirm_control` and `reset_connection_state`. After enqueue, [control delivery](../../extensions/embodied/src/session/control_delivery.rs) waits up to 1,500 ms for `acknowledged_revision` to reach the target or `connection_generation` to change.
2. **Inject domain guidance inside per-tick `BodyPerceptionFrame.summary_text`**
   - Rejected: places trusted Body intuition inside `<untrusted_body_telemetry>` (lowering instruction authority and defeating prompt-injection separation) and breaks static KV prefix caching by repeating ~800–1,000 tokens in the dynamic suffix every tick.
3. **Hardcode a generic "universal embodied baseline" prompt inside `oms-ext-embodied`**
   - Rejected: adds redundant token overhead to every Body, leaks internal architecture vocabulary, and inevitably embeds assumptions that fail to generalize across robotic arms, drones, and virtual avatars.
4. **Make `body.control` synchronously block indefinitely until `body.control_ack`**
   - Rejected: an unresponsive or disconnecting Body would stall `stop()`, `detach()`, and emergency-stop paths indefinitely.

## Decision Outcome

Chosen option: **Option 1 — Optional `BodyHandshake.cerebellum_guidance` static prefix passthrough + bounded `ControlAck` halt barrier**, together with tighter `agent-native-surface`-compliant Brain instructions on `ext_embodied_body` (`set_directive` concise `<200`-token single-focus `intent` + `rules` + structured `params`, ending turns after `set_directive`, and avoiding `observe` polling loops).

### Consequences

- **Domain neutrality preserved**: Bodies that omit `cerebellum_guidance` send prompts starting directly with `Directive Intent:` with zero extra bytes.
- **KV cache reuse**: Because `body_guidance` sits at the very start of `prefix` and is folded into `prefix_cache_key`, every System-1 tick under a connection reuses cached prefix KV entries across directive updates.
- **Causal halt ordering**: `stop()`, `lock_body()`, and `operator_emergency_stop()` wait for the Body's `body.control_ack` (bounded at `1_500ms`, waking immediately on ack or disconnect), eliminating `SoftPause` overtaking subsequent domain tools when paired with SDK-side control-queue barriers.

## Pros and Cons of the Options

### Option 1: Optional `BodyHandshake.cerebellum_guidance` + bounded `ControlAck` barrier

- Good, because `oms-ext-embodied` stays 100% domain-agnostic while every Body can supply deep, idiomatic real-time intuition.
- Good, because static prefix placement maximizes remote KV cache hits and keeps trusted Body guidance outside `<untrusted_body_telemetry>`.
- Good, because `watch::Sender<(u64, u64)>` adds zero lock contention and unblocks immediately on either ack or disconnect.
- Bad, because a misbehaving Body that never emits `body.control_ack` incurs up to `1_500ms` latency on `stop()`.

### Option 2: Per-tick `summary_text` injection

- Good, because it requires no protocol field addition.
- Bad, because it mixes trusted domain rules with untrusted world text and pays full uncached prompt tokens every tick.

### Option 3: Hardcoded universal embodied policy in `oms-ext-embodied`

- Good, because every Body gets fallback text automatically.
- Bad, because generic prose adds noise, bloats prompts, and misfires across heterogeneous physical and virtual Bodies.

### Option 4: Unbounded `ControlAck` wait

- Good, because it strictly serializes every halt.
- Bad, because a frozen Body transport deadlocks operator emergency stops and detaches.

## Links

- [0025 — Standalone `extensions/embodied` architecture](0025-embodied-extension-architecture.md)
- [0034 — Bind execution to the Body control revision](0034-body-control-revisions.md)
- [0039 — Agent-Native Embodied Surface and Static Body Context Projection](0039-agent-native-embodied-surface-and-static-body-context.md)
- [0042 — Embodied Turn-Scoped S1/S2 Yield, Emergency Release Parity, Non-Actuating Domain Tools, and Single-Option Short-Circuit](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md)
