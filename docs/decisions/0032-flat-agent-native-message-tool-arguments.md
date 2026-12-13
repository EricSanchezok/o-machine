# 0032 — Flat Agent-Native Message Tool Arguments (`text` + `blobs`) with Kernel-Authoritative `BlobStore::head` Resolution

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's internal event log (`EventKind`), in-memory delivery envelopes (`Envelope`), Bot spawn payloads (`BotSpawnRequest`), and Control/Data Plane wire RPCs (`DataClientFrame::Send`, `timeline.submit`, `event.append`, `bot.spawn`, `bot.talk`) represent multimodal content uniformly as `Vec<Part>` (`Part::{Text, Blob, Data}`).

Previously, the three LLM-facing built-in message tools (`send`, `talk`, and `spawn`) mirrored that wire DTO 1:1 via a nested polymorphic `oneOf` JSON Schema parameter `parts: [{"type":"text","text":"..."} | {"type":"blob","id":"...","mime":"...","name":"..."} | {"type":"data","kind":"...","payload":...}]`. Live production dogfooding and codebase auditing revealed four structural problems:

1. **Unnecessary model serialization errors on the highest-frequency tools**: Real-world LLM turns repeatedly emitted malformed `parts` arguments (for example passing bare strings, omitting `"type": "text"`, or mis-nesting objects), accounting for all Foreground parameter validation failures observed in live testing.
2. **Client-supplied blob metadata without kernel verification**: Asking the model to reconstruct `{"type":"blob","id":"...","mime":"...","name":"..."}` duplicated metadata already stored authoritatively in `BlobStore`, while `talk` and `spawn` never checked `BlobStore::head`, allowing hallucinated blob IDs or spoofed MIME types to enter Bot timelines.
3. **Unused `Part::Data` branch on LLM message inputs**: Workspace-wide inspection confirmed `Part::Data` is only emitted by extensions and tools (such as MCP `structured_content`), never authored by LLMs in `send`, `talk`, or `spawn`.
4. **Prompt duplication and `read_blob` coupling**: Both `foreground/prompt.rs` and `bot/prompt.rs` duplicated blob-forwarding instructions and gated them behind `has_capability(read_blob)`, leaving Bots permitted to call `talk` without `read_blob` with zero blob-forwarding guidance.

## Decision Drivers

- **Agent-Native simplicity & zero nested `oneOf`**: Keep the highest-frequency LLM tools (`send`, `talk`, `spawn`) flat JSON objects without `oneOf`/`anyOf` so every provider (Gemini, OpenAI Chat/Responses, Anthropic) accepts the schemas natively and models succeed on the first attempt.
- **Single-track pre-1.0 evolution**: Remove `parts` from the three LLM tool schemas completely rather than supporting dual-track `text` + `parts` aliases.
- **Kernel-authoritative metadata & fail-closed validation**: Hydrate `Part::Blob { id, mime, name }` from `BlobStore::head` symmetrically with `read_blob`, failing closed with `KernelError::BlobNotFound` across `send`, `talk`, and `spawn`.
- **Clean boundary separation**: Keep internal `EventKind`, `Envelope`, `BotSpawnRequest`, and all Control/Data Plane RPCs on lossless `Vec<Part>` without touching wire or storage schemas.

## Considered Options

1. **Flat `text?: string` + `blobs?: string[]` on `send` / `talk` / `spawn` with `BlobStore::head` hydration and zero legacy `parts` shim** (Chosen)
2. **Dual-track `text` / `blobs` alongside deprecated `parts` compatibility alias**
3. **Keep polymorphic `parts: [oneOf]` and rely on prompt examples and schema error retries**

## Decision Outcome

Chosen option: **Option 1**:

- **Flat LLM Tool Surface (`crates/kernel/src/builtins.rs`)**: `send`, `talk`, and `spawn` expose flat top-level `text?: string` and `blobs?: string[]` (omitting `minItems: 1` on `blobs` so LLMs serializing `"blobs": []` alongside non-empty `text` succeed cleanly), with zero `oneOf`/`anyOf` and `additionalProperties: false`.
- **Shared Kernel Resolver (`resolve_message_parts` / `resolve_optional_message_parts`)**: Validates non-empty `text` or non-empty `blobs`, parses each `BlobId`, looks up authoritative `BlobMeta { id, mime, name }` via `ctx.blobs.head(&id).await?` (failing closed with `KernelError::BlobNotFound` on missing IDs), and constructs `Vec<Part>` (`[Part::Text?, Part::Blob...]`) for downstream `EventStore` / `BotPool` / `PriorityInbox` paths. `spawn` returns `Ok(None)` only when both `text` and `blobs` are omitted/`null` and fails closed on explicit blank `text` or empty `blobs` without `text`.
- **Decoupled Shared Prompt Rule (`crates/kernel/src/runtime/prompt.rs`)**: `render_blob_rule(surface, forward_candidates)` replaces duplicated rules in `foreground/prompt.rs` and `bot/prompt.rs`, decoupling `blobs` forwarding instructions from `read_blob` access.
- **Atomic Downstream Sync**: `extensions/memory` (`extract_call_message_text`), `extensions/scheduler` wake/alarm guidance, `evals/`, workspace tests, and specs align in one change with zero legacy fallback branches.

### Positive Consequences

- Eliminates nested polymorphic JSON construction on `send`, `talk`, and `spawn` while keeping multimodal blob forwarding effortless (`blobs: ["blob_..."]`).
- Closes the unverified-blob gap on `talk` and `spawn`: hallucinated blob IDs fail closed immediately with `[blob_not_found]`, and MIME/filename metadata is always kernel-authoritative.
- Removes dead `Part::Data` input schema complexity and halves built-in schema token overhead on every turn.
- Decouples blob forwarding guidance from `read_blob` policy grants via one shared `render_blob_rule` helper.

### Negative Consequences

- LLMs can no longer interleave multiple alternating `text`/`blob`/`text` segments within a single `send`/`talk`/`spawn` call (messages emit optional `Part::Text` followed by ordered `Part::Blob`s; callers needing distinct captions per attachment send separate messages or label them in `text`).
- Pre-1.0 breaking change on LLM tool arguments requires atomic updates across `extensions/memory`'s tape observer, `extensions/scheduler` prompts, tests, and specs; any model hallucinating legacy `parts` receives an immediate `[invalid_arguments]` schema error listing `blobs, ..., text`.

## Pros and Cons of the Options

### Option 1: Flat `text` + `blobs` with `BlobStore::head` Hydration (Zero Shims)

- Good, because common text messages become a single string field (`{"target": "...", "text": "..."}`), blob forwarding drops error-prone MIME/object reconstruction, `BlobStore::head` guarantees referential integrity and authoritative metadata across all three tools, and schemas stay 100% flat across all LLM providers.
- Bad, because interleaved multi-segment `text`/`blob` ordering and LLM-authored `Part::Data` are no longer expressible in a single tool call (neither was used in practice).

### Option 2: Dual-Track `text`/`blobs` + Legacy `parts` Alias

- Good, because existing prompts or tests mentioning `parts` continue working temporarily.
- Bad, because violating single-track evolution bloats tool schemas with mutually exclusive fields (`text` vs `parts`), increases token cost on every turn, confuses models over which parameter to populate, and retains dead parser/observer branches.

### Option 3: Keep Polymorphic `parts: [oneOf]`

- Good, because LLM tool arguments mirror internal `Vec<Part>` 1:1.
- Bad, because mirroring wire DTOs directly onto model-facing tools violates the repository's Agent-Native Surface laws ([ADR 0023](0023-agent-native-tool-surface-and-output-projections.md)), perpetuates avoidable parameter errors on every provider, and forces models to copy MIME types and filenames that the kernel already owns.

## Links

- Related ADR: [0014 — Multimodal media compilation pipeline, 4-protocol tool-result parity, and cache-aware context media lifecycle](0014-multimodal-media-pipeline-and-context-lifecycle.md)
- Related ADR: [0019 — Unified semantic capability error architecture](0019-semantic-capability-error-architecture.md)
- Related ADR: [0023 — Agent-Native tool surface, per-entry exposure narrowing, and hybrid output projections](0023-agent-native-tool-surface-and-output-projections.md)
- Related Spec: [0032 — Flat Agent-Native Message Tool Arguments](../specs/0032-flat-message-tool-arguments.md)
