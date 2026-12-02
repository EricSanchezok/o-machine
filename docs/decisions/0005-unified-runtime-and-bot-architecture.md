# Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture

## Status

Accepted
Class: architecture

## Context and Problem Statement

While refining the initial [0004](0004-microkernel-v1-baseline.md) proposal, five structural issues emerged in the stateless `Job`/`SubTask` + two-timeline (`Main` vs `Job`) design:
1. Writing outbound `send` replies onto the same timeline as Foreground's internal `(Assistant(calls), CapabilityResult)` steps risked breaking 1:1 `tool_use`/`tool_result` pairing and leaking internal thoughts into `ClientFrame::Sync`.
2. Implicit `reply_source` guessing forced artificial replies on background wakeups, whereas auto-forwarding `SubTask` `final_response` risked infinite polite ping-pong loops across peer agents.
3. Separate turn loops, ad-hoc `steer` mailboxes, and hardcoded `max_steps` cliffs created divergent preemption semantics between Foreground and workers.
4. Mounting raw external tool schemas on Foreground bloated KV-caches, while injecting rolling summaries into `ctx.system` invalidated `tools` prefix caches on Gemini (`system_instruction -> tools -> contents`).
5. Ephemeral one-shot `SubTask` jobs discarded domain context across follow-up turns.

## Decision Drivers

- Unify Foreground and background agents onto a single `PriorityInbox` + `run_turn` state machine with unambiguous `PreemptStep` (`Urgent`) vs step-boundary queueing (`High / Normal / Low`) vs `AbortTurn` (`Cancel / stop / close / shutdown`).
- Guarantee 1:1 `tool_use` <-> `tool_result` pairing on every agent tape and keep `ClientFrame::Sync` strictly limited to user-visible channel conversation events.
- Eliminate implicit reply guessing and infinite agent-to-agent echo loops via 100% explicit `send` (to humans) and `talk` (between Foreground and `Bot`s, always `EventKind::User`).
- Preserve `tools` and `Zone 0` prefix KV-caching across Anthropic, OpenAI, and Gemini while keeping compaction simple and deterministic.

## Considered Options

- **Option 1**: Three disjoint `EventStream` timelines (`Foreground`, `Bot(BotId)`, `Channel(SourceId)`) + unified `PriorityInbox` & `run_turn` + stateful `Bot`s (`BotStore`) + 100% explicit `send`/`talk` + MCP-aligned `CapabilityGroup` (`Foreground | Bot | Both`) + KV-cache-aligned 4-zone contexts with single-cursor compaction (`StateStore` for Foreground; `BotRecord` + latest-`User` `anchor` for `Bot`).
- **Option 2**: Keep two timelines (`Main` and `Job`) with stateless `JobKind::{Capability, SubTask}`, implicit `reply_source` routing, `max_steps` ceilings, and automatic `JobFinished` completion interrupts.
- **Option 3**: Two-tier `History` vs `ActiveTask` dual-summary compaction inside every `Bot` plus per-Bot custom LLM model overrides.

## Decision Outcome

Chosen option: **Option 1**, superseding [0004](0004-microkernel-v1-baseline.md) and documented in [docs/architecture.md](../architecture.md):

- **Three-timeline isolation (`Timeline::{Foreground, Bot, Channel}`)**: `Timeline::Channel` records only external `ClientFrame::Send` receipts and `SendCapability` replies (`Sync`-clean); `Timeline::Foreground` and `Timeline::Bot` record strictly paired internal reasoning and tool steps.
- **Unified `PriorityInbox` & `run_turn` (`kernel::runtime`)**: Shared identically by Foreground and `Bot`s without `max_steps` cliffs (guarded by sliding `Heartbeat` idle timeouts and two-stage `StuckDetector`).
- **100% explicit `send` & `talk` + orthogonal `StreamFrame`**: Foreground speaks to humans exclusively via `send`; Foreground and `Bot`s speak to each other in `0ms` via `talk` (`EventKind::User`, `max_bot_hops` cap, zero `final_response` auto-echo; only unhandled `Failed` crashes emit a `[from: kernel]` alert).
- **MCP-aligned `CapabilityGroup` & 4-zone compaction**: External capabilities group under `<group>__<tool>` (`Foreground | Bot | Both`), exposing concise `claim`s in Foreground `Zone 0B` and full `instructions` + schemas in `Bot` `Zone B0C`. `Zone 0` stays strictly static in `ctx.system`; `Zone 1` sits at `ctx.items` head, with `Bot` compaction deterministically re-inserting `BotRecord.anchor` whenever `anchor.event_id <= compacted_through_id`.

## Pros and Cons of the Options

### Option 1: Three timelines + unified `run_turn` + stateful `Bot`s + single-cursor/anchor compaction

- Good, because `Timeline::Foreground` and `Timeline::Bot` never interleave external or `send` events mid-step, and `ClientFrame::Sync` never leaks internal thoughts.
- Good, because Foreground and `Bot`s share one battle-tested `PriorityInbox` + `run_turn` loop and preserve prefix KV-caches across all major LLM vendors.
- Good, because `Bot` single-summary compaction anchored by the latest `User` message avoids dual-summary complexity while keeping active goals unlost across long tool chains.
- Bad, because crash-durable channel ingestion requires tracking lightweight `PendingChannelInput` markers in `StateStore` until Foreground drains them onto `Timeline::Foreground`.

### Option 2: Two timelines + stateless `Job`/`SubTask` + implicit `reply_source` + auto-echo

- Good, because one-off background calls require no persistent `BotStore`.
- Bad, because `send` interleaved on `Timeline::Main` breaks tool-call pairing, auto-echoing `final_response` creates peer ping-pong loops, and `max_steps` prematurely kills productive long-horizon runs.

### Option 3: Dual-layer `Bot` compaction + per-Bot model selection

- Good, because long multi-topic `Bot` histories could separate background archive from active task summaries.
- Bad, because `Bot`s execute focused specialist assignments where anchoring the latest `User` message achieves the same reliability with half the state and prompt complexity.

## Links

- Supersedes [0004 — O-Machine v1.0 microkernel baseline](0004-microkernel-v1-baseline.md)
- Model Context Protocol Specification (`2025-11-25`, `InitializeResult.instructions` & `tools/list`): https://modelcontextprotocol.io/specification/2025-11-25
- Anthropic Prompt Caching & Tool-Use Ordering: https://docs.anthropic.com/en/docs/build-with-claude/prompt-caching
- Repository architecture map: [docs/architecture.md](../architecture.md)
