# 0018 — Orthogonal `event.append` with Turn-Boundary Locking and First-Class `Signal::TokenRevoked`

## Status

Accepted
Class: architecture

## Context and Problem Statement

Two real-time external-plane workloads exposed two missing general microkernel primitives:

1. **Passive immutable tape persistence without LLM inference**: When an external low-latency engine (such as a native full-duplex OpenAI Realtime / Gemini Live voice session, a channel history importer, or a human-takeover browser/desktop Live View bridge) completes an interaction directly with the human, it must be able to persist user/assistant transcripts onto `Timeline::Channel(source_id)` and record completed factual context onto the singleton `Timeline::Foreground` (so Foreground stays coherent across surfaces and `om-ext-memory` extracts long-term memories) **without** triggering `timeline.submit`'s `BeforeInput` hook or waking Foreground to generate a duplicate reply.
2. **Millisecond-level downstream session eviction on token revocation**: External media/control routers (such as `om-ext-realtime` backed by LiveKit SFU) issue short-lived third-party session tokens (e.g. LiveKit Room JWTs) to authenticated O-Machine devices. When a compromised device token is revoked via `token.revoke`, `oms` immediately severs its own WebSocket connections, but third-party SFUs only validate JWTs on connect/reconnect unless notified to call `RemoveParticipant`. Least-privilege extensions cannot call operator-only `token.list` to poll or diff token state.

Both problems admit tempting band-aid shortcuts (`timeline.record` with a `mirror_to_foreground` flag and `Envelope { passive: true }`; or stuffing token changes into payload-less `RuntimeChanged`). We need durable, single-track microkernel designs that preserve strict abstraction boundaries.

## Decision Drivers

- **Orthogonal single responsibility**: Keep execution scheduling (`PriorityInbox`, `Envelope`, `run_turn`, `BotPool`) 100% separate from passive tape persistence (`EventStore`).
- **Single-writer tape safety**: Never interleave external Foreground appends between `Assistant(calls)` and `CapabilityResult`, and make re-entrant lock deadlocks impossible.
- **Zero SQLite schema migrations & zero partial-batch states**: Reuse the existing `EventStore` table and `EventKind` enum (`User`, `Assistant`, `CapabilityResult`) 1:1.
- **Honest signal semantics**: Never forge `Signal::TurnFinished` when no agent turn ran, and never leak bearer secrets or private transcripts to auth-only signal subscribers.
- **Zero-downtime rotation compatibility**: Let downstream session managers distinguish emergency revocation (`Revoked`) from graceful zero-downtime key rotation (`Rotated` with remaining active tokens).

## Considered Options

### Passive Tape Persistence

1. **Orthogonal single-event `event.append` (symmetric with `event.list`), Turn-boundary `foreground_tape_lock` + Foreground upcall re-entrancy guard, `SyscallScope::TimelineAppend`, and `Signal::EventAppended { standalone: true }`** (Chosen)
2. **Combined `timeline.record(entries, mirror_to_foreground: bool)` routing through `PriorityInbox` via `Envelope { passive: true }` and emitting synthetic `TurnFinished`**
3. **No passive write primitive; require external voice/session bridges to always wake Foreground via `timeline.submit(priority: Low)`**

### Auth Revocation Notification

1. **Dedicated `SignalTopic::Auth` (`SignalChannel::Fact`, `UpcallKind::Signal` only) emitting `Signal::TokenRevoked { token_id, source_id, reason, has_other_active_tokens }` from a single `Gateway` revocation funnel** (Chosen)
2. **Add `RuntimeChangeKind::Tokens` to payload-less `Signal::RuntimeChanged` and let extensions poll `token.list`**
3. **Rely solely on short JWT TTLs and periodic lease refresh without push revocation**

## Decision Outcome

Chosen options: **Passive Option 1** and **Auth Option 1**.

1. **Symmetric Tape Data API (`event.list` / `event.append`)**:
   - `timeline.{submit,cancel}` remains exclusively execution scheduling (wakes/aborts Foreground), while `event.{list,append}` owns pure tape reads and passive appends using the identical `timeline` selector (`"foreground"` or `"channel:<source_id>"`; `"bot:<id>"` rejected).
   - Each `event.append` call persists exactly one atomic `Event` (zero `EventStore` trait changes, zero schema migrations, zero partial-batch rollback ambiguity), pins `Part::Blob` references before append, enforces `SyscallScope::TimelineAppend` + owned-source scoping, allows `Assistant` (`interrupted` optional) only on `Channel`, and restricts `Foreground` to `User` facts stamped with unforgeable `[source: <id> (<kind>, recorded)]` headers and length-prefixed `<len>:<source_id>:<key>`-scoped idempotency keys.
   - `ForegroundDriver::step()` holds `foreground_tape_lock: Arc<tokio::sync::Mutex<()>>` solely across `execute_turn` (never while awaiting `inbox.wait_and_drain`). `Gateway::append_event("foreground")` rejects re-entrant calls from extensions inside active Foreground hooks or capabilities (direct or via `parent_call_id` `call_chain`) in `<1μs`, then awaits `foreground_tape_lock` cancellation-safely — leaving `PriorityInbox`, `Envelope`, `run_turn`, `PendingChannelInput`, and `BotPool` completely untouched.
   - `Signal::EventAppended` carries `standalone: bool` (`true` for `event.append`, omitted on wire when `false`), letting `om-ext-memory`'s `WarmObserver` arm its debounce timer immediately without faking `TurnFinished` or firing prematurely mid-turn.
2. **Unified `SignalTopic::Auth` + `Signal::TokenRevoked` Funnel**:
   - All six `TokenStore` invalidation paths (`revoke_token`, `revoke_memory_token`, immediate `rotate_token`, `put_token` overwrite, `set_memory_token` overwrite, and `purge_expired_tokens`) converge on `Gateway::finalize_revoked_tokens_sync`, evicting active sessions and publishing `Signal::TokenRevoked { token_id, source_id, reason, has_other_active_tokens }` on `SignalChannel::Fact`.
   - `SignalTopic::Auth` carries zero secrets and zero transcripts, so least-privilege extensions subscribe with `UpcallKind::Signal` alone (never requiring `SyscallScope::TimelineRead`).

## Pros and Cons of the Options

### Passive Option 1 (Chosen)
- **Good**: Zero coupling between `Channel` and `Foreground` (no `mirror_to_foreground` flag that breaks when appending raw turns to `Channel` and a digest to `Foreground`).
- **Good**: Zero pollution of shared `PriorityInbox`, `Envelope`, `run_turn`, or `BotPool`.
- **Good**: Mathematically deadlock-free via `active_foreground_upcalls` check + cancellation-safe lock wait; preserves atomic `(Assistant(calls), CapabilityResult)` ordering.
- **Bad**: Writing a 2-event `(User, Assistant)` exchange onto `Channel` uses 2 HTTP calls instead of 1 (negligible `<0.5ms` over local keep-alive and avoids partial-batch transactional complexity across storage backends).

### Passive Option 2 (`timeline.record` + `Envelope { passive: true }`)
- **Good**: Reuses `ForegroundDriver`'s existing inbox loop.
- **Bad**: Contaminates `Envelope`, `PriorityInbox`, `run_turn`, and `BotPool` with a "queued work that must not run" flag; `mirror_to_foreground` conflates two orthogonal streams; synthetic `TurnFinished` falsifies turn lifecycle telemetry.

### Passive Option 3 (`timeline.submit` only)
- **Good**: Zero kernel changes.
- **Bad**: Cannot record external `Assistant` utterances (or `interrupted: true` barge-in truncations) into `Timeline::Channel`, and forces an LLM turn even when strictly passive logging/importing is desired.

### Auth Option 1 (Chosen)
- **Good**: Millisecond-level downstream session eviction without exposing `token.list` or `TimelineRead` to media/bridge extensions.
- **Good**: `reason` + `has_other_active_tokens` prevents graceful `token.rotate` from dropping active calls while still kicking immediately on emergency `token.revoke`.
- **Good**: Single funnel in `Gateway` guarantees all 6 invalidation paths stay consistent forever.
- **Bad**: Adds one `SignalTopic::Auth` enum variant and `Signal::TokenRevoked` wire payload.

### Auth Option 2 (`RuntimeChangeKind::Tokens`)
- **Good**: Reuses `RuntimeChanged`.
- **Bad**: Useless to least-privilege extensions because they cannot call operator-only `token.list` to discover which token or `source_id` disappeared.

### Auth Option 3 (Short TTLs only)
- **Good**: Zero kernel changes.
- **Bad**: Leaves a 30–60s post-revocation exposure window for stolen devices watching live cameras or controlling remote browsers.

## Links

- Spec: [0019-passive-tape-append-and-auth-revocation-signals.md](../specs/0019-passive-tape-append-and-auth-revocation-signals.md)
- Related ADRs: [0005](0005-unified-runtime-and-bot-architecture.md), [0008](0008-extension-plane-and-hot-plug-architecture.md), [0011](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0015](0015-memory-extension-architecture.md), [0017](0017-symmetric-extension-authorization-and-external-sidecars.md)
