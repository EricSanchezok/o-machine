# Lossless MCP JSON Schema Normalization and Provider-Layer Wire Adaptation

## Status

Accepted
Class: architecture

## Context and Problem Statement

`extensions/mcp/src/schema.rs` previously flattened upstream MCP `inputSchema` definitions destructively before registering them as `CapabilitySpec.params_schema`: keeping only the first non-null branch of `anyOf`/`oneOf`, truncating multi-type `type: [...]` arrays and nullable types, stripping `additionalProperties`, erasing non-string `enum`/`const` constraints, and fabricating `"type": "string"` / `"items": {"type": "string"}` on unconstrained or tuple schemas.

That aggressive rewriting was originally added to satisfy Google Gemini's legacy OpenAPI-3.0 `FunctionDeclaration.parameters` field. Because the mutation happened at the MCP ingestion boundary, it corrupted tool schemas for **all** LLM providers (OpenAI, Anthropic, DeepSeek, Gemini) and caused O-Machine's own kernel `jsonschema` pre-validator to reject valid arguments for real-world MCP servers (such as Notion's `notion-create-pages.parent` and `notion-move-pages.new_parent` discriminated unions and dynamic `properties` maps). Meanwhile, `crates/oracle/src/protocol/gemini.rs` still emitted legacy `"parameters"` directly without adapting first-party tools (which declare `"additionalProperties": false` and `"type": ["string", "null"]`).

## Decision Drivers

- **Zero silent truncation**: Valid arguments accepted by an upstream MCP tool must never be rejected by O-Machine's kernel `jsonschema` validator because of lossy ingestion-time rewriting.
- **Strict layer ownership**: `CapabilitySpec.params_schema` in `CapabilityRegistry` must represent the true, complete JSON Schema contract; provider-specific wire quirks belong strictly inside `crates/oracle/src/protocol/<provider>.rs`.
- **Universal provider compatibility**: Normalized schemas must remain self-contained (internal `$ref` inlined, document meta-headers stripped, `"const"` normalized losslessly to `"enum": [v]`) so OpenAI, Anthropic, DeepSeek, OpenAI-compatible gateways, and Google Gemini (`parametersJsonSchema`) all work reliably.
- **Full toolchain parity**: Kernel validation error summaries (`crates/kernel/src/capability/validate.rs`) and `om-call` CLI parsing/help (`extensions/workspace/src/call_cli.rs`) must handle multi-branch unions, mixed `string | object` unions, and single-element `enum` discriminators consistently.

## Considered Options

1. **Lossless MCP JSON Schema normalizer + wire-only Gemini `parametersJsonSchema` adaptation in `crates/oracle`** (Chosen)
2. **Patch only `collapse_union_variants` in `extensions/mcp/src/schema.rs` while keeping the rest of the legacy sanitizer**
3. **Pass raw upstream MCP `inputSchema` verbatim into `CapabilityRegistry` with zero normalization**
4. **Skip kernel `jsonschema` pre-validation for MCP capabilities**

## Decision Outcome

Chosen option: **Option 1 — Lossless MCP normalization with provider-layer Gemini adaptation**.

- **`extensions/mcp/src/schema.rs`**: Deleted `collapse_union_variants`, `merge_all_of`, `normalize_type_field`, `apply_const_field`, `finalize_schema_object`, and the validation-stripping keyword list. Replaced with a lossless recursive JSON Schema AST normalizer (`MAX_SCHEMA_DEPTH = 32`) that:
  - Inlines internal RFC 6901 JSON Pointer `$ref`s (with URI percent-decoding, Draft 2020-12 sibling preservation, and permissive `{}` fallback on cycles/external refs).
  - Strips only document-level meta-keywords (`$schema`, `$id`, `$defs`, `definitions`, `$comment`, `$vocabulary`, `$anchor`, `$dynamicAnchor`).
  - Losslessly rewrites `"const": v` → `"enum": [v]` across all JSON types (inferring `"type"` only when absent) for DeepSeek/OpenAI-compat/Gemini compatibility.
  - Preserves `anyOf`, `oneOf`, `allOf` (unwrapping pure single-element annotation wrappers), multi-type/nullable `type: [...]`, `additionalProperties` (booleans and sub-schemas), `prefixItems`, Draft-07 tuple `items`, non-string/mixed `enum`, and unconstrained `{}` / untyped arrays verbatim.
  - Guarantees root `{"type": "object", "properties": {...}}` and prunes unsatisfiable ghost `required` keys only on explicitly closed (`additionalProperties: false`) simple root objects without combinators.
- **`crates/oracle/src/protocol/gemini.rs`**: Switched `FunctionDeclaration` from legacy `"parameters"` to Google's standard `"parametersJsonSchema"` with a wire-only `prepare_gemini_parameters_json_schema` helper (stripping meta-headers, rewriting `const` → `enum: [v]`, and rewriting `oneOf` → `anyOf` when no sibling `anyOf` exists) without mutating kernel schemas or affecting other providers.
- **`crates/kernel/src/capability/validate.rs` & `extensions/workspace/src/call_cli.rs`**: Added single-element `enum` discriminator recognition and `{}` / `allOf` summaries in `summarize_compact_schema`, and enabled mixed `string | object`/`array` JSON parsing and full multi-branch union `--help` labels in `om-call`.

## Pros and Cons of the Options

### Option 1: Lossless MCP normalizer + wire-only Gemini `parametersJsonSchema` adaptation

- **Good**: Eliminates all silent truncation across unions, multi-type arrays, dynamic maps, tuples, non-string enums, and untyped values in one clean pass.
- **Good**: Fixes native Google Gemini support for both MCP tools and all first-party O-Machine tools (`additionalProperties: false`, `type: ["string", "null"]`) without weakening kernel validation.
- **Good**: Preserves `compute_manifest_sha256` contract compatibility (existing `McpPinPolicy::Warn` servers upgrade smoothly; `Strict` servers prompt `om mcp pin-accept` when exposed schemas expand).
- **Bad**: Very old third-party Gemini relays that predate `parametersJsonSchema` require updating or routing via an OpenAI-compatible endpoint.

### Option 2: Patch only `collapse_union_variants`

- **Good**: Smallest immediate diff for Notion `parent` / `new_parent`.
- **Bad**: Leaves multi-type truncation (`["string", "number"]`), stripped `additionalProperties` dynamic maps, fabricated `"type": "string"` on untyped values, dropped `prefixItems`, and native Gemini `parameters` 400 failures on built-in tools unresolved.

### Option 3: Zero normalization in `extensions/mcp`

- **Good**: Zero schema rewriting code in `extensions/mcp`.
- **Bad**: Unresolved `$ref` / `$defs`, `$schema` headers, and `"const"` discriminators cause HTTP 400 rejections or ignored constraints across DeepSeek and OpenAI-compatible relays.

### Option 4: Disable kernel `jsonschema` validation for MCP tools

- **Good**: Avoids false rejections by O-Machine.
- **Bad**: Gives up fast, semantic, typo-aware pre-validation ([ADR 0019](0019-semantic-capability-error-architecture.md)), wasting network round-trips and producing opaque upstream MCP errors.

## Links

- [ADR 0007 — First-Party MCP Adapter (`rmcp 3.12`), Single-Track Dynamic Config, and `ControlNamespace` Seam](0007-mcp-adapter-and-control-namespaces.md)
- [ADR 0019 — Unified semantic capability error architecture](0019-semantic-capability-error-architecture.md)
- [Spec 0004 — Multi-vendor LLM routing, streaming protocol drivers, and catalog](../specs/0004-oracle-providers.md)
- [Spec 0009 — First-Party Hot-Pluggable MCP Adapter Extension](../specs/0009-mcp-adapter.md)
- Google Gemini API `FunctionDeclaration.parametersJsonSchema`: https://ai.google.dev/api/caching#FunctionDeclaration
