# Unified semantic capability error architecture

Artifact-Version: 1
Status: Implemented

## Intent

Ensure every capability invocation failure across O-Machine — whether targeting a kernel built-in, a first-party extension, a third-party out-of-process extension, or an external MCP server — returns concise, actionable, self-correcting semantic feedback to the active agent (`Foreground` or `Bot`) from a single microkernel choke point, while preserving multimodal and structured error payloads losslessly and enforcing strict caller-visibility isolation.

Non-goals: per-tool custom retry loops, hidden auto-coercion of invalid argument types or `null` values, or introducing HTTP/TLS dependencies into `crates/kernel`.

## Contract

1. **Honest tool-argument parsing (`crates/proto`, `crates/oracle`)**:
   - `proto::capability::CapabilityCall` carries `args: Value` (always a valid JSON object for provider replay safety) alongside `args_parse_error: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`) and constructor `CapabilityCall::new(call_id, name, args)`.
   - All four `crates/oracle` protocol drivers (`OpenAiChat`, `OpenAiResponses`, `Anthropic`, `Gemini`) route raw tool arguments through `parse_tool_args` / `normalize_tool_args`, recording malformed JSON syntax or non-object root values in `args_parse_error` with `args = {}` instead of fabricating `{"_raw": raw}`.
   - `proto::capability::format_capability_error(code, message) -> String` formats `[<code>] <message>` idempotently and strips leading redundant `<code>:` / `conflict (<code>):` stutters.
2. **Lossless `CapabilityOutput` seam (`crates/proto`, `crates/kernel`, `crates/sdk`, `extensions/*`)**:
   - `proto::CapabilityOutput { pub parts: Vec<Part>, pub is_error: bool }` lives in `crates/proto/src/event.rs` (preserving `proto`'s acyclic DAG) and is re-exported at `proto::CapabilityOutput`, `kernel::capability::CapabilityOutput`, and `sdk::CapabilityOutput`.
   - `kernel::capability::Capability::invoke` and `sdk::ExtensionHandler::invoke_capability` symmetrically return `Result<CapabilityOutput, _>`.
   - `KernelError::CapabilityFailed` is removed. Remote `ExtensionClientFrame::CapabilityResult { parts, is_error }` frames pass through `RemoteCapability` into `AfterCapability` hooks and `EventKind::CapabilityResult` with all `Part::{Text, Blob, Data}` elements intact and zero `"capability failed:"` wrapping.
   - `sdk::ExtensionHandlerError` exposes `unavailable` (`"temporarily_unavailable"`), `timeout` (`"timeout"`), and `internal` (`"internal_error"`); `UpcallDispatcher` formats `Err(ExtensionHandlerError)` via `format_capability_error(&err.code, &err.message)` while keeping `"control_failed"` for Control Plane panics.
   - `extensions/mcp` returns `CapabilityOutput::error(parts)` directly for MCP `isError: true` responses (preserving multimodal image/audio/resource blobs and `structured_content`), and maps JSON-RPC `-32602` (`invalid_params`) to `ExtensionHandlerError::invalid_argument`, reconnecting servers to `unavailable`, and timeouts to `timeout`.
3. **Single kernel pre-validation & semantic diagnostic choke point (`crates/kernel/src/capability/validate.rs`)**:
   - Every capability's `params_schema` is compiled once at registration time via offline `jsonschema = { version = "0.65", default-features = false }` (`CompiledSchema`); uncompilable third-party schemas log a warning and skip pre-validation gracefully without failing registration.
   - `execute_batch` evaluates calls in strict linear order:
     1. `CapabilityRegistry::resolve_for_caller`: returns typed `CapabilityRejection` with visibility-safe fuzzy suggestions (`suggest_similar_names` prioritizing omitted `<group>__` prefixes, case-insensitive matches, and Damerau-Levenshtein typos strictly within the caller's mounted & policy-permitted capabilities; never leaking Bot-only or policy-denied tools), plus actionable delegation (`spawn`/`patch_bot`/`talk`) or escalation (`talk(to="foreground")`, do-not-retry) hints for exposure and `BotPolicy` denials.
     2. `args_parse_error`: short-circuits immediately with `[invalid_json_arguments]` before hooks, leases, or execution (including for tools whose parameters are all optional).
     3. `CompiledSchema::validate`: short-circuits with `[invalid_arguments]` before hooks, leases, or remote dispatch, reporting up to 8 distinct issues (missing required fields with type hints, unknown properties with typo suggestions and sorted allowed fields, wrong types with `null`-on-optional hints, enum/const/bounds/pattern violations, and compact generic `oneOf`/`anyOf` variant summaries).
     4. `BeforeCapability` hooks distinguish policy `Denied` (`[denied]`) from `FailClosed` hook failures (`[hook_failed]`).
     5. Lifecycle errors emit semantic guidance for `[capability_timeout]`, `[extension_disconnected]` (omitting internal wire `cap_*` IDs), `[cancelled]`, `[detached]`, and task panics (`[internal_error]`).
   - All 9 kernel built-ins and first-party extension schemas (`workspace`, `browser`, `memory`) declare `"additionalProperties": false` (and `browser` `act` mouse deltas use `"number"` matching `f64`).

## Plan

1. Extend `crates/proto` (`CapabilityCall.args_parse_error`, `format_capability_error`, `CapabilityOutput`) and replace `{"_raw": raw}` across all four `crates/oracle` wire drivers.
2. Add pure-offline `jsonschema` to `crates/kernel`, implement `capability/validate.rs`, wire precompiled validation and semantic formatters into `registry.rs`/`executor.rs`/`hook/runner.rs`, remove `KernelError::CapabilityFailed`, and tighten built-in schemas.
3. Migrate `crates/sdk` and first-party extensions (`workspace`, `browser`, `memory`, `mcp`) to `CapabilityOutput` and strict schemas.
4. Cover all error classes with unit/integration tests plus live DeepSeek + Docker sidecar end-to-end verification.

## Verification

- `node scripts/run-gates.mjs`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo test --doc --workspace --all-features`
- `cargo tree -p kernel` (verify zero HTTP/TLS/I/O crates entered `crates/kernel`)

## Evidence

- Protocol contracts and error formatter: [crates/proto/src/capability.rs](../../crates/proto/src/capability.rs), [crates/proto/src/event.rs](../../crates/proto/src/event.rs), [crates/proto/src/lib.rs](../../crates/proto/src/lib.rs)
- Oracle honest argument parsing across all 4 drivers: [crates/oracle/src/protocol/mod.rs](../../crates/oracle/src/protocol/mod.rs), [crates/oracle/src/protocol/openai_chat.rs](../../crates/oracle/src/protocol/openai_chat.rs), [crates/oracle/src/protocol/openai_responses.rs](../../crates/oracle/src/protocol/openai_responses.rs), [crates/oracle/src/protocol/anthropic.rs](../../crates/oracle/src/protocol/anthropic.rs), [crates/oracle/src/protocol/gemini.rs](../../crates/oracle/src/protocol/gemini.rs)
- Kernel validation choke point, lossless remote pass-through, and strict built-in schemas: [crates/kernel/src/capability/validate.rs](../../crates/kernel/src/capability/validate.rs), [crates/kernel/src/capability/registry.rs](../../crates/kernel/src/capability/registry.rs), [crates/kernel/src/capability/executor.rs](../../crates/kernel/src/capability/executor.rs), [crates/kernel/src/hook/runner.rs](../../crates/kernel/src/hook/runner.rs), [crates/kernel/src/error.rs](../../crates/kernel/src/error.rs), [crates/kernel/src/gateway/extension/capability.rs](../../crates/kernel/src/gateway/extension/capability.rs), [crates/kernel/src/builtins.rs](../../crates/kernel/src/builtins.rs), [crates/kernel/src/capability/offload.rs](../../crates/kernel/src/capability/offload.rs)
- SDK and first-party extension migration: [crates/sdk/src/ext/mod.rs](../../crates/sdk/src/ext/mod.rs), [crates/sdk/src/ext/dispatch.rs](../../crates/sdk/src/ext/dispatch.rs), [extensions/workspace/src/handler.rs](../../extensions/workspace/src/handler.rs), [extensions/workspace/src/blob_bridge.rs](../../extensions/workspace/src/blob_bridge.rs), [extensions/workspace/src/skill_tools.rs](../../extensions/workspace/src/skill_tools.rs), [extensions/browser/src/handler.rs](../../extensions/browser/src/handler.rs), [extensions/memory/src/handler.rs](../../extensions/memory/src/handler.rs), [extensions/mcp/src/bridge.rs](../../extensions/mcp/src/bridge.rs), [extensions/mcp/src/manager.rs](../../extensions/mcp/src/manager.rs)
- Automated regression suites: [crates/proto/tests/unit/capability.rs](../../crates/proto/tests/unit/capability.rs), [crates/oracle/tests/integration/openai_chat.rs](../../crates/oracle/tests/integration/openai_chat.rs), [crates/oracle/tests/integration/openai_responses.rs](../../crates/oracle/tests/integration/openai_responses.rs), [crates/oracle/tests/integration/anthropic.rs](../../crates/oracle/tests/integration/anthropic.rs), [crates/oracle/tests/integration/gemini.rs](../../crates/oracle/tests/integration/gemini.rs), [crates/kernel/tests/integration/semantic_errors.rs](../../crates/kernel/tests/integration/semantic_errors.rs), [crates/sdk/tests/integration/extension_client.rs](../../crates/sdk/tests/integration/extension_client.rs), [extensions/mcp/tests/integration/main.rs](../../extensions/mcp/tests/integration/main.rs), [extensions/workspace/tests/integration/main.rs](../../extensions/workspace/tests/integration/main.rs)
- Decision record: [ADR 0019 — Unified semantic capability error architecture](../decisions/0019-semantic-capability-error-architecture.md)
