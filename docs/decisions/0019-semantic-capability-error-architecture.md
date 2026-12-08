# 0019 — Unified semantic capability error architecture

## Status

Accepted
Class: architecture

## Context and Problem Statement

Before this decision, tool-call failures across O-Machine degraded into opaque or lossy error strings along four independent seams:

1. **Silent argument fallback in `crates/oracle`**: Malformed JSON or non-object tool arguments were wrapped into `json!({ "_raw": raw })` and forwarded silently, causing tools with optional parameters to ignore the parse failure and execute with defaults, while tools with required fields reported misleading `"missing field ..."` messages instead of syntax diagnostics.
2. **No centralized schema enforcement in `crates/kernel`**: Each built-in capability and out-of-process extension had to hand-validate arguments or emit raw `serde_json` deserialization errors (`unknown field`, missing type hints, no typo suggestions, no union variant summaries). Invalid remote calls still crossed `BeforeCapability` hooks, acquired `Resource` leases, and paid WebSocket round-trip latency before failing.
3. **Opaque routing, policy, and lifecycle errors**: Unknown capability names, `AgentExposure` tier crossings, `BotPolicy` denials, `BeforeCapability` hook denials vs `FailClosed` hook crashes, timeouts, disconnects (leaking internal wire `cap_*` IDs), and detaches emitted terse or unguided strings without visibility-safe suggestions or remediation hints.
4. **Lossy remote error flattening**: `Capability::invoke` and `ExtensionHandler::invoke_capability` returned `Result<Vec<Part>, _>`, forcing `RemoteCapability` (`crates/kernel/src/gateway/extension/capability.rs`) to flatten remote `is_error: true` responses into `Err(KernelError::CapabilityFailed(text))` — dropping non-text `Part::Blob` / `Part::Data` diagnostic payloads, erasing structured `ExtensionHandlerError.code` values, and double-wrapping remote messages in `"capability failed: ..."`. Similarly, `extensions/mcp` flattened MCP `isError: true` multimodal/structured tool outputs via `render_error_text`.

Because O-Machine is designed as an extensible microkernel hosting first-party extensions, third-party out-of-process extensions, and arbitrary MCP servers, every existing and future `Capability` must automatically inherit self-correcting, visibility-safe, multimodal-preserving error diagnostics from a single kernel choke point without per-tool validation boilerplate.

## Decision Drivers

- **Shortest, cleanest execution path**: Enforce syntax, routing, policy, and JSON Schema checks once inside `kernel::capability::execute_batch` before hooks, resource leases, or network calls.
- **Automatic leverage for future extensions and MCP servers**: Adding a new `Capability`, out-of-process `Extension`, or MCP tool with a standard `params_schema` must inherit rich error feedback with zero extra code.
- **Strict security and visibility boundaries**: Fuzzy `"Did you mean ...?"` suggestions must consider only capabilities mounted and permitted for the active `Caller` and `BotPolicy`, preventing capability-discovery leaks across tiers or policy scopes.
- **Lossless multimodal and structured error propagation**: Error tool responses carrying screenshots (`Part::Blob`) or structured diagnostics (`Part::Data`) must traverse `ExtensionHandler` -> `ExtensionPlane` -> `RemoteCapability` -> `AfterCapability` -> `EventKind::CapabilityResult` untouched, matching MCP 2025-11-25 `isError: true` semantics.
- **Infrastructure-free microkernel**: Schema compilation and validation inside `crates/kernel` must remain 100% pure offline Rust with zero HTTP, TLS, or filesystem dependencies.
- **Single-track pre-1.0 evolution**: Delete legacy sentinels (`{"_raw": raw}`), lossy error wrappers (`KernelError::CapabilityFailed`), and ad-hoc text flatteners (`render_error_text`) atomically without dual-track shims.

## Considered Options

1. **Unified single-choke-point semantic error architecture (`args_parse_error` + precompiled offline `jsonschema` in `crates/kernel` + lossless `CapabilityOutput`)**
2. **Per-extension `#[serde(deny_unknown_fields)]` and custom error formatters in each crate/extension**
3. **Hand-rolled partial JSON Schema subset validator inside `crates/kernel`**
4. **Keep `{"_raw": raw}` sentinel and sniff `"_raw"` downstream in `crates/kernel`**

## Decision Outcome

Chosen option: **Option 1 — Unified single-choke-point semantic error architecture**.

1. **Honest tool-argument parsing (`crates/proto`, `crates/oracle`)**:
   - Added `args_parse_error: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`) and `CapabilityCall::new(...)` to `proto::capability::CapabilityCall`.
   - Replaced the `{"_raw": raw}` fallback across all four `crates/oracle` wire drivers (`OpenAiChat`, `OpenAiResponses`, `Anthropic`, `Gemini`) with shared `parse_tool_args` / `normalize_tool_args` helpers. Malformed JSON or non-object values set `args = json!({})` and populate a bounded `args_parse_error`, keeping provider history replay valid (never triggering HTTP 400 on Anthropic or Gemini).
2. **Single precompiled validation & diagnostic choke point (`crates/kernel/src/capability/validate.rs`)**:
   - Added `jsonschema = { version = "0.65", default-features = false }` (pure offline Rust, zero HTTP/TLS/I/O) to `crates/kernel` and precompiled each capability's `params_schema` once into `CompiledSchema` at registration time (`register_kernel_builtins`, `register_group`, `replace_remote_groups`), degrading gracefully with a warning if a third-party remote provider supplies an invalid schema.
   - Ordered `execute_batch` as a strict linear pipeline:
     `resolve_for_caller` -> `args_parse_error` -> `CompiledSchema::validate` -> `BeforeCapability` hooks -> `Resource` leases -> `Capability::invoke` -> `AfterCapability` hooks -> `offload_oversized_parts`.
   - Unified all diagnostics through `proto::capability::format_capability_error(code, message) -> String` (idempotent `[<code>] <message>` with stutter-stripping). Added visibility-safe Damerau-Levenshtein + post-`__` suffix-priority suggestions (`suggest_similar_names`), tier/`BotPolicy` remediation hints, multi-error schema formatting (capped at 8 errors, 80-char value previews, `null`-on-optional hints, unknown-property typo suggestions + allowed field lists, generic compact `oneOf`/`anyOf` variant summaries), and distinct `BeforeCapabilityOutcome::{Denied, Failed}` formatting.
   - Enabled `"additionalProperties": false` across all 9 kernel built-ins and first-party extension schemas (`workspace`, `browser`, `memory`) so unknown/misspelled fields are caught immediately at the kernel boundary.
3. **Lossless `CapabilityOutput` pass-through (`crates/proto`, `crates/kernel`, `crates/sdk`, `extensions/*`)**:
   - Added `proto::CapabilityOutput { pub parts: Vec<Part>, pub is_error: bool }` in `crates/proto/src/event.rs` (re-exported at `proto::CapabilityOutput`, `kernel::capability::CapabilityOutput`, and `sdk::CapabilityOutput`, preserving `proto`'s acyclic module DAG).
   - Symmetrically updated `kernel::capability::Capability::invoke` and `sdk::ExtensionHandler::invoke_capability` to return `Result<CapabilityOutput, _>` (matching `Hook::call -> Result<HookOutput>`).
   - Deleted `KernelError::CapabilityFailed`, removed remote error flattening in `crates/kernel/src/gateway/extension/capability.rs`, deleted `render_error_text` in `extensions/mcp/src/bridge.rs`, and added `ExtensionHandlerError::{unavailable, timeout}` while changing `ExtensionHandlerError::internal` from `"control_failed"` to `"internal_error"` (keeping `"control_failed"` for Control Plane panics).

## Pros and Cons of the Options

### Option 1: Unified single-choke-point semantic error architecture

- Good, because every built-in, first-party extension, third-party out-of-process extension, and MCP server gets consistent syntax, routing, policy, and schema diagnostics automatically with zero per-tool boilerplate.
- Good, because invalid calls short-circuit in microseconds before `BeforeCapability` hooks, exclusive `Resource` leases, or WebSocket/MCP network round-trips.
- Good, because multimodal error attachments (`Part::Blob` screenshots, `Part::Data` diagnostics) and structured error codes propagate losslessly end-to-end.
- Neutral, because `crates/kernel` adds `jsonschema` (`default-features = false`, pure Rust offline crates) to its dependency tree; verified via `cargo tree -p kernel` to introduce zero HTTP/TLS/I/O crates.

### Option 2: Per-extension `#[serde(deny_unknown_fields)]` and custom formatters

- Bad, because every extension author and external MCP server would have to re-implement validation, typo suggestions, and formatting independently.
- Bad, because invalid remote calls still cross hooks, lock acquisition, and WebSocket hops before failing, and raw `serde` errors lack multi-error reporting, enum lists, and `oneOf` summaries.

### Option 3: Hand-rolled partial JSON Schema validator in `crates/kernel`

- Bad, because real capability and MCP schemas use nested objects, `oneOf`/`anyOf`, arrays, numeric/length constraints, and `$ref` definitions that a hand-rolled subset would either silently skip or mis-validate.

### Option 4: Keep `{"_raw": raw}` sentinel and sniff `"_raw"` downstream

- Bad, because sniffing `"_raw"` collides with any legitimate capability argument named `_raw` and pollutes `EventStore` history with fabricated object fields that diverge from the model's actual output.

## Links

- Contract specification: [Spec 0020 — Unified semantic capability error architecture](../specs/0020-semantic-capability-error-architecture.md)
- Related decisions: [0004](0004-microkernel-v1-baseline.md), [0007](0007-mcp-adapter-and-control-namespaces.md), [0008](0008-extension-plane-and-hot-plug-architecture.md), [0013](0013-inference-error-taxonomy-and-recovery-architecture.md), [0014](0014-multimodal-media-pipeline-and-context-lifecycle.md)
- Model Context Protocol (MCP) 2025-11-25 Tool Error Handling (`isError: true` preserving multimodal/structured content for LLM self-correction): https://modelcontextprotocol.io/specification/2025-11-25/server/tools#error-handling
- Anthropic Tool Use (`tool_result` with `is_error: true` and structured feedback): https://docs.anthropic.com/en/docs/agents-and-tools/tool-use/implement-tool-use#handling-tool-errors
- OpenAI Agents SDK (`default_tool_error_function` feeding validation/execution errors back into the agent loop): https://openai.github.io/openai-agents-python/tools/
- `jsonschema` Rust crate (pure offline Draft 4/6/7/2019-09/2020-12 JSON Schema validator): https://docs.rs/jsonschema/0.65.0/jsonschema/
