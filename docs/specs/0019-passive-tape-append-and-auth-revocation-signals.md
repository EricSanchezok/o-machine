# Passive Tape Append (`event.append`) and Auth Revocation Signals (`Signal::TokenRevoked`)

Artifact-Version: 1
Status: Implemented

## Intent

Equip O-Machine's microkernel with two general, domain-neutral, single-track primitives required by out-of-process real-time bridges (full-duplex native voice models, live media routers, channel importers, and human-takeover session loggers) without polluting `PriorityInbox`/`run_turn` or weakening least-privilege isolation:

1. **Passive Immutable Tape Append (`event.append`)**: Allow authorized extensions and operators to persist already-completed external events onto `Timeline::Channel(source_id)` or `Timeline::Foreground` without executing `BeforeInput` hooks or waking `ForegroundDriver` to run an LLM turn, while preserving `Timeline::Foreground` single-writer `(Assistant(calls), CapabilityResult)` atomicity and waking `om-ext-memory`'s `WarmObserver` cleanly.
2. **Real-Time Auth Revocation Broadcast (`SignalTopic::Auth` + `Signal::TokenRevoked`)**: Emit structured, non-secret token invalidation facts onto `SignalChannel::Fact` across every token revocation, rotation, replacement, and expiry path so least-privilege extensions (such as `om-ext-realtime`) can immediately evict external media/control sessions in milliseconds without needing operator `token.list` privileges or `SyscallScope::TimelineRead`.

Non-goals: introducing a `mirror_to_foreground` boolean flag, modifying `PriorityInbox`/`Envelope`/`run_turn`/`BotPool`, adding batch `EventStore` migrations, or allowing passive writes onto private `Timeline::Bot` trajectories.

## Contract

1. **`proto` Contracts (`crates/proto`)**:
   - `SyscallScope::TimelineAppend` (`"timeline_append"`, bringing `SyscallScope::ALL` to 10 scopes) gates `"event.append"` independently from `TimelineSubmit` and `TimelineRead`.
   - `EventAppendRole { User, Assistant }`, `EventAppendRequest` (`#[serde(deny_unknown_fields)]`: `timeline`, `role`, `parts`, optional `source_kind`, `source_id`, `interrupted`, `idempotency_key`, `meta`), and `EventAppendReceipt { event_id, timeline, source_id, created }`.
   - `SignalTopic::Auth` (`"auth"`) on `SignalChannel::Fact` (`supports_bot_filter() == false`, `wants_transcript_content() == false`; requires `UpcallKind::Signal` only, never `SyscallScope::TimelineRead`).
   - `TokenRevocationReason { Revoked, Rotated, Replaced, Expired }`, `Signal::TokenRevoked { token_id, source_id, reason, has_other_active_tokens }`, and `Signal::EventAppended { event, #[serde(default, skip_serializing_if = "is_false")] standalone: bool }`.
2. **Kernel Passive Tape Append & Turn-Boundary Single-Writer (`crates/kernel`)**:
   - `event.append` shares `parse_timeline_selector` with `event.list`:
     - `timeline = "channel:<source_id>"`: accepts `User` (`interrupted == false`) and `Assistant` (optional `interrupted: true`), rejects conflicting explicit `source_id`, enforces `perms.extension_id.owns_source_id(&channel_id)` for scoped extensions, pins `Part::Blob` assets before append, commits onto `EventStream::Channel`, and on `AppendOutcome::Created` pushes `DataServerFrame::Event` + `Signal::EventAppended { event, standalone: true }` (zero re-broadcast on `Duplicate`).
     - `timeline = "foreground"`: accepts strictly `User` (`interrupted == false`), stamps authoritative `Source` with server-owned `RESERVED_SOURCE_LABEL_KEY`, prepends unforgeable `[source: <id> (<kind>, recorded)]` (or `[source: <id> (<kind>, "<label>", recorded)]`), namespaces optional `idempotency_key` server-side as injective `<len>:<source_id>:<key>`, rejects re-entrant calls from extensions executing an active Foreground `Hook` or `Capability` (directly or across `parent_call_id` `call_chain`), acquires Turn-boundary `foreground_tape_lock: Arc<tokio::sync::Mutex<()>>` (cancellation-safe on `cancel.cancelled()`), commits onto `EventStream::Foreground`, and on `AppendOutcome::Created` publishes `Signal::EventAppended { event, standalone: true }`.
     - `timeline = "bot:<bot_id>"`: rejected (`InvalidArgument`).
   - `ForegroundDriver::step()` holds `foreground_tape_lock` strictly across `execute_turn` (never while awaiting `inbox.wait_and_drain`), leaving `PriorityInbox`, `Envelope`, `run_turn`, `PendingChannelInput`, and `BotPool` untouched.
   - `crates/kernel/src/foreground/prompt.rs` instructs Foreground to treat `[source: <id> (<kind>, recorded)]` entries as already-completed historical context without re-answering them.
3. **Unified Token Revocation Signal Funnel (`crates/kernel`)**:
   - All 6 `TokenStore` invalidation paths (`revoke_token`, `revoke_memory_token`, immediate `rotate_token` with `grace_secs == 0`, `put_token` / `put_token_digest_for_caller` replacement, `set_memory_token` replacement, and `purge_expired_tokens`) return `RevokedTokenInfo { token_id, source_id }` and converge on `Gateway::finalize_revoked_tokens_sync`: evict active Data/Extension sessions, compute `has_other_active_tokens = tokens.has_source_id(&source_id, now_ms)`, and publish `Signal::TokenRevoked` on `SignalChannel::Fact`.
4. **Gateway, SDK, CLI & Memory Integration (`crates/gateway`, `crates/sdk`, `apps/cli`, `extensions/memory`)**:
   - `TimelineApi::append(&EventAppendRequest)` invokes `"event.append"`; `gateway` and `sdk` re-export `EventAppend{Role,Request,Receipt}` and `TokenRevocationReason`.
   - `extensions/memory`'s `WarmObserver` receives `standalone` from `Signal::EventAppended`: when `standalone == true` under `mode == auto`, it immediately arms/resets `fg_deadline` so standalone Foreground records are extracted without waiting for a nonexistent `TurnFinished`.
   - `apps/cli` adds `--syscall timeline_append` (flagged in high-privilege Risk Notices), `om signal watch --topic auth`, and live rendering for `Signal::TokenRevoked` and `[standalone]` events.

## Plan

1. Add `proto` contracts (`SyscallScope::TimelineAppend`, `EventAppend*`, `SignalTopic::Auth`, `TokenRevocationReason`, `Signal::TokenRevoked`, `Signal::EventAppended.standalone`) with unit tests.
2. Wire Turn-boundary `foreground_tape_lock`, `active_foreground_upcalls` re-entrancy guards, `Gateway::append_event`, `"event.append"`, and the unified `Gateway::finalize_revoked_tokens_sync` funnel in `crates/kernel` with concurrency and security integration tests.
3. Wire `TimelineApi::append`, `sdk` re-exports, `om-ext-memory` `WarmObserver` standalone arming, and `apps/cli` flags/renderers with loopback E2E and unit tests.
4. Record [ADR 0018](../decisions/0018-passive-event-append-and-token-revocation-signals.md), synchronize living architecture/spec docs, and run full verification gates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- Feature-isolated clippy on `gateway` (`server`, `client`) and `om-ext-memory` (`host`, `client`)
- `cargo test --workspace --all-features` and `cargo test --doc --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Proto contracts & unit tests: [crates/proto/src/permissions.rs](../../crates/proto/src/permissions.rs), [crates/proto/src/control.rs](../../crates/proto/src/control.rs), [crates/proto/src/signal.rs](../../crates/proto/src/signal.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs)
- Kernel implementation & concurrency/auth tests: [crates/kernel/src/foreground/coordinator.rs](../../crates/kernel/src/foreground/coordinator.rs), [crates/kernel/src/foreground/worker.rs](../../crates/kernel/src/foreground/worker.rs), [crates/kernel/src/gateway/data.rs](../../crates/kernel/src/gateway/data.rs), [crates/kernel/src/gateway/auth.rs](../../crates/kernel/src/gateway/auth.rs), [crates/kernel/src/gateway/control/timeline.rs](../../crates/kernel/src/gateway/control/timeline.rs), [crates/kernel/src/gateway/control/authorize.rs](../../crates/kernel/src/gateway/control/authorize.rs), [crates/kernel/src/gateway/extension/mod.rs](../../crates/kernel/src/gateway/extension/mod.rs), [crates/kernel/tests/integration/passive_tape_and_auth.rs](../../crates/kernel/tests/integration/passive_tape_and_auth.rs)
- Gateway, SDK, Memory & CLI integration: [crates/gateway/src/client/api/timeline.rs](../../crates/gateway/src/client/api/timeline.rs), [crates/gateway/tests/integration/signal_plane.rs](../../crates/gateway/tests/integration/signal_plane.rs), [crates/sdk/src/lib.rs](../../crates/sdk/src/lib.rs), [extensions/memory/src/handler.rs](../../extensions/memory/src/handler.rs), [extensions/memory/src/observer/mod.rs](../../extensions/memory/src/observer/mod.rs), [extensions/memory/tests/integration/warm_path.rs](../../extensions/memory/tests/integration/warm_path.rs), [apps/cli/src/cli/pair.rs](../../apps/cli/src/cli/pair.rs), [apps/cli/src/cli/signal.rs](../../apps/cli/src/cli/signal.rs), [apps/cli/tests/unit/env_and_cli.rs](../../apps/cli/tests/unit/env_and_cli.rs)
