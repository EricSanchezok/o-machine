# Roamie

Roamie is O-Machine’s iOS and Android companion. Its [Rust library](core/src/lib.rs) owns the mobile conversation model. Production code uses the shared protocol and client SDK boundary. The [architecture decision](../../docs/decisions/0052-roamie-domain-boundary.md) explains the separation from the desktop host.

## Session integration

Supply a verified machine and channel, a fresh session generation and the host environment. Route observations to one [`ChatSession`](core/src/domain/mod.rs) in order. Keep the original session ID on every asynchronous completion. The [domain contract](../../docs/specs/0042-roamie-domain-contracts.md) and [reliability contract](../../docs/specs/0043-roamie-session-reliability.md) define the observable guarantees.

### Delivering a message

Allocate a unique local message ID once per submission. Preserve the ID and priority across attempts. An enqueue receipt describes the in-memory transition. The storage owner commits the intent and staged media before reporting durable acceptance. Resolve staged attachments before `prepare_delivery` and persist the attempt before transmitting the [prepared frame](core/src/contract/delivery.rs).

Route observations through `apply_data_frame`. Report local transport failures with the original attempt. A turn-zero gateway error lacks a request ID. Only an isolated non-retryable first-send validation refusal with no contrary evidence can reject the message. If `delivery_requires_reconnect()` is true, establish a new generation, reconcile channel history and retry uncertain intents with their original keys.

Use `discard_unsent_message` for a local discard and `interrupt_voice` for local speech. For remote work, [`prepare_cancellation`](core/src/domain/trajectory.rs) selects eligible active turns. Revalidate each target and session before calling the SDK Control method `timeline().cancel(None, Some(turn_id))`. A bare Data Plane cancel can affect other work. The trajectory remains active until the remote completion or a connection reset.

### Committing and restoring history

1. Call `prepare_history_page` with the original catch-up request cursor and ordered response. An anonymous replay can update the view through `apply_data_frame` but cannot establish a durable cursor.
2. Write every projected row and the next cursor in one channel-scoped transaction conditioned on the previous cursor. Drop the prepared page on rollback. Serialize this operation with session updates and pass the page to `apply_committed_page` only after success. If publication fails after commit, reload the committed state.
3. Restore pending deliveries and the cursor with `ChatSession::recover` under a fresh generation. The storage adapter owns schema versions, backups and migrations. `ChannelRecovery` is an exchange type independent of the SQLite representation.
4. Read the newest cached window or page backwards using an exclusive `before` event ID. Submit ascending [cached projections](core/src/contract/history.rs) to `hydrate_cached_history`. Under memory pressure, `trim_synchronized_history` releases recoverable rows while preserving outstanding work.

### Reading and speaking

Compare `version().projections` only within a session. Read `environment()`, `voice_snapshot()`, `avatar_intent()`, `history_progress()` and `active_trajectories()` independently. Borrow a window from `messages()` or `outbox_entries()` without cloning all rows. After a notification gap, `snapshot()` returns the full view. Pair its channel messages with `visible_pending_messages()` to avoid rendering a local echo twice.

Execute each [voice effect](core/src/contract/voice.rs) once and return native completions with the original operation ID. Transcripts and recordings return enqueue receipts. A hands-free turn may use [confirmed send evidence](../../docs/decisions/0053-roamie-reply-attribution.md) for an unquoted reply. Expire an unanswered wait using its local message ID. Only an explicit host policy can continue playback outside the foreground, and that playback cannot reopen the microphone.

## Boundaries

- [`core/src/contract`](core/src/contract/mod.rs) defines mobile values. [`core/src/domain`](core/src/domain/mod.rs) implements synchronous transitions. The host supplies [separate directories](core/src/layout.rs) and device facts.
- [`storage`](core/src/storage/mod.rs) and [`runtime`](core/src/runtime/mod.rs) reserve the adapter boundaries for SQLite, secure credentials, SDK connections, uploads and platform work. The domain runs without those adapters.
- [`ffi`](ffi/) reserves the UniFFI bridge for the app and OS extensions. [`mobile`](mobile/) contains the React Native and Expo host scaffold, including native audio and platform targets. [`scripts`](scripts/) holds the build and binding scaffolding.
- [Push delivery](../../extensions/push/README.md) is an optional service. The conversation model can run with neither notification permission nor a Signal connection.

## Local verification

Run these checks from `apps/roamie`. This Cargo workspace is independent of the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
```

The [unit suite](core/tests/unit/main.rs) exercises the model without I/O. The [delivery tests](core/tests/integration/chat_and_outbox.rs) use the real SDK, a loopback gateway and an isolated in-memory store. The [voice test](core/tests/integration/bots_and_voice.rs) runs Foreground with a scripted Oracle. No mobile device or provider credential is required.
