# Roamie

Roamie is O-Machine’s iOS and Android companion. Its [Rust library](core/src/lib.rs) owns the mobile conversation model. Production code uses the shared protocol and client SDK boundary. The [architecture decision](../../docs/decisions/0052-roamie-domain-boundary.md) explains the separation from the desktop host.

## Session integration

Supply a verified machine and channel, a fresh session generation and the host environment. Route observations to one [`ChatSession`](core/src/domain/mod.rs) in order through a [`StoredSession`](core/src/storage/session.rs). Keep the original session ID on every asynchronous completion. The [domain contract](../../docs/specs/0042-roamie-domain-contracts.md) and [reliability contract](../../docs/specs/0043-roamie-session-reliability.md) define the observable guarantees.

### Opening local storage

Use one [`LocalStore`](core/src/storage/database.rs) per worker and run blocking operations off the UI thread. Pass `RoamieLayout` private, resolved roots in the shared app container. Apply device file protection and exclude the durable directory from cloud backup. The SQLite database and migration backups contain readable conversation data and staged media. The native vault protects credentials separately.

Call `register_pairing` only after verifying identity. Use `pairings` to recover handles after launch. Each handle belongs to a single incarnation of the machine and channel. On `PairingRemoved`, discard the handle and its outstanding work. An empty history or absent cache item belongs to a valid pairing. Read the credential independently. Call `restore_session` with a fresh authenticated generation and a newest-window size from 1 through 1000. Interrupted sends become uncertain. The host decides when to reconnect and reconcile.

Run one pure domain operation inside `transition`. Return its result to the caller and perform effects only after success. If a failed transaction invalidates the working copy, `StoredSession::chat` returns `ReloadRequired`. Restore from disk before accepting another operation. A competing writer can require the same recovery. Keep a new generation on reload so earlier callbacks expire.

### Delivering a message

Allocate a unique local message ID once per submission. Preserve the ID and priority across attempts. Use `transition_with_media` to enqueue a draft or submit recorded audio with exactly its staged bytes. Empty or oversized content, invalid or wildcard media types and duplicate attachment IDs within a message fail before the operation runs. Supply a concrete MIME type and a distinct attachment ID for each part. The [outbox](core/src/storage/outbox_repo.rs) verifies exact ownership in the transaction and owns the bytes until upload resolution or a valid discard. Load one attachment with `staged_attachment` and report the uploaded blob through `transition`. Each local attachment and cached object is bounded by the protocol default upload size.

```rust
let receipt = store.transition(&mut session, |chat| chat.enqueue_message(input, &id))?;
let delivery = store.transition(&mut session, |chat| {
    chat.prepare_delivery(receipt.local_message_id, &id)
})?;
transport.send_frame(&delivery.frame).await?;
```

Route observations through `apply_data_frame`. Report local transport failures with the original attempt. A turn-zero gateway error lacks a request ID. Only an isolated non-retryable first-send validation refusal with no contrary evidence can reject the message. If `delivery_requires_reconnect()` is true, establish a new generation, reconcile channel history and retry uncertain intents with their original keys.

Use `discard_unsent_message` for a local discard and `interrupt_voice` for local speech. For remote work, [`prepare_cancellation`](core/src/domain/trajectory.rs) selects eligible active turns. Revalidate each target and session before calling the SDK Control method `timeline().cancel(None, Some(turn_id))`. A bare Data Plane cancel can affect other work. The trajectory remains active until the remote completion or a connection reset.

### Committing and restoring history

Use `commit_history_page` for an ordered response to a specific catch-up request. Pass the request cursor, events, continuation flag and original session ID. The [history transaction](core/src/storage/session.rs) commits rows, outbox changes and cursor together before publication. A live echo can survive restart above the cursor. An unsolicited replay never advances the cursor.

Use `history` with an exclusive `before` event ID to page backwards. Pass the ascending result to `hydrate_cached_history` through `transition`. Under memory pressure, `trim_synchronized_history` releases recoverable rows. The [storage contract](../../docs/specs/0044-roamie-local-storage.md) and [ADR 0054](../../docs/decisions/0054-roamie-local-storage.md) define recovery and persistence ownership.

### Cache and maintenance

Place [downloaded media](core/src/storage/media_cache.rs) in the shared cache root. Use the same resolved data and cache roots in every process. The [cache database](core/src/storage/media_database.rs) opens on demand. System eviction or a confirmed corrupt cache permits a fresh download. A busy repair, inaccessible root, foreign database or newer schema returns a typed error. Keep offline messages available on cache failure.

Pass a per-pairing byte budget to `cache_media`. Each insertion evicts the oldest writes first. `clear_media_cache` releases only downloaded media for that pairing. Pairing removal records pending media deletion before releasing the durable transaction. Call `retry_media_cleanup` at startup. Removal and new downloads also attempt this cleanup. [ADR 0055](../../docs/decisions/0055-roamie-disposable-media.md) and the [isolation contract](../../docs/specs/0045-roamie-storage-isolation.md) define the split.

Before upgrading, the store snapshots the complete durable database. A v2 snapshot can include downloads. The v3 migration discards those cache rows and retains pending uploads. Snapshots can retain data from removed pairings. The host owns backup retention and explicit recovery. Never reset a corrupt durable database automatically.

Schedule `reclaim_unused_space` on an idle worker with sufficient free space. The first maintenance pass on a legacy database may require a full SQLite rewrite. New databases and converted databases release at most 256 free pages per call. The result counts remaining free pages. Active readers can delay physical space recovery.

### Credentials and cleanup

Construct the native [UniFFI callback](ffi/src/callbacks.rs) with [KeychainSecretVault](mobile/modules/roamie-core-bridge/ios/KeychainSecretVault.swift) or [AndroidSecretVault](mobile/modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/AndroidSecretVault.kt). Keep the host callback and credential bytes out of JavaScript. Supply a common Keychain access group when sharing items with entitled iOS extensions. Android uses a per-slot Keystore key and an authenticated file under the credential-protected no-backup directory. On Android 7 and later, the host checks [user unlock state](https://developer.android.com/privacy-and-security/direct-boot) before resolving that directory. API 23 uses its private storage directly. A normal screen lock after first unlock can still allow access.

Use `read_credential` and `set_credential` with an explicit credential kind. Reads check the pairing on both sides of a native call without holding a SQLite transaction. Writes serialize with removal. Keep the synchronous callbacks short and never reenter the storage worker. A missing bearer requires authentication. Retry a locked vault after unlock. Never create plaintext fallback credentials.

Drop the session to end local interaction. Use `remove_pairing` to delete the active database records after resolving pending sends. Call `retry_credential_cleanup` on launch and after unlock, including when removal reports `CredentialsPending`.

### Reading and speaking

Compare `version().projections` only within a session. Read `environment()`, `voice_snapshot()`, `avatar_intent()`, `history_progress()` and `active_trajectories()` independently. Borrow a window from `messages()` or `outbox_entries()` without cloning all rows. After a notification gap, `snapshot()` returns the full view. Pair its channel messages with `visible_pending_messages()` to avoid rendering a local echo twice.

Execute each [voice effect](core/src/contract/voice.rs) once and return native completions with the original operation ID. Transcripts and recordings return enqueue receipts. A hands-free turn may use [confirmed send evidence](../../docs/decisions/0053-roamie-reply-attribution.md) for an unquoted reply. Expire an unanswered wait using its local message ID. Only an explicit host policy can continue playback outside the foreground, and that playback cannot reopen the microphone.

## Boundaries

- [`core/src/contract`](core/src/contract/mod.rs) defines mobile values. [`core/src/domain`](core/src/domain/mod.rs) implements synchronous transitions. The host supplies [separate directories](core/src/layout.rs) and device facts.
- [`storage`](core/src/storage/mod.rs) owns durable local state. [`runtime`](core/src/runtime/mod.rs) reserves SDK connections, uploads and platform scheduling. The domain runs without those adapters.
- [`ffi`](ffi/) provides the credential callback. Session bindings and the host runtime remain separate integration work. [`mobile`](mobile/) contains the React Native and Expo host scaffold, including native audio and platform targets. [`scripts`](scripts/) holds the build and binding scaffolding.
- [Push delivery](../../extensions/push/README.md) is an optional service. The conversation model can run with neither notification permission nor a Signal connection.

## Local verification

Run these checks from `apps/roamie`. This Cargo workspace is independent of the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
```

The [unit suite](core/tests/unit/main.rs) exercises the model without I/O. The [delivery tests](core/tests/integration/chat_and_outbox.rs) use the real SDK, an isolated loopback gateway and a temporary mobile database. The [storage suite](core/tests/integration/local_storage/mod.rs) uses isolated files and an injected vault. The [voice test](core/tests/integration/bots_and_voice.rs) runs Foreground with a scripted Oracle. No mobile device or provider credential is required.

For native verification, generate Swift and Kotlin bindings from the mobile dynamic library with the matching [UniFFI](https://mozilla.github.io/uniffi-rs/latest/types/callback_interfaces.html) version. Compile both adapters against those bindings and run the [unlock tests](mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/CredentialDirectoryTest.kt) and [JVM envelope tests](mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/CredentialEnvelopeTest.kt). A signed app and extension must still verify shared access, locked-device behavior, rotation and deletion using disposable credentials on both platforms.
