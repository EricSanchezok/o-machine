# Flat Agent-Native Message Tool Arguments (`send` / `talk` / `spawn`)

Artifact-Version: 1
Status: Implemented

## Intent

Eliminate nested polymorphic `oneOf` JSON construction on O-Machine's three LLM-facing built-in message tools (`send`, `talk`, `spawn`) while preserving lossless `Vec<Part>` internal timelines and Control/Data Plane wire RPCs, and close prompt/terminology defects introduced during recent context-cooperation refactors.

Non-goals:
- Changing `EventKind`, `Envelope.parts`, `BotSpawnRequest.parts`, `DataClientFrame::Send`, or Control RPC (`timeline.submit`, `event.append`, `bot.spawn`, `bot.talk`) wire shapes.
- Adding backward-compatibility `parts` shims on `send`, `talk`, or `spawn`.

## Contract

1. **Flat Tool Schemas (`crates/kernel/src/builtins.rs`)**:
   - `send(target, text?, blobs?, reply_to?)`, `talk(to, text?, blobs?, priority?)`, and `spawn(name, role, instructions?, groups?, skills?, model?, reasoning_effort?, labels?, text?, blobs?)` expose flat top-level `text?: string` and `blobs?: string[]` (`items: { type: "string", minLength: 1 }`, no `minItems: 1`, no `oneOf`/`anyOf`, `additionalProperties: false`).
   - Legacy `"parts"` arguments are rejected pre-invoke by `CompiledSchema` with `[invalid_arguments]` listing allowed fields.
   - `talk.to` documents exact valid identifiers (`bot_...` or `'foreground'`).
2. **Kernel-Authoritative Resolution & Fail-Closed Validation**:
   - `resolve_message_parts` builds `[Part::Text?, Part::Blob...]` in order, tolerates `"blobs": []` alongside non-empty `text`, rejects blank/empty messages with `KernelError::InvalidArgument`, and resolves every `BlobId` in `blobs` through `BlobStore::head(&id)` to attach authoritative `mime` and `name` (failing closed with `KernelError::BlobNotFound` across `send`, `talk`, and `spawn`).
   - `resolve_optional_message_parts` returns `Ok(None)` on `spawn` only when both `text` and `blobs` are omitted/`null`; explicit blank `text` or empty `blobs` without `text` fails closed with an actionable hint.
3. **Surface-Driven Prompt & Extension Symmetry**:
   - `runtime::prompt::render_blob_rule` centralizes blob-forwarding and `read_blob` guidance across Foreground and Bots while decoupling `blobs` forwarding from `read_blob` grants.
   - `bot/prompt.rs` aligns `# Bot Profile` and `[source: <id> (control...)]`.
   - `extensions/memory`'s tape observer extracts `text` + `blobs` directly (`extract_call_message_text`), `extensions/scheduler` teaches `talk(to: "foreground", text: "...")`, and `extensions/embodied` eliminates the `controller` lease/cerebellum homonym collision, unifies `build_dynamic_body_group` claims, and emits `motion_paused:` in `[Body update]`.

## Plan

1. Replace `multimodal_parts_schema` and `parse_*_parts` in `crates/kernel/src/builtins.rs` with flat `text`/`blobs` schemas and `BlobStore::head`-backed resolvers.
2. Hoist `render_blob_rule` into `crates/kernel/src/runtime/prompt.rs` and align `foreground/prompt.rs`, `bot/prompt.rs`, and `extensions/embodied`.
3. Sync `extensions/memory`, `extensions/scheduler`, workspace tests, `evals/`, ADR 0032, and docs atomically.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -j 4 -- -D warnings`
- `cargo test --workspace --all-features -j 4 -- --test-threads=4`
- `cargo test --doc --workspace --all-features -j 4`
- `node scripts/run-gates.mjs`
- `cd evals && uv run ruff check . && uv run pytest`

## Evidence

- [Bot lifecycle & multimodal blob tests](../../crates/kernel/tests/integration/bot_lifecycle.rs) verify `spawn`/`talk`/`send` flat `text` + `blobs` delivery, authoritative `mime`/`name` hydration, `blobs`-only delivery, `text + blobs: []` tolerance, blank rejection, and `[blob_not_found]` fail-closed enforcement.
- [Capability schema & prompt surface tests](../../crates/kernel/tests/integration/capability.rs) verify flat schemas (zero `parts`/`oneOf`/`anyOf`) and decoupled `render_blob_rule` when `read_blob` is denied.
- [Semantic validation tests](../../crates/kernel/tests/integration/semantic_errors.rs) verify legacy `parts` rejection on `send` alongside generic `oneOf` diagnostics.
- [Memory observer unit tests](../../extensions/memory/tests/unit/warm_observer.rs), [scheduler integration tests](../../extensions/scheduler/tests/integration/main.rs), and [embodied contract & scenario tests](../../extensions/embodied/tests/unit/contract_and_config.rs) verify all downstream consumers and embodied terminology fixes.
- Durable rationale recorded in [ADR 0032](../decisions/0032-flat-agent-native-message-tool-arguments.md).
