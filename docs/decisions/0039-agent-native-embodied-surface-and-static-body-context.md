# 0039 — Agent-Native Embodied Surface and Static Body Context Projection

## Status

Accepted
Class: architecture

## Context and Problem Statement

While `om-ext-embodied` already separates operator-owned Cerebellum routing from Bot-facing tools ([ADR 0037](0037-first-class-decision-protocols-and-operator-owned-cerebellum.md)), real multi-hour embodied sessions exposed four Agent-Native usability defects on the Bot surface:

1. `attach` required explicit `body_id` even when only one Body was online and leaked internal Bot label key `'ext:embodied:body'` in errors.
2. `list_bodies` exposed internal `supported_action_modes` while neither `list_bodies`, `attach`, nor dynamic capability instructions surfaced declared `media_streams` IDs for `observe(include_media=true, stream_ids=[...])`.
3. `compact_directive_params_schema` stripped nested object keys (`until.*`) and array item enums (`allowed[]`) whenever a Body schema exceeded `2 KiB`, and the `attach` receipt could be compacted away during long sessions, causing repeated `set_directive` schema errors.
4. `BodyToolResult` capped individual tool parts at `8 KiB` and wrapped consecutive `Text` and `Json` parts in separate `<untrusted_body_telemetry>` envelopes, truncating rich spatial views (such as 2D ASCII terrain/building slices) and wasting tokens.

## Decision Drivers

- Compliance with all seven laws of the repository's Agent-Native surface standard ([ADR 0019](0019-semantic-capability-error-architecture.md), [ADR 0022](0022-dynamic-capability-linking-and-surface-driven-prompts.md), [ADR 0023](0023-agent-native-tool-surface-and-output-projections.md)).
- Zero KV-cache thrash: per-Body static capabilities and settings must stay deterministic in static capability metadata rather than mutating per-turn prompts.
- Strict domain neutrality inside `om-ext-embodied` (all projections derived strictly from `BodyHandshake`).
- Zero loss of capability or security isolation (`<untrusted_body_telemetry>` boundaries preserved intact).

## Considered Options

1. **Inject `directive_params_schema` and `media_streams` into `BeforeInfer` on every turn**
2. **Project compact `media_streams` and `directive_params` into the dynamic Body `CapabilityGroup.instructions`, raise attach schema compaction limits while preserving nested structure, auto-resolve sole online Body on `attach({})`, and coalesce `BodyToolResult` text/JSON parts under a `16 KiB` ceiling** (Chosen)
3. **Create a separate Body-specific `set_directive` clone tool on every dynamic Body group**

## Decision Outcome

Chosen option: **Option 2**.

- `attach({})` automatically selects the sole online available Body when `body_id` is omitted, without mentioning internal label keys.
- `build_dynamic_body_group()` projects declared `media_streams` and a concise bounded summary of `directive_params_schema` keys/types into the dynamic Body group's static `instructions`, referencing `observe` and `set_directive` via `encode_remote_capability_name`. Because `instructions` live in static capability metadata, they remain KV-cache-friendly and survive long-session context compaction.
- `attach` returns declared `media_streams` and preserves nested schema structure up to `6 KiB` inline (`8 KiB` recursively compacted).
- `set_directive` validation errors report the exact failing path and valid top-level keys.
- `BodyToolResult` raises `MAX_TOOL_PART_OUTPUT_BYTES` to `16 KiB` and merges adjacent `Text`/`Json` parts into a single `<untrusted_body_telemetry>` envelope while keeping `BodyToolPart::Media` as native `/v1/blobs` parts.

## Pros and Cons of the Options

### Option 1: Per-turn `BeforeInfer` injection

- Good: Always recent in context.
- Bad: Consumes the strict `2 KiB` `BeforeInfer` budget on static metadata that never changes within a connection.

### Option 2: Static dynamic-group projection + structured `attach` + sole-body auto-attach

- Good: Zero `BeforeInfer` bloat, zero KV-cache churn, survives compaction, keeps a single universal `set_directive` contract across all Bodies, and drops first-call boilerplate for single-Body setups.
- Bad: Dynamic group `instructions` grow by up to `1.5 KiB` per connected Body with large schemas (explicitly bounded).

### Option 3: Duplicate `set_directive` per Body group

- Good: Inline per-Body JSON Schema directly on the tool.
- Bad: Breaks single-track universal `embodied@1.0` contract, duplicates lease/dialogue-watermark/preemption semantics across dynamic tools, and complicates multi-Body skill portability.

## Links

- Spec: [0037-agent-native-embodied-tool-surface.md](../specs/0037-agent-native-embodied-tool-surface.md)
- Related: [ADR 0022](0022-dynamic-capability-linking-and-surface-driven-prompts.md), [ADR 0023](0023-agent-native-tool-surface-and-output-projections.md), [ADR 0037](0037-first-class-decision-protocols-and-operator-owned-cerebellum.md)
