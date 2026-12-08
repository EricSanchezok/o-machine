# 0014 · Multimodal media compilation pipeline, 4-protocol tool-result parity, and cache-aware context media lifecycle

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's microkernel already carries content-addressed `Part::Blob` references across `EventStore`, `BlobStore`, `Foreground`, `BotPool`, and `CapabilityResult`, but four core gaps existed between storage and upstream LLM wire requests:

1. **OpenAI & Gemini tool-result multimodal gaps**: `OpenAiResponses` and `OpenAiChat` flattened `CapabilityResult` blobs into text stubs via `format_tool_result_text`, blinding models on tool-returned screenshots and PDFs; `Gemini` emitted sibling `inlineData` next to `functionResponse`, breaking strict 1:1 `functionCall` ↔ `functionResponse` parity under parallel tool calls and diverging from Gemini 3+'s nested `functionResponse.parts` schema.
2. **Missing wire-level media compilation, compression, and global budgets**: `materialize_parts` ran per message with a single `20 MiB` raw byte ceiling—no image decoding, EXIF orientation correction, resizing, compression, PDF encryption/page-count pre-flight validation, deterministic cross-step caching, or whole-request total blob/byte budget.
3. **Unbounded historical media growth vs Prompt KV-Cache stability**: Historical `Part::Blob`s remained inline across turns until full compaction ran, risking prompt bloat and `ContextOverflow`, while naive cross-turn pruning would invalidate active 5-minute provider Prompt Caches (90% cached-read discount) and break immediate follow-up visual references.
4. **No restorable reload loop**: Built-in `read_blob` refused binary media (`image/*`, `application/pdf`, `audio/*`, `video/*`) with metadata text, preventing models from re-inspecting previously pruned or degraded media by `BlobId`.

## Decision Drivers

- **Single-track, shortest-rail architecture**: Eliminate per-message `materialize_parts`, `format_tool_result_text`, and `max_inline_blob_bytes` completely; compile all request media once in `crates/oracle/src/protocol/mod.rs` so all four protocol drivers stay pure synchronous serializers.
- **Cross-provider weakest-link safety**: Compiled inline payloads must satisfy every major upstream vendor (including Groq `4 MiB` Base64 / AWS Bedrock `5 MiB` Base64 images and Anthropic / OpenAI `100`-page PDFs) without fragile upstream 400 regex retries.
- **Prompt KV-Cache preservation**: Never mutate prefixes inside an active turn or during a warm cache window, and produce byte-identical Base64 across repeated steps via deterministic `(BlobId, MediaCompileKey)` caching.
- **Zero C dependencies and `unsafe_code = "forbid"`**: Keep cross-compilation and workspace safety invariants intact across all platforms.
- **Minimal, Bitter-Lesson tool surface**: Close the restorable media reload loop through existing `read_blob` without adding dedicated `view_image` or `inspect_pdf` built-ins.

## Considered Options

1. **Unified single-pass `MediaCompiler` + 4-protocol tool-result parity + monotonic cold-cache projection pruning & Stage-0 overflow healing + multimodal `read_blob` (Chosen)**:
   - Pure-Rust `MediaPolicy` (`crates/proto::oracle`) with weakest-link defaults (`target_image_bytes = 1 MiB`, `max_image_bytes = 3 MiB` raw, protocol-tuned default long edge `1568px` Anthropic / `2048px` OpenAI & Gemini, `max_pdf_bytes = 10 MiB`, `max_pdf_pages = 100`, `max_inline_blobs_per_request = 10`, `max_inline_total_bytes = 12 MiB` raw).
   - Pure-Rust `image` (`0.25`) EXIF-aware decode/resize/alpha-safe JPEG/PNG compression + `lopdf` (`0.48`, `default-features = false`) encrypted/page-count PDF pre-flight validation inside `tokio::task::spawn_blocking`, backed by a bounded `(BlobId, MediaCompileKey)` LRU `CompiledMediaCache` and whole-request reverse-order budgeting (`compile_request_media` -> `RequestMediaPlan`).
   - Full 4-protocol tool-result parity: `OpenAiResponses` native multimodal `function_call_output.output` arrays; `OpenAiChat` contiguous `role: "tool"` batch followed by one attributed synthetic `role: "user"` attachment carrier (coalesced into an immediately following `EventKind::User` turn); `Anthropic` native `image`/`document` blocks; `Gemini` official nested `functionResponse.parts` + `{"$ref": displayName}`.
   - Kernel `runtime::media_prune` (`advance_cold_media_watermark`, `prune_event_media`, `prune_historical_media_for_overflow`): symmetric volatile in-memory monotonic `media_pruned_through_id` watermark per timeline (`ForegroundDriver` + `BotPool`, advancing only when idle `>= media_cache_ttl` while keeping `media_keep_recent_turns` recent completed turns and Bot `anchor`s intact, never mutating `EventStore`), plus Stage-0 `ContextHealingStage::PruneHistoricalMedia` in `runtime::recovery` ahead of `EmergencyCompact` and `DeterministicTrim`, paired with `read_blob` returning `[Part::text(receipt), Part::blob(id, mime, name)]` for media MIME types.
2. **Naive immediate cross-turn media pruning (`keep = 0`) without monotonic watermark**:
   - Strip all prior-turn blobs on every new turn regardless of idle time, or prune statelessly whenever `idle > ttl`.
3. **Zero-dependency pass-through + upstream 400 retry**:
   - Skip `image`/`lopdf` crates, forward raw uploads directly, and try to parse vendor HTTP 400 strings to drop offending images on retry.
4. **Dedicated `view_image` / `read_pdf` built-in tools + Gemini model-name dual-track**:
   - Add separate media-viewing tools alongside `read_blob`, and branch `gemini.rs` wire encoding on `model_id` string prefixes for Gemini 2.5 vs Gemini 3+.

## Decision Outcome

Chosen option: **Option 1** — unified whole-request `MediaCompiler` (`crates/oracle/src/media/`), pure synchronous 4-protocol wire builders with native/bridged tool-result parity, monotonic cold-cache projection pruning + Stage-0 `PruneHistoricalMedia` recovery (`crates/kernel/src/runtime/`), multimodal `read_blob` reload (`crates/kernel/src/capability/offload.rs`), and `[oracle.media]` / `[kernel]` configuration (`apps/server`).

### Consequences

- **Good**: All 4 wire protocols faithfully transmit tool-returned images and PDFs with zero broken parallel tool-call schemas, zero adjacent `user` -> `user` messages on strict OpenAI-compatible gateways, and deterministic byte-identical Base64 across multi-step turns.
- **Good**: Oversized 4K opaque RGBA screenshots compress cleanly to compact JPEG (`<= 1 MiB` target, `<= 3 MiB` raw hard cap), rotated smartphone photos are EXIF-corrected, and corrupted/encrypted/over-page PDFs degrade pre-flight to informative placeholders without wasting upstream round-trips or triggering HTTP 400 aborts.
- **Good**: Monotonic `media_pruned_through_id` prevents both warm-cache prefix invalidation and post-idle prune/un-prune oscillation; `ContextOverflow` sheds older media in `0ms` at zero LLM compaction cost before invoking `EmergencyCompact`; `read_blob` lets the model recover any pruned media on demand without tool sprawl.
- **Trade-off**: Single-track nested `functionResponse.parts` targets Gemini 3+ (`gemini-2.5` does not support nested multimodal function responses, though user-uploaded `inlineData` remains natively supported across all Gemini generations). In-memory `media_pruned_through_id` resets on sub-`5m` process restarts (whereas restarts after `>= 5m` downtime recompute the exact same watermark on Turn 1 with zero SQLite migrations or per-turn disk writes).

## Pros and Cons of the Options

### Option 1 (Chosen)

- Good, because compiling media once per request in reverse chronological order guarantees newest tool outputs always win request budgets without reading pruned older blobs from `BlobStore`.
- Good, because `image 0.25` and `lopdf 0.48` (`default-features = false`) are 100% pure Rust, reuse workspace `flate2`, and run off-thread in `spawn_blocking`.
- Good, because Stage-0 `PruneHistoricalMedia` plugs directly into `ContextHealingStage` (`crates/kernel/src/runtime/recovery.rs`) with zero edits to `turn.rs`.
- Neutral, because adding `image` and `lopdf` modestly increases `crates/oracle` compile time while keeping `crates/proto` and `crates/kernel` dependency-free.

### Option 2 (Naive immediate or stateless TTL pruning)

- Good, because it requires no per-timeline watermark state.
- Bad, because immediate pruning busts warm 5-minute Prompt Caches (forfeiting up to 90% cached-read savings) and breaks immediate follow-up visual references.
- Bad, because stateless `idle > ttl` oscillates: Turn `N` prunes after idle and builds a new cache, and Turn `N+1` seconds later un-prunes the old media, immediately destroying Turn `N`'s cache.

### Option 3 (Pass-through + upstream 400 regex retry)

- Good, because it avoids image/PDF dependencies.
- Bad, because uncompressed 4K PNGs bloat context and breach Groq `4 MiB` / Bedrock `5 MiB` ceilings, compressed PDF 1.5+ `/ObjStm` page counts cannot be reliably scanned by regex, and vendor 400 error phrasing changes frequently across providers.

### Option 4 (Extra media built-in tools + Gemini model-name dual-track)

- Good, because `gemini-2.5` tool-media calls could be special-cased by prefix.
- Bad, because extra built-in tools expand prompt schemas redundantly when `read_blob` already owns `BlobId` inspection, and sniffing `model_id` prefixes breaks on custom route aliases and proxy prefixes while introducing dual-track drift.

## Links

- Related decisions: [0004](0004-microkernel-v1-baseline.md), [0005](0005-unified-runtime-and-bot-architecture.md), [0013](0013-inference-error-taxonomy-and-recovery-architecture.md)
- Related specs: [0002-kernel-core.md](../specs/0002-kernel-core.md), [0004-oracle-providers.md](../specs/0004-oracle-providers.md), [0006-identity-pairing-server.md](../specs/0006-identity-pairing-server.md)
- Anthropic Context Editing (`clear_tool_uses`): https://docs.anthropic.com/en/docs/build-with-claude/context-editing
- Anthropic Vision Size & Resolution Guidelines (`1568px`): https://docs.anthropic.com/en/docs/build-with-claude/vision
- Manus, "Context Engineering for AI Agents: Lessons from Building Manus" (append-only prefix & restorable compression): https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus
- OpenClaw Session Pruning (`cache-ttl` strategy): https://docs.openclaw.ai/concepts/session-pruning
- OpenAI Responses API (`function_call_output` multimodal arrays): https://platform.openai.com/docs/api-reference/responses
- Google Gemini API Multimodal Function Responses (`functionResponse.parts` + `$ref`): https://ai.google.dev/gemini-api/docs/function-calling
