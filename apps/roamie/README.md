# Roamie

Roamie is O-Machine’s iOS and Android companion. Its [Rust library](core/src/lib.rs) owns the mobile conversation model. Production code uses the shared protocol and client SDK boundary. The [architecture decision](../../docs/decisions/0073-roamie-domain-boundary.md) explains the separation from the desktop host.

## Mobile runtime

Swift and Kotlin enter through the [native bridge](ffi/README.md). Rust hosts use [`RoamieRuntime`](core/src/runtime/mod.rs) directly. [ADR 0078](../../docs/decisions/0078-roamie-session-runtime.md) defines ownership and the [runtime contract](../../docs/specs/0046-roamie-runtime.md) covers suspension and delivery. [ADR 0079](../../docs/decisions/0079-roamie-recovery-ownership.md) defines [failure isolation](../../docs/specs/0047-roamie-runtime-recovery.md).

### Start and select a machine

1. Call `RoamieRuntime::open` inside a Tokio runtime with I/O and timers enabled. Keep that executor running through `shutdown`. Supply the resolved [storage roots](#opening-local-storage), a [native vault](#credentials-and-cleanup), current [host facts](core/src/runtime/lifecycle.rs), `RuntimeConfig` and a nonblocking audio sink. The sink runs on the storage worker. Post its request to the native audio queue and return immediately.
2. Call `pairings` to list known devices. For a new device call [`pair`](core/src/runtime/machine.rs) with the scanned URI, mobile platform and optional device label. A preview never authorizes a connection. Pairing redeems a single-use ticket, requires Data access and rejects extension identities. A ticket may already be consumed if native storage fails or the request is interrupted. Obtain a fresh ticket when redemption is uncertain.
3. Call `activate` for the selected pairing. The returned `SessionHandle` owns one generation. Activation verifies local credential availability and restores disk state. Online authentication and catch-up run asynchronously. A profile migrated from schema v3 needs `set_endpoints` once before activation. Endpoint changes take effect on the next connection.
4. Observe `subscribe().latest()` and subsequent `changed()` calls on the same subscription. Compare the version's session ID before comparing projection revisions. Use `current_session()` after a generation change. A `StaleSession` error invalidates the old handle and all its callbacks. Use `snapshot` for a full refresh after a gap.
5. Use `SessionHandle::end` to close the active session. To abandon an activation before a handle exists, call `cancel_pending_activation` with its pairing. It returns `false` if the pairing differs or the session is already open. Use `remove_pairing` to retire the device after resolving pending sends. Call `shutdown` before stopping the host executor.

The worker remembers a [pending selection](core/src/runtime/selection.rs) in memory when a local open or reload hits a locked vault or temporary storage contention. A failed `activate` still returns its error. Check `last_error` when `current_session()` returns `None`. A locked selection waits for `on_unlocked`.

The runtime applies the configured retry policy separately to local storage and network recovery. It retries temporary storage errors in the foreground even while offline. A successful local open restores that budget. Network recovery requires a foreground connection. Its budget resets after catch-up resolves any uncertain sends. After local retries run out, use an explicit `activate` to try again.

Monitor the status subscription for a fresh session and obtain its handle with `current_session()`. Choosing another pairing, cancelling the pending activation, retiring that pairing or shutting down clears the pending selection.

The SDK verifies a live machine challenge and pins the endpoint identity. For Control-capable tokens the runtime also compares the source and machine returned by `token.whoami`. Data-only tokens rely on the source assigned at redemption and the pairing's private vault slot. Never substitute a token from another source. A failed credential check, revocation or identity mismatch on Data, Signal, Control or media requests stops both connections and automatic recovery for the current session. A denied optional request leaves chat available. In particular, a service can reject a consumed receipt or refuse one operation over an authenticated Control connection. The mobile service clients preserve the difference between that reply and a gateway authentication failure.

### Cold start and drafts

Use `launch_pairing` after opening the worker. A successful local activation remembers its pairing instance. Authentication failure and removal forget that selection. An empty selection requires an explicit choice. A weak network never selects a different machine. See [phone entry paths](mobile/README.md#enter-and-return).

Use `RoamieRuntime::open_composition` and `save_composition` with the active pairing instance and the selected Bot ID or `None` for the paired channel. Local [drafts](core/src/storage/composition.rs) survive a transport restart. The worker checks pairing identity, authentication and access before each edit. Keep submissions bound to the visible session generation. Serialize saves, keep the returned revision and flush outstanding edits before send. The key changes on every save. On a stale revision, reopen the editor before applying another edit. Text and the main channel's quote survive restart. Temporary file selections belong to the native host until submission.

Use `enqueue_composition` to retire a main draft and stage its exact attachments in the same transaction. Pass the local files in order and the selected [history references](core/src/contract/attachments.rs) in ascending draft position. Each position is zero-based in the final mixed draft. The store checks the confirmed event, part and content address against this pairing before inserting the original attachment metadata. A stale selection rolls back the entire submission. Independent voice messages keep the editor intact. Use `SessionHandle::send_bot_composition` to persist a confirmed Bot instruction before dispatch. Pass the exact Bot ID, the flushed revision and the uploads. Waiting for this submission on reopen prevents a second editor from loading a draft while the first is sending. If the receipt is missing, reopen the locked composition and retry with no additional uploads. An explicit `release_composition` discards the local retry, with no effect on remote work.

### Follow one conversation on the device

The [progress runtime](core/src/runtime/progress.rs) binds one explicit choice to a pairing and optional Bot. The same installation can switch between machines without changing that choice. A new choice replaces the old random reference. The host shows the last confirmed time, treats an absent Bot as unknown, and never derives success from the end of a turn. The choice expires after eight hours. Stopping presentation works offline.

[Migration 6](core/src/storage/migrations/sql/0006_progress.sql) adds a private row with a cascading foreign key. Replacing a pin requires the expected previous reference. A tap verifies it around live authentication, checks original permissions and an exact Bot ID if applicable, then uses the same guarded selection as a verified push. The system entry cannot send, stop, register a push address or supply a machine URL. Foreground-only speech remains independent.

### Deliver and observe

Pass a stable local message ID to [`enqueue`](core/src/runtime/chat.rs). Its receipt confirms the local commit. The worker requests history from the durable cursor, uploads staged content and sends queued messages in insertion order. A retry preserves the original key. Isolated refusals remain visible for `discard_unsent`. On an interrupted write, refresh the session and check that ID before resubmission.

Use `history.earlier_page` to read [cached history](core/src/storage/history_repo.rs). If present, pass its exclusive `before` boundary to `load_earlier`. A page with no upper bound restores the newest committed window after a complete eviction. An absent page means there is nothing to request. The oldest loaded event may be an isolated row retained for playback or delivery. Only pages adjacent to the continuous tail can move the boundary. Loading a page leaves the network cursor and playback eligibility unchanged.

Control access enables [attachments and media](#conversation-and-media). Supply exactly the staged parts of each new message. A failed upload preserves its staged bytes. Other parts can upload and retry independently. The ordered queue waits for earlier unresolved parts.

Observe `upload_revision` within each generation. `upload_error` identifies the first failure in send order. Use `upload_failures()` to read all waiting or blocked parts in message and draft order. Each [attachment](core/src/runtime/uploads.rs) has a separate retry budget for that generation. Use `retry_upload(id)` to reset one failed part or `retry_uploads()` to reset all failures. A single retry returns `false` for an ID with no outstanding failure. Both calls leave running requests alone.

A separate [Signal subscription](core/src/runtime/bot/mod.rs) refreshes Bot activity on connection. The first change or lag report starts a fixed 100 ms window. Further changes during that window share the refresh. Read `bot_activity` after `bot_revision` changes. [Control queries](core/src/runtime/control.rs) expose service discovery, model choices and context occupancy. `cancel_turn` accepts one eligible trajectory and leaves completion to the Data stream.

The [connection limits](../../docs/decisions/0060-roamie-runtime-capacity.md) allow four concurrent interactive requests, four network downloads and two cancellation requests. `cancel_turn` and Bot `stop` share the reserved cancellation slots. Saturating one class returns `AtCapacity` for that class. Cache hits need no network slot.

Dispatch [audio callbacks](core/src/runtime/voice.rs) with the original handle and operation ID. Use `submit_transcript` or `submit_recording` for the result. An audio request is a one-shot effect. Never replay it from a snapshot. An unanswered hands-free reply wait expires without starting another recording. A recoverable failure of the current recognition or playback may return a still-eligible hands-free session to listening. Follow the [native capture contract](ffi/README.md) for sample time, tentative pauses and the recording limit.

### Bot management and execution

Follow the [Bot contract](../../docs/specs/0049-roamie-bot-threads.md) and [ADR 0059](../../docs/decisions/0059-roamie-bot-threads.md). Bot operations require Control access. The roster snapshot remains available offline to an authenticated session. Opening a thread and issuing commands require a connection.

#### Find and follow a Bot

Use [`query_bots`](core/src/runtime/bot/commands.rs) for search, label filters or archived entries. Set a limit of 1–200 and reuse the returned cursor with the same filters. Use `spawn_bot` for an idle specialist with the gateway defaults. After a lost creation response, consult the directory before attempting another creation.

Call [`open_bot`](core/src/runtime/bot/thread.rs) with the canonical roster or directory ID. Read `snapshot()` and await `changed()` for subsequent views. Clones share one subscription and have independent notification cursors. Opening another thread invalidates every prior handle, even when reopening the same Bot. Dropping the last handle releases the subscription. After a session change, reopen the intended Bot through the new session.

The [focused subscription](core/src/runtime/bot/stream.rs) filters events, turns, lifecycle changes and stream frames. Text and thinking updates share a fixed 33 ms window. Milestones flush pending changes. A connecting or reconnecting view can show a cached window. The session keeps up to three recently retired windows in memory, without previews. Its SQLite roster contains no thread history. After a Signal gap the client reloads the latest committed window. A terminal view error requires an explicit reopen.

#### Present execution

Use [`BotTimeline::rows()`](core/src/domain/bot/rows.rs) for chronological messages and collapsible process blocks. Distinguish inputs from this phone, other sources, the foreground, other Bots and extensions. An extension input is collapsed initially and can be read in full. Derive its origin from the authenticated extension identifier even if someone copies the same text into a normal message. Keep `preview()` separate. Its text is capped at 16 KiB on a UTF-8 boundary, and it retains at most 64 live capability entries. Check `truncated` before presenting a preview as complete. A capability can have an unknown outcome or lack its call at the edge of a window. A result event ID confirms a committed result. Thinking markers contain no reasoning text.

The live window follows `RuntimeConfig.history_window`. Hold a snapshot and use `load_earlier` to extend its timeline by 1–1000 events per request. Render the joined rows again to associate results with calls from earlier pages. Release that browsing copy to return to the live window. Use the existing [media operations](#conversation-and-media) for visible blobs, which can expire on the server.

#### Intervene

For a [confirmed share](../../docs/decisions/0072-roamie-confirmed-bot-delivery.md), upload on the original session with `upload_bot_attachment` and send with `send_bot_share`. Keep the same share ID for the same payload and never reuse it for another share. This leaves editors and the active subscription untouched.

For work that should end when a view exits, prepare a `MessageDraft` with text or uploaded attachments. Pass a [`MediaUpload`](core/src/runtime/media_upload.rs) to `BotThread::upload_attachment` online. Use `MediaUpload::new` for an existing buffer or `MediaUpload::from_reader` for a finite file of known length. Supply a concrete MIME type and an optional name. No channel delivery IDs are needed. Keep the source available until a verified receipt arrives. An explicit retry needs a fresh reader.

Call `prepare_instruction` once per user action and submit it with `send_instruction`. A normal follow-up waits for a step boundary. An urgent one can preempt the current step. An accepted receipt describes inbox delivery and can precede the persisted input.

Keep the original prepared instruction in memory for an explicit retry on the same machine, source and Bot. A fresh preparation creates a distinct request even with identical content. Bot commands bypass the channel outbox and receive no automatic replay.

Use `rename` for the handle, `stop` to request cancellation of work active at server dispatch and a new instruction to wake a stopped Bot. Reserve `close_permanently` for explicit archival. Closing the screen only releases the local handle.

### Conversation and media

[ADR 0058](../../docs/decisions/0058-roamie-conversation-and-media.md) describes the ownership of [views and media](../../docs/specs/0048-roamie-conversation-media.md).

#### Render the paired channel

Use [`SessionSnapshot::conversation_rows`](core/src/contract/chat.rs) for one ordered view of channel events followed by pending sends. A local echo replaces the pending row even before its acknowledgment arrives. Each row borrows its content and matching trajectories. Key turns by `turn_id` since several triggers can refer to the same turn. Keep `active_trajectories` available for inputs outside the window. Use `can_cancel_turn` for button availability and `cancel_turn` for dispatch.

The [trajectory tracker](core/src/domain/trajectory.rs) shows the first 64 distinct capability steps for each current attempt in first-observed order. A staged result can still be discarded. `steps_truncated` flags omitted evidence. Rebasing clears those steps. Shared turns hide step detail. Completion retires the turn. These phases carry no arguments, call IDs or output text.

Pass the original `MessageReference` in `SendMessageInput.reply_to`. Use a row's loaded quote when available. For a missing target, [`quoted_message`](core/src/runtime/channels.rs) checks the current window and local history. A gap ahead of the durable cursor can require an online Control lookup. Missing synchronized targets return `None`. A lookup leaves the window and cursor intact.

For an explicit read of another device, call `other_channels` and pass a returned entry to `read_only_page`. Start with `None` and a limit of 1 through 1000. Continue with `next_before` until it is absent. Keep the returned channel identity with its messages and discard the view on a session change. Other channels require Control access. They have no local delivery keys and never feed the paired conversation, speech or cancellation.

#### Interactive answers

[Interactive answers](../../extensions/ui/README.md) open in the visible conversation on a Control-enabled pairing. Roamie renders native controls in the main channel and Bot thread. A prepared card can work through network loss. Local choices are stored in the pairing database. Continue adds text to the current draft and leaves it editable. Reviewing a task requires a live connection.

#### Compose and transfer attachments

Select up to eight attachments in a new draft, counting both uploads and references to synchronized history. Pass original files directly to `enqueue`. For a photo, first call [`prepare_photo`](core/src/runtime/images.rs) and enqueue its returned attachment with the original local IDs. The runtime serializes decoding off the executor thread. JPEG, PNG and WebP stills can be reduced toward 1 MiB and a 2048 pixel long edge. A smaller result preserves orientation, retains transparency with PNG and updates the MIME type and filename. A converted photo with an empty filename stem uses `photo` as the stem. An absent name stays absent. Animations, unsupported formats, uncertain decodes and unhelpful conversions keep their bytes. Inputs above 20 MiB bypass conversion. The upload limit still applies. Original bytes can contain location metadata.

Camera HEIC, HEIF and AVIF stills can be [previewed independently of upload optimization](../../docs/decisions/0098-still-image-compatibility.md). These uploads retain their original bytes. Draft previews and the native compatibility decoder accept private files up to 20 MiB. A verified cached original can fill either display size offline. If local decoding exceeds the device budget, an online view can still request a rendition from the paired machine.

Use `SessionHandle::snapshot_with_attachment_metadata` to display unsent files. The worker supplies names, media types and byte counts at the same revision as the message. Match both the message and attachment ID. A restart reads these fields alongside the existing outbox membership check without materializing file content.

Observe `RuntimeStatus.upload_progress` for running staged parts. Associate each update with the session, `UploadId` and attempt. Counts measure bytes entering the SDK request body. Endpoint failover can restart the count. Only a validated receipt resolves the part.

[Upload scheduling](core/src/runtime/blob.rs) shares `RuntimeConfig.concurrent_uploads` (1–4) and `upload_memory_budget_bytes` across channel and Bot uploads. The default byte budget fits one maximum-size blob. A larger permitted body runs alone on hosts with smaller budgets. Staged parts wait for space in draft order. An earlier part that fits can retry while a later one waits. Direct Bot uploads return `AtCapacity` before reading a deferred source. Capacity returns when the last owner finishes, including a blocking read still running after cancellation. Allow separate headroom for host buffers, decoding, SQLite and network overhead.

Use [`media`](core/src/runtime/downloads.rs) for a complete, cacheable buffer with offline reads. Mobile viewers use `stream_viewer_original` to read or cache a verified file up to 8 MiB and stream larger files without allocating a full buffer. A verified photo upload within the same limit can seed that cache.

Use `cached_photo_thumbnail` for cache-only reads. A [visible conversation row](../../docs/decisions/0088-roamie-conversation-previews.md) uses `visible_photo_thumbnail` and a visible library tile uses `derived_photo_thumbnail`. If the selected photo has no cached thumbnail, the viewer uses the same preview-only request while the larger rendition loads. Adjacent pages always stay cache-only. Both [negotiate a thumbnail](../../docs/decisions/0090-blob-previews.md) up to 384 pixels. Only the conversation row can automatically read a nonempty JPEG, PNG or WebP original up to 8 MiB on a legacy server. The selected image requests `viewer_photo_preview` up to 1280 pixels. If unavailable, the native viewer can open the original. Separate cache keys share the pairing budget and eviction order. Exports always use the original.

Use `SessionHandle::attachments` to read the [paired library](../../docs/decisions/0091-conversation-attachment-library.md) independently of the in-memory conversation. Request 1–100 attachments. Pass the last page's `next` as `after` with the same filter. The screen action requests 36 items per page. Results are newest message first and retain part order within an album. Search accepts up to 256 characters. A legacy store indexes up to 64 messages per worker visit. Reading the list requires an authenticated pairing and works offline.

Use the selected pairing's instance ID for `RoamieRuntime::media_cache_bytes` and `RoamieRuntime::clear_media_cache`. This lets a local confirmation survive transport recovery. A changed pairing invalidates the operation. Measure payload bytes separately from SQLite overhead, temporary viewer files and staged uploads. Clearing the cache preserves the outbox.

For direct network consumption, `stream_media` supplies consecutive borrowed blocks with offsets and total size. The SDK resumes interrupted reads from the last delivered offset and verifies the complete content address. Keep the callback short. Return an I/O error to stop. Commit temporary output only after the method succeeds, including its final content check. Discard partial output after cancellation, an error or a generation change.

For a native player, request a [`media_link`](core/src/runtime/media_link.rs) and use `current_url` on demand. While the player is visible, await `renewed_url` in a loop to replace the URL before expiration. Drop the wait when hidden. Use `refresh` for an early refusal.

The [verified server clock](../../docs/decisions/0061-roamie-server-time.md) drives renewal. `expires_at_ms()` reports server Unix milliseconds. Avoid comparing it with the device clock. Stop on an error and resolve it before retrying. Never log the URL, persist it, send it to JavaScript or attach a bearer to it. Clear the renderer on session loss.

### Device location

Run one [location task](core/src/runtime/location.rs) per native runtime. It follows the active pairing, checks the supervised [Location service](../../extensions/location/README.md) and samples on foreground use or after a send, at most once per two minutes within that connection. A send only marks a refresh for the next watch. One dedicated request slot keeps a waiting phone from occupying an interactive query slot. The native callback and coordinates stay outside the presentation bridge.

### Lifecycle

Call `update_host` whenever application, network or device facts change. Inactive can preserve a transient interruption. Background or offline stops network tasks. The next foreground connection rereads the vault and durable queue under a fresh generation. Use `on_network_path_changed` when a route changes without an offline interval. Use `on_unlocked` to retry deferred credential cleanup and reopen a selected pairing blocked on a locked vault. A successful unlock can restore local access while offline.

Use `load_earlier` with the exclusive oldest loaded event ID. Use `on_memory_warning` to trim recoverable rows. The worker attempts cleanup at startup and schedules [space reclamation](#cache-and-maintenance) during idle periods. `maintain_storage` runs an explicit pass and returns the remaining free pages. Inspect `maintenance_error` independently of delivery.

## Lower-level session integration

Supply a verified machine and channel, a fresh session generation and the host environment. Route observations to one [`ChatSession`](core/src/domain/mod.rs) in order through a [`StoredSession`](core/src/storage/session.rs). Keep the original session ID on every asynchronous completion. The [domain contract](../../docs/specs/0053-roamie-domain-contracts.md) and [reliability contract](../../docs/specs/0054-roamie-session-reliability.md) define the observable guarantees.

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

Use `history` with an exclusive `before` event ID to page backwards. Pass the ascending result to `hydrate_cached_history` through `transition`. Under memory pressure, `trim_synchronized_history` releases recoverable rows. The [storage contract](../../docs/specs/0044-roamie-local-storage.md) and [ADR 0075](../../docs/decisions/0075-roamie-local-storage.md) define recovery and persistence ownership.

### Cache and maintenance

Place [downloaded media](core/src/storage/media_cache.rs) in the shared cache root. Use the same resolved data and cache roots in every process. The [cache database](core/src/storage/media_database.rs) opens on demand. System eviction or a confirmed corrupt cache permits a fresh download. A busy repair, inaccessible root, foreign database or newer schema returns a typed error. Keep offline messages available on cache failure.

Pass a per-pairing byte budget to `cache_media`. Each insertion evicts the oldest writes first. `clear_media_cache` releases only downloaded media for that pairing. Pairing removal records pending media deletion before releasing the durable transaction. Cache accounting and deletion can use either supported cache schema directly. If a disk journal cannot fit, deletion retries one entry per transaction with a connection-local memory journal in the disposable cache. An interruption can require cache recovery. The durable database retains its normal journal and the retirement record. Call `retry_media_cleanup` at startup. Removal and new downloads also attempt this cleanup. [ADR 0077](../../docs/decisions/0077-roamie-disposable-media.md) and the [isolation contract](../../docs/specs/0045-roamie-storage-isolation.md) define the split.

Before upgrading, the store snapshots the complete durable database. A v2 snapshot can include downloads. The v3 migration discards those cache rows and retains pending uploads. Snapshots can retain data from removed pairings. The host owns backup retention and explicit recovery. Never reset a corrupt durable database automatically.

Schedule `reclaim_unused_space` on an idle worker with sufficient free space. The first maintenance pass on a legacy database may require a full SQLite rewrite. New databases and converted databases release at most 256 free pages per call. The result counts remaining free pages. Active readers can delay physical space recovery.

### Credentials and cleanup

Construct the native [UniFFI callback](ffi/src/callbacks.rs) with [KeychainSecretVault](mobile/modules/roamie-core-bridge/ios/KeychainSecretVault.swift) or [AndroidSecretVault](mobile/modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/AndroidSecretVault.kt). Keep the host callback and credential bytes out of JavaScript. The app alone holds Keychain credentials. The iOS extensions can read display preferences, minimal progress and the expiring share inbox in the app group. Android uses a per-slot Keystore key and an authenticated file under the credential-protected no-backup directory. On Android 7 and later, the host checks [user unlock state](https://developer.android.com/privacy-and-security/direct-boot) before resolving that directory. API 23 uses its private storage directly. A normal screen lock after first unlock can still allow access.

Use `read_credential` and `set_credential` with an explicit credential kind. Reads check the pairing on both sides of a native call without holding a SQLite transaction. Writes serialize with removal. Keep the synchronous callbacks short and never reenter the storage worker. A missing bearer requires authentication. Retry a locked vault after unlock. Never create plaintext fallback credentials.

Schema v7 persists [terminal pairing decisions](../../docs/decisions/0069-roamie-pairing-access.md). A closed pairing loses the launch selection, progress reference and credentials. Its directory row can report the remaining outbox count. The old instance can never reopen. Offline access on other pairings is unchanged. This policy starts at the first observed denial on v7. Older backups cannot record a later revocation.

Drop the session to end local interaction. Use `remove_pairing` to delete the active database records after resolving pending sends. Call `retry_credential_cleanup` on launch and after unlock, including when removal reports `CredentialsPending`.

### Reading and speaking

Compare `version().projections` only within a session. Read `environment()`, `voice_snapshot()`, `avatar_intent()`, `history_progress()` and `active_trajectories()` independently. Borrow a window from `messages()` or `outbox_entries()` without cloning all rows. After a notification gap, `snapshot()` returns the full view. Use the [conversation view](#render-the-paired-channel) to reconcile pending messages with live echoes.

Resolve [Speech](../../extensions/speech/README.md) from the session's Control directory before starting an operation. Inspect each direction separately. [Shared preferences](core/src/runtime/speech/settings.rs) compare the active and saved revisions and restrict phone edits to the advertised controls. [The runtime integration suite](core/tests/integration/runtime/speech/mod.rs) exercises that path through a supervised configuration and live gateway.

For playback, call `prepare_reading` with the selected namespace and active operation. The runtime negotiates [progressive synthesis](../../extensions/speech/README.md#progressive-playback) from the service catalog. The [phrase planner](core/src/runtime/speech/phrases.rs) preserves natural phrases for progressive services and offers an earlier first clause for services that return a complete part. Pull one wave at a time. Only a still-current playback may receive the result.

Execute each [voice effect](core/src/contract/voice.rs) once and return native completions with the original operation ID. Transcripts and recordings return enqueue receipts. A hands-free turn may use [confirmed send evidence](../../docs/decisions/0074-roamie-reply-attribution.md) for an unquoted reply. Expire an unanswered wait using its local message ID. Only an explicit host policy can continue playback outside the foreground, and that playback cannot reopen the microphone.

## Notification enrollment and navigation

Both native hosts use the same [notification runtime](core/src/runtime/push/mod.rs). Supply trusted relay origins from the signed distribution and list compatible instances with `push_directory`. Only offer enrollment for a matching origin and the current user's selected service. A Data-only pairing remains usable without reminders. Local status and removal work without a live Control request.

The phone retains separate administrator, send and receipt keys per route in the pairing's protected push slot. It writes pending proof before contacting the relay. A new address or language requires verification. A confirmed grant can finish registration after a restart. The active route remains available until the replacement is proven. Update preferences on the active registration. Only explicitly followed Bots are eligible for alerts.

The runtime monitors authenticated foreground sessions with a working Data connection. It releases the previous visibility lease on backgrounding or switching. A lease also expires when a process disappears. The [broker](../../extensions/push/README.md) owns quiet hours, alert eligibility, event deduplication and receipt consumption.

A background receiver can use `recognizes_notification` with a local opted-in instance ID to authorize neutral presentation only. On tap, `accept_notification` opens the receipt, checks the machine and source using fresh credentials and the signed server clock, consumes the receipt on the original service, and reads the authoritative reply or Bot. A concurrent manual selection wins. Challenge callbacks can finish enrollment without navigating. Neither operation starts voice or sends a message.

## Boundaries

- [`core/src/contract`](core/src/contract/mod.rs) defines mobile values. [`core/src/domain`](core/src/domain/mod.rs) implements synchronous transitions. The host supplies [separate directories](core/src/layout.rs) and device facts.
- [`storage`](core/src/storage/mod.rs) owns durable local state. [`runtime`](core/src/runtime/mod.rs) owns SDK connections, uploads and platform scheduling. The domain runs without those adapters.
- [`ffi`](ffi/README.md) owns the native executor, scoped handles and Swift and Kotlin type mappings. [`mobile`](mobile/) contains the React Native screens and Expo platform adapters. The native host supplies the vault and audio queue. [`scripts`](scripts/) builds the Rust library and generates both bindings.
- [Push delivery](../../extensions/push/README.md) is an optional service. The conversation model can run with neither notification permission nor a Signal connection.

## Local verification

Run these checks from `apps/roamie`. This Cargo workspace is independent of the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
```

The [unit suite](core/tests/unit/main.rs) exercises the model without I/O. The [delivery tests](core/tests/integration/runtime/delivery.rs) use the real SDK, an isolated loopback gateway and a temporary mobile database. The [storage suite](core/tests/integration/local_storage/mod.rs) uses isolated files and an injected vault. The [voice test](core/tests/integration/runtime/voice.rs) runs Foreground with a scripted Oracle. The [runtime tests](core/tests/integration/runtime/mod.rs) cover the public worker API and the [pairing suite](core/tests/integration/pairing_and_session.rs) redeems single-use tickets. No mobile device or provider credential is required.

Run the [native binding checks](ffi/README.md#native-verification), compile the platform vaults against those bindings and run the [unlock tests](mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/CredentialDirectoryTest.kt) and [JVM envelope tests](mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/CredentialEnvelopeTest.kt). A signed app and extension must still verify shared access, locked-device behavior, rotation and deletion using disposable credentials on both platforms.
