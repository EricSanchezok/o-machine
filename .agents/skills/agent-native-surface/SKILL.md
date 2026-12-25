---
name: agent-native-surface
description: Use whenever authoring, modifying, or reviewing LLM system prompts, context injections, capability claims or instructions, tool descriptions, JSON parameter schemas, tool return payloads, or model-facing errors in O-Machine
---

# Designing and reviewing Agent-Native model-facing surfaces

Every string that enters an LLM context window — system protocols, `StaticSlot`s, `BeforeInfer` injections, `CapabilityGroup` claims and instructions, tool descriptions, JSON Schema parameter descriptions, tool outputs, and tool errors — is part of the agent's user interface. Apply these seven laws before authoring or merging any model-facing change.

## Sources of truth

- [ADR 0019](../../../docs/decisions/0019-semantic-capability-error-architecture.md): semantic capability error diagnostics and schema validation.
- [ADR 0022](../../../docs/decisions/0022-dynamic-capability-linking-and-surface-driven-prompts.md): link-time capability symbol resolution and `TurnSurface`-driven prompt assembly.
- [ADR 0023](../../../docs/decisions/0023-agent-native-tool-surface-and-output-projections.md): per-entry capability exposure narrowing, hybrid tool output projections, and ISO/RFC 3339 time inputs.
- [ADR 0030](../../../docs/decisions/0030-concurrent-foreground-trajectory-execution.md): algebraic `CapabilityEffect` (`ReadOnly` / `Deferrable` / `Immediate` fail-closed default) and scoped `{field}` resource footprints for concurrent Foreground trajectories.
- [proto::capability](../../../crates/proto/src/capability.rs) & [proto::time](../../../crates/proto/src/time.rs): single-source linking, exposure, and UTC time helpers.
- [repo-review](../repo-review/SKILL.md): blocking review gate #9 enforces this skill on every model-facing diff.

## The seven Agent-Native surface laws

### 1. Expose only an actionable mental model — zero internal jargon

Tell the agent what it can observe, decide, and do; never leak implementation internals, runtime architecture labels, or operator-only instructions into model-visible text.

- Forbid architecture zone names (`Zone 0`, `Zone 0B`, `Zone B0`, `Zone 3A`), Rust type/variant paths (`Timeline::*`, `Part::Blob`, `EventStore`), Rust debug formatting (`{:?}`), OS/crate internals (`cap-std`, `oom_score_adj=+1000`), HTTP status codes (`409`), internal config keys (`supported_mimes`), and unexplained abbreviations (`OMS`).
- Never instruct a model to edit host config files, CLI flags, or environment variables it cannot control; keep operator remediation in CLI output and logs (`tracing::debug!`).
- When stating size limits for multilingual outputs (such as `status_note`), account for UTF-8 bytes and CJK characters explicitly rather than English-only character counts.

### 2. Zero dead tools and unrepresentable illegal states

Never show the model a tool, enum variant, or parameter that will always fail for its current actor tier or active configuration.

- Narrow individual tools inside a shared `CapabilityGroup` via `CapabilitySpec.exposure: Some(AgentExposure::Foreground | Bot)` (intersected at registration with the group's `AgentExposure`) instead of exposing a tool to an unauthorized tier and apologizing in shared prose or failing only at runtime.
- Dynamically omit disabled enum values and their dependent properties from `params_schema` when constructing capability specs (for example omitting `"eval"` and `"expr"` when `allow_eval == false`).
- Keep runtime `ctx.actor()` / policy checks as defense-in-depth behind Stage-1 schema pruning, never as the sole UX boundary.
- Avoid gratuitous `oneOf` / polymorphic parameter traps when a single flat string or clear schema suffices.

### 3. Use link-time symbolic references exclusively

Never hardcode wire-encoded or bare capability names in prompts, group claims, group instructions, tool descriptions, or schema descriptions.

- Inside declarative capability metadata and JSON Schema `"description"` strings, reference tools strictly via `{{group}}`, `{{tool:<raw>}}`, and `{{builtin:<name>}}` (resolved once at registration by `CapabilityRegistry` via `link_capability_template` / `link_schema_descriptions`).
- Inside kernel Rust prompt composers, reference built-ins via `KERNEL_CAPABILITY_*` constants and `OMACHINE_SKILLS_DIR`, gating every guidance clause on `TurnSurface::has_capability(...)` so denied tools are never advertised.
- Inside dynamic runtime hooks and messages (such as `BeforeInfer` hooks or wakeup payloads), derive wire tool names from the runtime `SourceId` via `encode_remote_capability_name` and never hardcode sibling extension tool names, phantom signals, or unmounted slots.
- Ensure every delegatable group publishes an informative `claim` within `MAX_CLAIM_BYTES` (`512 B`); zero-config adapters (like MCP) synthesize representative tool names when upstream omits a description.

### 4. Separate Control Plane DTOs from Agent Tool Outputs

Rich structured storage/RPC records (`JobRecord`, `BotRecord`, `ExecResponse`, `SnapshotResponse`, `MemoryRecord`) belong on Control Plane RPCs for GUIs and CLIs, not dumped verbatim into the LLM context window.

- **Long text, logs, trees, files, lists of search hits, and transcripts**: emit a compact key-value or bracketed metadata header followed by the **raw unescaped body** (e.g., `state=exited exit_code=0 ...\n--- output ---\n<raw>`, `[skill name=... path=...]\n<raw>`, `[blob id=... mime=... bytes=start..end/total eof=... next_offset=...]`, compact Markdown search bullets, or raw `<untrusted_web_content>` after a header) to eliminate JSON double-escaping overhead (`\n`, `\"`, `\\`) and maximize token density.
- **Short mutation receipts and structured tables**: emit minimal flat JSON containing only fields the agent needs for follow-up decisions (e.g., `status`, IDs, `updated_fields`, `applies_on`, concise summaries) — never echo 16 KiB `prompt`s, `compacted_summary`, raw `policy` ASTs, `total_usage`, or internal scheduler/lock columns.
- **Keep Control Plane RPCs untouched**: Control Plane endpoints continue returning full typed DTOs for clients, CLIs, and cross-extension callers.

### 5. Use human- and model-native time and complete high-affordance schemas

Design parameters so the model gets the call right on the first attempt without mental arithmetic or guesswork.

- Accept and return human-readable UTC/ISO-8601/RFC 3339 strings via `proto::time` (`format_utc_rfc3339`, `format_utc_rfc3339_with_weekday`, `parse_utc_date_or_rfc3339_ms`) — never ask the LLM to compute 13-digit Unix epoch milliseconds or interpret raw `now_ms`.
- Every schema parameter (including nested object properties inside `items`) MUST carry a concise `description`.
- Tool descriptions MUST clarify **when to use**, **when not to use**, **async/blocking semantics**, **mutating vs read-only effects**, **irreversibility** (e.g., permanent `close`), and **selector/ID constraints** (e.g., CSS `selector` vs ARIA `ref`, exact target string format), and `CapabilitySpec.effect` MUST truthfully declare `ReadOnly`, `Deferrable` (with valid `{field}` resource patterns), or fail-closed `Immediate`.

### 6. Preserve unified XML envelopes, authority hierarchy, and `Zone 0` KV-cache

Keep static prefixes byte-identical across turns and clearly delineate dynamic runtime injections from trusted instructions and untrusted data.

- Keep `Context.system` (`Zone 0` / `Zone B0`) strictly deterministic and free of timestamps, volatile counters, or per-turn state so prefix KV-caching remains intact across providers.
- Render operator and extension static slots as `<static_slot id="..." source="operator|extension">`; when slots are present, state the authority hierarchy (`core protocol > operator slots > extension background summaries`).
- Wrap every dynamic runtime injection in its canonical semantic XML tag: `<runtime_snapshot>` (carrying `now_utc` with weekday on both Foreground and Bots), `<task_anchor>`, `<recalled_memory scope="...">`, `<browser_tabs>`, `<scheduler_context>`, `<device_locations>`, `<system_reminder>` (stuck/guardrail nudges), and `<untrusted_web_content>`.

### 7. Emit actionable, non-looping error and truncation guidance

Every error, degradation placeholder, or truncation notice must give the agent a concrete, valid next move — and never trap it in a retry loop.

- Use `format_capability_error(code, message)` (`[<code>] <message>`) so errors stay concise, structured, and stutter-free.
- On truncation or pagination, always supply exact continuation arguments (`next_offset`, `eof`, `spool_path`, or `pull_blob` for binary blobs).
- Never suggest a follow-up call that will reproduce the same failure (for example, never tell the model to call `read_blob` on an unsupported media MIME that the provider still cannot decode inline).

## Anti-pattern quick reference

| Anti-pattern | Replacement |
|---|---|
| Dumping `serde_json::to_string(&FullControlDto)` as a tool result | Project a compact summary receipt or header + raw unescaped body |
| Returning `format!("{other:?}")` or Rust enum/type names to the model | Log details with `tracing::debug!` and return a clean semantic phrase |
| Asking the model for `since_ms: 1735689600000` | Accept `"YYYY-MM-DD"` or RFC 3339 parsed via `proto::time::parse_utc_date_or_rfc3339_ms` |
| Exposing a Foreground-only tool to Bots and apologizing in `instructions` | Set `CapabilitySpec.exposure = Some(AgentExposure::Foreground)` |
| Keeping `"eval"` in `enum` when `allow_eval == false` | Omit `"eval"` and `"expr"` dynamically when constructing the schema |
| Hardcoding `memory__recall` or `ext_scheduler_jobs__list` in prose | Write `{{tool:recall}}` or derive via `encode_remote_capability_name` |
| Wrapping multi-line stdout, Markdown, or ARIA trees inside JSON strings | Emit compact metadata header lines + raw unescaped content body |
| Including `now_ms`, `Zone 0B`, `cap-std`, `409`, or `supported_mimes` in prompts | Emit `now_utc` (with weekday) and plain actionable behavioral facts |

## Pre-commit checklist

Before finalizing any change touching prompts, hooks, capability specs, or tool outputs:

1. Scan changed model-facing strings for internal jargon (`Zone`, `Timeline::`, `EventStore`, `Part::Blob`, `cap-std`, `oom_score_adj`, HTTP status codes, `{:?}`, `OMS`, operator config keys).
2. Confirm every tool, enum variant, and field exposed in `params_schema` is genuinely callable by the receiving actor tier under the active config, every parameter has a clear `description`, and `CapabilitySpec.effect` truthfully declares `ReadOnly`, `Deferrable` (passing `validate_patterns()`), or fail-closed `Immediate`.
3. Confirm all tool references use `{{group}}`/`{{tool:<raw>}}`/`{{builtin:<name>}}`, `KERNEL_CAPABILITY_*`, or `encode_remote_capability_name` with zero unresolved tokens.
4. Confirm long textual tool outputs avoid JSON string escaping and short receipts omit internal/oversized DTO fields while Control Plane RPCs stay lossless.
5. Confirm all model-facing timestamps use ISO/RFC 3339 (no raw epoch milliseconds) and `Context.system` remains 100% static across turns.
6. Confirm error, media-degradation, and truncation hints point strictly to valid, non-looping recovery actions.
