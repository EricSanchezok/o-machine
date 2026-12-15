# 0047 — Sideband Brain Activity Telemetry (`body.activity`) for Embodied Bodies

## Status

Accepted
Class: architecture

## Context and Problem Statement

When a user interacts with an embodied specialist Bot inside a real-time environment (such as chatting with a companion in Minecraft), System-2 turns that combine extended reasoning, terrain surveys, and workspace engineering scripts can run for 5–40 seconds before emitting an in-world reply. Without intermediate visibility, the avatar appears frozen or unresponsive while the Brain is actively working.

## Decision Drivers

- **Zero extra LLM tokens and zero conversation pollution**: Intermediate progress must come from kernel telemetry rather than prompting the LLM to narrate tool calls in-world.
- **Strict domain agnosticism in `o-machine`**: `crates/kernel`, `crates/proto`, `crates/gateway`, `apps/server`, and `extensions/embodied` must remain free of Minecraft-specific HUD, bubble, or copywriting concepts.
- **Non-blocking and privacy-preserving**: High-frequency `StreamFrame::Reasoning` bursts (30–60 tok/s) must never back-pressure `SignalBus` or starve `body.control`/`body.execute`, and raw reasoning transcripts, chat bodies, or credentials must never be forwarded to a Body.

## Considered Options

1. **One-way fire-and-forget `body.activity` sideband telemetry in `extensions/embodied`** — subscribe to `SignalTopic::Stream` (granting `timeline_read` in `extensions/embodied/extension.toml`), coalesce bursty deltas into coarse phase transitions (`thinking`, `tool_running`, `responding`, `idle`) with strictly allowlisted, credential-free `tool_hint` metadata, and push via non-blocking `mpsc::Sender::try_send`.
2. **Prompt the LLM to call a status narration tool or in-world chat between tool calls** — let the Brain itself report progress manually.
3. **Add a bespoke kernel `SignalTopic::Activity` variant for non-transcript tool metadata** — modify `crates/proto`, `crates/kernel`, and `crates/gateway` to publish a separate stripped activity topic.

## Decision Outcome

Chosen option: **Option 1 — One-way fire-and-forget `body.activity` sideband telemetry in `extensions/embodied`**.

- Extends `om-body/0-beta` with an optional server-to-body `body.activity` envelope (`BodyActivityEvent { phase, turn_id, tool_name, tool_hint, started_at_ms, timestamp_ms }`) requiring no acknowledgement and ignored silently by Bodies that omit `onActivity`.
- Grants `timeline_read` to `extensions/embodied/extension.toml` so `SignalFilter::validate_for_permissions` authorizes `SignalTopic::Stream`, while keeping `crates/proto`, `crates/kernel`, `crates/gateway`, and `apps/server` untouched.
- Enforces strict isolation and scrubbing inside `extensions/embodied/src/session/activity.rs`: ignores `Actor::Foreground` and unbound Bots, discards raw `Reasoning`/`Text` payloads, extracts `tool_hint` (<= 80 chars) strictly from an explicit allowlist of non-secret fields, and delivers frames via non-blocking `try_send`.

## Pros and Cons of the Options

### Option 1: One-way `body.activity` sideband in `extensions/embodied`

- Good, because any embodied Body (Minecraft 3D overhead thought bubbles, desktop pets, physical robot LEDs/displays) gains live System-2 visibility at zero extra LLM token cost and zero core kernel churn.
- Good, because `try_send` and per-session coalescing prevent back-pressure on `SignalBus` or Body motor control loops.
- Bad, because upgrading `oms-ext-embodied` requires explicit operator approval (`--approve-permissions`) for adding `timeline_read`.

### Option 2: LLM-narrated status messages

- Good, because no extension or protocol changes are needed.
- Bad, because it burns extra tokens and latency, pollutes `Timeline::Bot`, and fails during batched tool calls or long single-turn reasoning.

### Option 3: New kernel `SignalTopic::Activity`

- Good, because `extensions/embodied` would not need `timeline_read`.
- Bad, because it duplicates `SignalTopic::Stream` lifecycle publishing across `proto`, `kernel`, and `gateway` for a single consumer, increasing core microkernel surface area.

## Links

- Embodied dual-brain architecture: [0025 — Standalone `extensions/embodied` architecture](0025-embodied-extension-architecture.md)
- Turn-scoped yield & non-actuating tools: [0042 — Turn-Scoped S1/S2 Yield and Non-Actuating Tools](0042-embodied-turn-scoped-yield-release-and-single-option-short-circuit.md)
