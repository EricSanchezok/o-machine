# Embodied dialogue whisper isolation and pre-commit watermark guard

Artifact-Version: 1
Status: Implemented

## Intent

Close the two remaining System-2 dialogue integrity gaps in `om-ext-embodied` while preserving the kernel and wire contracts and the size of the `BeforeInfer` prompt.

1. Deliver private `whisper` dialogue explicitly tagged (`channel: "whisper"`, `peer`) to the persistent bound Bot without ever mixing whisper framing with public conversation framing.
2. Prevent stale mutating directives and Body domain tool calls from committing after newer relevant player dialogue (or a `pending: true` tail) arrived during Brain inference, while keeping S0/S1 control loops and distant irrelevant server banter completely uninterrupted.

## Contract

- `Utterance` carries `channel: DialogueChannel` (`public` default | `whisper`), optional `peer`, and `relevant: bool` (default `true`).
- `BodyInvokeToolCommand` and `BodyToolResult` carry optional `dialogue_watermark: u64`.
- `SessionCoordinator` maintains per-Body `DialogueWatermarkState`:
  - `last_received_seq` tracks fresh input independently of delivery. `last_accepted_by_inbox_seq` advances on successful `host.bot_talk(...)` for the same connection and lease. After queue rejection or exhausted retries the producer can replay the original batch with the same inbox key, without reopening a completed tail. The receiver keeps sequence ranges for up to 32 failed batches per Body. Under sustained overload it falls back to inbox deduplication with the same key, retaining no additional message bodies. The key limit comes from `proto::MAX_BOT_IDEMPOTENCY_KEY_LEN` and counts UTF-8 bytes.
  - `brain_seen_seq` syncs silently inside `render_before_infer` (zero extra bytes injected) and advances atomically when the last concurrent Brain call in a step finishes (`BrainCallGuard::drop`), remaining frozen across parallel calls in the same batch.
  - `set_directive` is intercepted pre-commit when `latest_relevant_seq > step_seen_seq` or `pending` is active (bounded by a 5-second TTL fuse), returning an actionable `CapabilityOutput::error` wrapping untrusted utterances inside `<untrusted_body_telemetry>`.
  - `invoke_body_domain_tool` propagates `Some(step_seen_seq)` on `BodyInvokeToolCommand.dialogue_watermark` and incorporates any Body-returned `BodyToolResult.dialogue_watermark` so retries succeed immediately with zero loops.
  - Lease attachment synchronizes the baseline to `last_received_seq` (no rollback below live Body sequence); transport disconnect resets state cleanly to `0`.

## Plan

Keep all state inside `extensions/embodied/src/session/{state,dialogue,directive,observe,mod}.rs`, wire contract fields in `src/contract/wire.rs`, relay `dialogue_watermark` in `src/body/rpc.rs`, and keep domain-specific tool/action exemptions strictly inside each Body adapter.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Contract serialization & round-trip unit tests: [contract_and_config.rs](../../extensions/embodied/tests/unit/contract_and_config.rs)
- End-to-end whisper framing, `set_directive` pre-commit gate, `pending` tail hold, `body.invoke_tool` watermark propagation, and reconnect reset: [dialogue.rs](../../extensions/embodied/tests/integration/scenarios/dialogue.rs)
- [Dialogue replay under queue pressure and failed deliveries](../../extensions/embodied/tests/integration/notifications.rs) verifies inbox recovery and deduplication.
- Decision rationale: [ADR 0038](../decisions/0038-embodied-whisper-isolation-and-dialogue-watermark-guard.md)
