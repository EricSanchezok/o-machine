# Agent-Native Tool Surface, Per-Entry Exposure Narrowing, and Hybrid Output Projections

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine shares one microkernel capability registry and extension substrate across three distinct consumers: the Foreground coordinator LLM, isolated specialist Bot LLMs, and external Control Plane clients (CLIs, GUIs, and sibling extensions). Beyond link-time capability symbol resolution and surface-driven prompt assembly ([0022](0022-dynamic-capability-linking-and-surface-driven-prompts.md)), three structural design tensions govern the model-facing surface:

1. **Coarse group-level exposure vs cohesive group naming**: Applying `CapabilityGroup.exposure` uniformly to every tool in a group creates a dilemma whenever a cohesive shared group (such as `extensions/memory`'s `memory` group) contains a tool restricted to `Foreground` (`forget`): either expose an uncallable dead tool to Bots (relying on runtime rejection and apology prose) or fragment the group into separate prefixes that break uniform routing and anti-echo matching.
2. **Control Plane DTO serialization vs LLM token density and readability**: Serializing full Control Plane Rust DTOs verbatim as JSON tool results dumps oversized or internal fields (`prompt` up to 16 KiB, `compacted_summary`, `total_usage`, raw `policy` ASTs, `owner_scope`, `pending_coalesce`) and double-escapes multi-line text payloads (command output, skill Markdown files, ARIA accessibility trees, recall lists, transcripts) inside JSON strings.
3. **Machine-native epoch milliseconds vs model-native calendar time**: Emitting raw 13-digit Unix epoch milliseconds (`now_ms`, `updated_at_ms`) or requiring models to compute `since_ms` / `until_ms` integers forces brittle calendar arithmetic, while omitting a UTC wall-clock anchor from Bot contexts leaves Bots time-blind when no external scheduler is mounted.

## Decision Drivers

- Keep the LLM tool surface strictly actionable: never expose uncallable tools, disabled schema variants, internal jargon, or dead-loop recovery hints.
- Preserve cohesive `CapabilityGroup` boundaries (`<source>_<group>__<tool>`) and 100% lossless Control Plane DTOs for CLIs, GUIs, and cross-extension RPCs.
- Maximize LLM token efficiency and comprehension for both long textual payloads and short state-mutation receipts without inventing a new wire frame or breaking `Part::Text` / `Part::Blob` contracts.
- Keep `Zone 0` / `Zone B0` (`Context.system`) byte-identical across turns to preserve prefix KV-caching across Anthropic, OpenAI, and Gemini.
- Follow O-Machine's single-track pre-1.0 rule: avoid dual-track `since_ms` + `since` parameter bloat and centralize shared UTC calendar parsing once in `crates/proto`.

## Considered Options

1. **Per-entry `CapabilitySpec.exposure` narrowing + hybrid Agent output projections + single-track ISO/RFC 3339 tool time via `proto::time` (Chosen)**:
   - Add optional `CapabilitySpec.exposure: Option<AgentExposure>` intersected with `CapabilityGroup.exposure` inside `CapabilityRegistry` (`AgentExposure::intersect`), rejecting empty intersections at registration.
   - Decouple Agent tool outputs from Control Plane DTOs with a hybrid contract: compact metadata header + raw unescaped text body for long textual payloads (`read_skill`, `read_blob`, `exec`, `proc(id)`, `snapshot` with `content`, `recall`, `drill_down`) and minimal flat JSON receipts for short mutations/summaries (`send`, `spawn`, `patch_bot`, `query_bots`, `remember`, `forget`, `jobs__*`, `wake__*`), while keeping all Control Plane RPCs lossless.
   - Switch LLM tool time parameters and `<runtime_snapshot>` anchors single-track to UTC ISO-8601 date (`YYYY-MM-DD`) / RFC 3339 strings powered by `crates/proto/src/time.rs` (`format_utc_rfc3339_with_weekday`, `parse_utc_date_or_rfc3339_ms`), providing a minimal `<runtime_snapshot>` with `now_utc` to Bots as well as Foreground.
2. **Split every mixed-exposure group into separate `Foreground` and `Bot` groups**: Keep `CapabilityGroup.exposure` group-only and split `extensions/memory` into `memory` (`Both`) and `memory_admin` (`Foreground`).
3. **Uniform JSON-only tool outputs with stripped DTO structs**: Keep every tool output valid JSON (escaping newlines and quotes in stdout, Markdown, and ARIA trees) and define parallel trimmed JSON structs for every tool.
4. **Dual-track epoch-ms and ISO date parameters**: Retain `since_ms` / `until_ms` alongside new `since` / `until` parameters on LLM tool schemas for backward compatibility.

## Decision Outcome

Chosen option: **Option 1 — Per-entry `CapabilitySpec.exposure` narrowing + hybrid Agent output projections + single-track ISO/RFC 3339 tool time via `proto::time`**.

- **Per-entry Stage-1 exposure narrowing**: `proto::capability::AgentExposure::intersect` and `CapabilitySpec.exposure: Option<AgentExposure>` allow any tool inside a `Both` group to narrow to `Foreground` or `Bot` at registration time (`CapabilityRegistry::resolve_entry_exposure`), hiding `ext_memory_memory__forget` from Bot schemas and `GroupInstructions` without splitting the `memory` group while keeping runtime `ctx.actor()` enforcement as defense-in-depth.
- **Dynamic schema pruning & complete affordance**: Extensions omit uncallable variants from JSON Schemas before registration (such as `extensions/browser`'s `inspect` omitting `"eval"` and `"expr"` when `allow_eval == false`), fill descriptions for every parameter, and synthesize representative tool-name claims (`<= 512 B`) for zero-config MCP servers while keeping unknown MCP variants behind semantic placeholders (logging raw Rust Debug output strictly via `tracing::debug!`).
- **Hybrid Agent output projections**: Long textual tool payloads emit compact metadata headers plus raw unescaped bodies (`[skill ...]` / `[blob ...]` in `kernel`, `state=... --- output ---` in `workspace`, header + `<untrusted_web_content>` in `browser`, compact Markdown bullets and readable transcript lines in `memory`), while mutation and listing tools (`send`, `spawn`, `patch_bot`, `query_bots`, `remember`, `forget`, `jobs__list`, `jobs__update`, `wake__list`) return minimal flat summaries free of internal or oversized DTO fields. All Control Plane RPCs remain untouched.
- **Single-track ISO/RFC 3339 time & unified XML envelopes**: `crates/proto/src/time.rs` owns `is_valid_civil_date`, `format_utc_rfc3339_with_weekday`, and `parse_utc_date_or_rfc3339_ms`. Foreground and Bot contexts both inject `<runtime_snapshot>` with weekday-annotated `now_utc` (zero raw `now_ms`), `StaticSlot`s render as `<static_slot id="..." source="operator|extension">` with a conditional authority-hierarchy rule when present, stuck warnings render inside `<system_reminder>`, `bot_status_note_system.md` specifies UTF-8 byte / CJK limits, `crates/oracle` emits non-looping unsupported-media placeholders, and `extensions/memory`'s LLM tools accept ISO/RFC 3339 `since`/`until`/`valid_from`.
- **Resident governance guardrail**: The seven design laws are codified once in [`.agents/skills/agent-native-surface/SKILL.md`](../../.agents/skills/agent-native-surface/SKILL.md) and enforced on every model-facing diff by `repo-review` blocking requirement #9.

## Pros and Cons of the Options

### Option 1: Per-entry exposure narrowing + hybrid output projections + single-track ISO/RFC 3339 time (Chosen)

- Good, because cohesive capability groups keep one prefix and one instruction block while guaranteeing zero dead tools in Stage-1 schemas.
- Good, because raw unescaped tool bodies cut JSON escape-token inflation on terminal logs, ARIA trees, Markdown skills, and transcripts while minimal JSON receipts keep structured follow-up calls deterministic.
- Good, because Control Plane RPCs remain 100% lossless and independent of LLM prompt optimization.
- Good, because models handle weekday-annotated RFC 3339 strings and `YYYY-MM-DD` filters natively without epoch-millisecond arithmetic bugs.
- Bad, because model-facing tool tests assert on compact text/receipt formats rather than deserializing full Control Plane DTOs directly (acceptable and desirable because it tests the actual LLM contract).

### Option 2: Split every mixed-exposure group into separate groups

- Good, because `CapabilitySpec` requires no `exposure` field.
- Bad, because splitting `memory` into `memory` + `memory_admin` fragments tool prefixes, forces extra group registrations and anti-echo rules, and repeats the workaround for every future mixed-exposure extension.

### Option 3: Uniform JSON-only tool outputs with stripped DTO structs

- Good, because every tool output is machine-parseable JSON.
- Bad, because JSON string encoding double-escapes quotes, backslashes, and newlines across large stdout logs, ARIA trees, and Markdown files, hurting both LLM readability and token efficiency with zero benefit to a model that reads text natively.

### Option 4: Dual-track epoch-ms and ISO date parameters

- Good, because callers passing legacy `since_ms` keep working without updating.
- Bad, because it violates O-Machine's single-track pre-1.0 evolution rule, bloats every schema with redundant parameters, and invites ambiguous conflict rules when both fields are supplied.

## Links

- Resident skill & checklist: [agent-native-surface](../../.agents/skills/agent-native-surface/SKILL.md)
- Related decisions: [0014](0014-multimodal-media-pipeline-and-context-lifecycle.md), [0019](0019-semantic-capability-error-architecture.md), [0021](0021-core-primitives-labels-ext-directory-and-reasoning.md), [0022](0022-dynamic-capability-linking-and-surface-driven-prompts.md)
- Synchronized specifications: [0001](../specs/0001-proto-contracts.md), [0002](../specs/0002-kernel-core.md), [0004](../specs/0004-oracle-providers.md), [0009](../specs/0009-mcp-adapter.md), [0010](../specs/0010-workspace-extension.md), [0016](../specs/0016-memory-extension.md), [0017](../specs/0017-browser-extension.md), [0021](../specs/0021-scheduler-extension.md), [0022](../specs/0022-core-primitives-labels-ext-directory-and-reasoning.md), [0023](../specs/0023-dynamic-capability-linking-and-surface-driven-prompts.md)
- External agent-architecture reference: Anthropic, "Building effective agents" — https://www.anthropic.com/research/building-effective-agents
- External context-engineering reference: Anthropic, "Effective context engineering for AI agents" — https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents
- External tool-design reference: Anthropic, "Writing effective tools for agents" — https://www.anthropic.com/engineering/writing-tools-for-agents
