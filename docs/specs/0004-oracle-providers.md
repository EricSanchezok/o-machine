# Multi-vendor LLM routing, streaming protocol drivers, and catalog (`crates/oracle`)

Artifact-Version: 1
Status: Implemented

## Intent

Implement O-Machine's multi-vendor inference adapter (`crates/oracle`) fulfilling [`kernel::oracle::Oracle`](../../crates/kernel/src/oracle.rs) with four native streaming wire protocols (OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, Google Gemini), a `models.dev` v2-compatible `ModelCatalog` with three-tier freshness and Day-0 passthrough, multimodal `Part::Blob` materialization against `BlobStore`, structured HTTP and SSE error classification, and a hot-reloadable `OracleRouter` with unified pre-first-delta Full-Jitter backoff retry and instant failover.

Non-goals: inbound WebSocket/HTTP transport (`crates/gateway`), executable startup wiring (`apps/server`), or disk-backed catalog cache storage (owned by host `StateStore` or filesystem policy).

## Contract

1. **Four streaming wire protocols (`protocol/`)**:
   - `OpenAiChat` (`/chat/completions`): `Bearer` auth, `stream_options.include_usage`, incremental tool-call assembly, DeepSeek/Qwen/Kimi/GLM `interleaved` `reasoning_content` replay, and strict 5-bucket disjoint token stripping (`cached_tokens` / `prompt_cache_hit_tokens` and `reasoning_tokens`).
   - `OpenAiResponses` (`/responses`): static `Zone 0` `instructions`, native `reasoning.encrypted_content` signature round-trip, incremental `function_call_arguments.delta`, and `incomplete`/`failed` status normalization.
   - `Anthropic` (`/messages`): `x-api-key` + `anthropic-version`, automatic `cache_control: {"type":"ephemeral"}` breakpoints on static `Zone 0` `system` and final `tools` entry, coalesced alternating `user`/`assistant` `tool_result` blocks, native image/PDF Base64 blocks, `thinking`/`redacted_thinking` signature replay, and uncached-only `input_tokens` + `cache_read_input_tokens` + `cache_creation_input_tokens` accounting.
   - `Gemini` (`:streamGenerateContent?alt=sse`): header-only `x-goog-api-key` auth (never in URL query string), back-resolved `functionResponse.name` from prior `call_id`, native image/PDF/audio/video `inlineData`, `thoughtSignature` replay, and disjoint `cachedContentTokenCount` / `thoughtsTokenCount` normalization.
2. **Three-tier `models.dev` v2 catalog & explicit env discovery (`catalog.rs`)**:
   - Compiled-in gzip-compressed live `models.dev` checkpoint (`data/builtin_catalog.json.gz`, 310 compatible providers / 7,780 active non-deprecated models, ~152 KiB) refreshed deterministically via [`scripts/update-models-catalog.mjs`](../../scripts/update-models-catalog.mjs) and loaded via `ModelCatalog::builtin()` / `ModelCatalog::from_models_dev_gzip(&[u8])`.
   - Pure parser `ModelCatalog::from_models_dev_json(&str)` + `ETag`/`304 Not Modified`-aware `ModelCatalog::fetch_models_dev(...)` for background host refreshes.
   - Explicit opt-in `discover_providers_from_env` / `discover_providers_from_process_env` honoring ordered provider `env` fallback lists; `ProviderConfig` `Debug` output strictly redacts `api_key`.
3. **Multimodal materialization, SSE framing, and error classification (`media.rs`, `sse.rs`, `error.rs`)**:
   - `materialize_parts` checks `ModelSpec::supports_mime`, protocol capability, and configurable `max_inline_blob_bytes` (`20 MiB` default) via `blobs.head()` before loading bytes, degrading unsupported, oversized, or missing (`BlobNotFound`) assets cleanly into text placeholders.
   - Byte-framed `SseDecoder` tolerates arbitrary multi-byte UTF-8 and CRLF chunk splits.
   - HTTP status + RFC 9110 `Retry-After` / `retry-after-ms` + structured SSE vendor error (`StreamErrorPayload` carrying `status`, `code`, `kind`, `message`) classifiers map deterministically to `OracleErrorKind` (`AuthFailed`, `RateLimited`, `Timeout`, `Unavailable`, `ContextOverflow`, `OutputTruncated`, `ContentFiltered`, `InvalidRequest`, `StreamInterrupted`), upgrading **any** post-first-delta `RecoveryClass::Transient` stream error to `StreamInterrupted`.
4. **Hot-reloadable `OracleRouter`, cancellable single-shot probes & unified retry+failover (`router.rs`, `retry.rs`, `probe.rs`)**:
   - `RwLock`-backed live mutations (`upsert_provider`, `remove_provider`, `upsert_route`, `remove_route`, `replace_providers_and_routes`, `replace_catalog`, `set_retry_policy`) require zero restarts; pure serializable wire DTOs (`WireProtocol`, `ModelPricing`, `ModelOverride`, `RouteTarget`, `RetryPolicy`, `ProbeReport`) live once in `crates/proto::oracle` and are re-exported by `crates/oracle`.
   - `OracleRouter::probe_model_with_cancel` races upstream streaming probes against both `timeout` and caller `CancelToken` using `RetryPolicy::disabled()` so live probes never mask flaky endpoints behind retries.
   - Model resolution prioritizes explicit `routes` -> `split_once('/')` `"<provider>/<model_id>"` (preserving multi-slash IDs such as `openrouter/anthropic/...` and passing through Day-0 uncataloged models via `ModelSpec::fallback`) -> bare model lookup.
   - Pre-first-delta `RecoveryClass::Transient` failures flow through `CandidateSchedule` (`retry.rs`) driven by `RetryPolicy` (`max_retries_per_target = 2`, `initial_delay_ms = 500`, `max_delay_ms = 10_000`, `max_retry_after_ms = 30_000`): ready backup targets fail over in `0ms`, while cooling targets sleep under `CancelToken` with AWS Full Jitter + bounded `Retry-After` floor (disqualifying targets whose `Retry-After` exceeds `max_retry_after_ms` — see [ADR 0013](../decisions/0013-inference-error-taxonomy-and-recovery-architecture.md)); post-first-delta breaks return `OracleErrorKind::StreamInterrupted` without retrying or splicing; mid-stream `CancelToken` preemption strips incomplete tool calls and returns `FinishReason::Cancelled` with captured `TTFT`/latency and partial `Usage`.

## Plan

1. Add `crates/oracle` to the Cargo workspace with modern `reqwest 0.13`, `base64 0.23`, `flate2 1`, and `httpdate 1`, plus the compressed `models.dev` checkpoint `data/builtin_catalog.json.gz` and refresh script `scripts/update-models-catalog.mjs`.
2. Implement `config`, `catalog`, `sse`, `error`, and `media` foundations.
3. Implement all four streaming wire protocol drivers under `src/protocol/` and `OracleRouter` in `src/router.rs`.
4. Verify with offline unit tests and local loopback HTTP/SSE mock-server integration tests (including live `Kernel` composition).

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `for i in 1 2 3 4 5; do cargo test -p oracle --test integration || exit 1; done`
- `node scripts/run-gates.mjs`

## Evidence

- Crate manifest, facade, compressed `models.dev` checkpoint, refresh script, and core foundations: [crates/oracle/Cargo.toml](../../crates/oracle/Cargo.toml), [crates/oracle/data/builtin_catalog.json.gz](../../crates/oracle/data/builtin_catalog.json.gz), [scripts/update-models-catalog.mjs](../../scripts/update-models-catalog.mjs), [crates/oracle/src/lib.rs](../../crates/oracle/src/lib.rs), [crates/oracle/src/config.rs](../../crates/oracle/src/config.rs), [crates/oracle/src/catalog.rs](../../crates/oracle/src/catalog.rs), [crates/oracle/src/sse.rs](../../crates/oracle/src/sse.rs), [crates/oracle/src/error.rs](../../crates/oracle/src/error.rs), [crates/oracle/src/media/mod.rs](../../crates/oracle/src/media/mod.rs), [crates/oracle/src/media/cache.rs](../../crates/oracle/src/media/cache.rs), [crates/oracle/src/media/image.rs](../../crates/oracle/src/media/image.rs), [crates/oracle/src/media/pdf.rs](../../crates/oracle/src/media/pdf.rs)
- Wire protocol drivers, retry scheduler, live probe, and hot-reloadable router: [crates/oracle/src/protocol/mod.rs](../../crates/oracle/src/protocol/mod.rs), [crates/oracle/src/protocol/openai_chat.rs](../../crates/oracle/src/protocol/openai_chat.rs), [crates/oracle/src/protocol/openai_responses.rs](../../crates/oracle/src/protocol/openai_responses.rs), [crates/oracle/src/protocol/anthropic.rs](../../crates/oracle/src/protocol/anthropic.rs), [crates/oracle/src/protocol/gemini.rs](../../crates/oracle/src/protocol/gemini.rs), [crates/oracle/src/retry.rs](../../crates/oracle/src/retry.rs), [crates/oracle/src/probe.rs](../../crates/oracle/src/probe.rs), [crates/oracle/src/router.rs](../../crates/oracle/src/router.rs)
- Unit tests: [crates/oracle/tests/unit/main.rs](../../crates/oracle/tests/unit/main.rs), [crates/oracle/tests/unit/catalog.rs](../../crates/oracle/tests/unit/catalog.rs), [crates/oracle/tests/unit/error.rs](../../crates/oracle/tests/unit/error.rs), [crates/oracle/tests/unit/media.rs](../../crates/oracle/tests/unit/media.rs), [crates/oracle/tests/unit/retry.rs](../../crates/oracle/tests/unit/retry.rs), [crates/oracle/tests/unit/sse.rs](../../crates/oracle/tests/unit/sse.rs), [crates/proto/tests/unit/oracle.rs](../../crates/proto/tests/unit/oracle.rs)
- Loopback HTTP/SSE mock-server integration tests & `Kernel` smoke: [crates/oracle/tests/integration/main.rs](../../crates/oracle/tests/integration/main.rs), [crates/oracle/tests/integration/mock_server.rs](../../crates/oracle/tests/integration/mock_server.rs), [crates/oracle/tests/integration/openai_chat.rs](../../crates/oracle/tests/integration/openai_chat.rs), [crates/oracle/tests/integration/openai_responses.rs](../../crates/oracle/tests/integration/openai_responses.rs), [crates/oracle/tests/integration/anthropic.rs](../../crates/oracle/tests/integration/anthropic.rs), [crates/oracle/tests/integration/gemini.rs](../../crates/oracle/tests/integration/gemini.rs), [crates/oracle/tests/integration/probe.rs](../../crates/oracle/tests/integration/probe.rs), [crates/oracle/tests/integration/router.rs](../../crates/oracle/tests/integration/router.rs)
