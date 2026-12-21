# Agent-Native Embodied Tool Surface and Static Body Context

Artifact-Version: 1
Status: Implemented

## Intent

Eliminate cognitive friction and Agent-Native surface violations across the universal `ext_embodied_body__*` Bot tools and dynamically mounted per-Body capability groups (`ext_embodied_b_<slug>__*`), without adding any domain-specific hardcoding to `om-ext-embodied`.

## Contract

1. **Zero-Friction Single-Body Auto-Attach & Zero Internal Jargon**:
   - Repeating `attach` for an online Body already owned by the caller returns its current session and capabilities. The extension can repair the ownership label. The retry sends no control or assignment and emits no new ownership transition. Initial acquisition, safety changes and transport reconnection retain their independent synchronization.
   - Calling `attach({})` with `body_id` omitted automatically selects the sole online available Body (unleased or already owned by the calling Bot). When multiple Bodies are available, returns a clear list of online IDs; when none are online, returns an actionable wait error. Internal label keys (`ext:embodied:body`) and internal runtime labels (`supported_action_modes`, `circuit open`, `remote cerebellum`) are never leaked into Bot-facing tool outputs or escalations.
2. **Link-Time Symbolic References & Actionable Base Tool Metadata**:
   - `base_capability_group()` instructions and tool descriptions reference sibling tools exclusively via `{{tool:...}}` link-time templates, clarify async background continuation vs synchronous direct calls, and remove `supported_action_modes` from `list_bodies`.
   - `BeforeInfer` truncation notices derive tool names dynamically via `encode_remote_capability_name`.
3. **Complete Actionable `media_streams` & Non-Mangled `directive_params_schema`**:
   - `list_bodies` surfaces declared `media_streams` IDs; `attach` returns declared `media_streams` (with resolutions) and preserves nested `directive_params_schema` objects/array enums cleanly (`MAX_INLINE_ATTACH_SCHEMA_BYTES = 6 KiB`, `MAX_PROJECTED_ATTACH_SCHEMA_BYTES = 8 KiB`).
   - `build_dynamic_body_group()` projects declared `media_streams` and a compact summary of `directive_params_schema` keys/types into the dynamic Body capability group's static `instructions` (<= 1.5 KiB, KV-cache friendly, survives context compaction).
   - `set_directive` validation errors report the exact failing `params` path and list valid top-level keys.
4. **16 KiB Merged Tool Output Envelope**:
   - `MAX_TOOL_PART_OUTPUT_BYTES` is raised to `16 KiB` (matching `observe`), and adjacent `Text`/`Json` parts of one `BodyToolResult` coalesce into one `<untrusted_body_telemetry>` envelope while `BodyToolPart::Media` parts continue uploading natively to `/v1/blobs`.

## Plan

Update `extensions/embodied/src/{handler/mod.rs, body/skills_sync.rs, body/registry.rs, body/rpc.rs, session/mod.rs, session/directive.rs, session/observe.rs, session/escalation_dispatch.rs}` and cover all invariants with integration tests.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Integration tests for single-body zero-arg `attach({})`, `media_streams` & nested `directive_params_schema` projection, dynamic group static `instructions`, actionable `set_directive` validation diagnostics, and 16 KiB merged tool output + `BodyToolPart::Media` blob bridging: [agent_surface.rs](../../extensions/embodied/tests/integration/scenarios/agent_surface.rs)
- Decision rationale: [ADR 0039](../decisions/0039-agent-native-embodied-surface-and-static-body-context.md)
