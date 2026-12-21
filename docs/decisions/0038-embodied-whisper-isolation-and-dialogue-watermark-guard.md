# 0038 — Embodied whisper channel framing and single-watermark pre-commit dialogue guard

## Status

Accepted
Class: architecture

## Context and Problem Statement

In real-time embodied sessions, System-2 Brain inference takes 2–4 seconds while incoming dialogue is delivered asynchronously via `BodyEvent::Dialogue` (`Priority::High`) so normal conversation does not violently abort streaming token generation. Previously:

1. `BodyEvent::Dialogue` assumed public-only speech, forcing Bodies to drop private whispers rather than deliver them with explicit privacy boundaries.
2. When a player changed their mind mid-inference (or typed a split multi-line message), mutating `set_directive` or Body domain tool calls generated from the pre-interruption context executed before O-Machine drained `PriorityInbox` into `ctx.items`.

We needed a domain-neutral design that closes both gaps cleanly with the shortest possible causal path and zero bloat in `crates/kernel` or `BeforeInfer`.

## Decision Drivers

- **Zero kernel or `BeforeInfer` prompt bloat**: Every delivered utterance already lives in `ctx.items`; duplicating sequence watermarks in prompt text wastes tokens and goes stale mid-turn.
- **Zero false interruptions of survival/reflexes or distant chatter**: S0 reflexes, S1 Cerebellum loops, survival/positioning actions, and distant unrelated chat must never stall the avatar.
- **Single-source pre-commit gating**: Avoid duplicating domain-specific tool/sub-action exemptions inside domain-neutral `om-ext-embodied`.
- **Causal soundness**: Never mark an undrained message as seen, and never trap the Brain in an infinite retry loop after surfacing a new utterance.

## Considered Options

1. **Single monotonic `Utterance.sequence` watermark (`dialogue_watermark`) + `DialogueChannel` + `Utterance.relevant` (Chosen)**: `om-ext-embodied` tracks `last_accepted_by_inbox_seq` / `brain_seen_seq` causally across `BeforeInfer` and `BrainCallGuard`, gates `set_directive` directly, and relays `dialogue_watermark` on `body.invoke_tool` / `body.tool_result` so each Body runs one unified `checkAction` gate across all three race windows (Body debounce buffer, WS flight, and LLM thinking).
2. **Promote all player chat to `Priority::Urgent` preemption**: Immediately aborts LLM generation on any incoming chat line.
3. **Duplicate tool/sub-action gating predicates in `BodyHandshake` and enforce inside `om-ext-embodied`**: Declare per-argument exemption schemas on handshake so `om-ext-embodied` intercepts domain tools before WS dispatch.
4. **Separate physical Bot session per whisper peer**: Isolate private whispers into a separate Bot history completely hidden from public play.

## Decision Outcome

Chosen option: **Option 1 — Single monotonic `Utterance.sequence` watermark + `DialogueChannel` + `Utterance.relevant`**.

- Keeps `om-ext-embodied` 100% domain-neutral while delegating domain-specific tool/sub-action semantics (e.g. exempting `defend` and `chat` while gating `mine`/`place`) to the owning Body's single `checkAction` check.
- Covers the Body debounce window, WS in-flight window, and LLM inference/`PriorityInbox` window with one integer comparison (`local_latest_relevant_seq > dialogue_watermark`).
- Preserves continuous companion memory on the persistent Bot while explicitly framing private whisper batches (`PRIVATE WHISPER from <peer>`) outside `<untrusted_body_telemetry>`.

## Pros and Cons of the Options

### Option 1 — Single monotonic watermark + `DialogueChannel` + `relevant`

- Good, because one causal counter closes all three race windows with zero kernel changes and zero `BeforeInfer` prompt tokens.
- Good, because `om-ext-embodied` stays strictly domain-neutral without encoding Body-specific action exemptions.
- Good, because `BrainCallGuard` freezes the step watermark across parallel calls and advances cleanly once `bot_talk` has enqueued into `PriorityInbox`.
- Bad, because domain tool interception pays one local/LAN Body round-trip (typically `< 15ms`) before returning the intercepted result.

### Option 2 — Promote all chat to `Priority::Urgent`

- Good, because it requires no watermark tracking inside `om-ext-embodied`.
- Bad, because rapid multi-sentence player typing repeatedly aborts in-flight inference, doubling latency and token spend even for read-only queries or greetings.
- Bad, because it still cannot catch utterances sitting inside the Body's debounce buffer or arriving while `body.invoke_tool` is already in flight.

### Option 3 — Declarative per-argument gating rules on `BodyHandshake`

- Good, because intercepted domain tools save one WS round-trip when the utterance already reached `om-ext-embodied`.
- Bad, because it introduces complex per-argument predicate schemas and splits gating logic across two processes (Body must still gate locally for its own debounce buffer).

### Option 4 — Physical Bot session split for whispers

- Good, because private text cannot exist in the public Bot's context window.
- Bad, because the companion loses continuity between private coordination and live cooperative play; explicit protocol framing plus deterministic Body-side anti-leakage guardrails preserve continuity safely.

## Links

- Spec: [0036-embodied-dialogue-isolation-and-precommit-guard.md](../specs/0036-embodied-dialogue-isolation-and-precommit-guard.md)
- Wire contract: [wire.rs](../../extensions/embodied/src/contract/wire.rs)
- Session watermark & dialogue delivery: [state.rs](../../extensions/embodied/src/session/state.rs), [dialogue.rs](../../extensions/embodied/src/session/dialogue.rs)
- Integration proof: [dialogue.rs](../../extensions/embodied/tests/integration/scenarios/dialogue.rs)
