# Roamie native bindings

Swift and Kotlin call the [mobile runtime](../README.md#mobile-runtime) through [UniFFI](../scripts/bindgen/Cargo.toml). The native library and generated sources form one app-private build unit. [ADR 0062](../../../docs/decisions/0062-roamie-native-bindings.md) covers ownership. The names below use Rust spelling. The [Swift](tests/native/Smoke.swift) and [Kotlin](tests/native/Smoke.kt) hosts show the generated spellings.

## Runtime ownership

- Resolve the existing private container to its real path before appending the three separate [storage roots](../README.md#opening-local-storage). SQLite rejects symlink ancestors. Use `realpath` on Apple platforms when a Foundation URL uses the `/var` alias.
- On Android, [initialize the verifier](#android) in each process before opening the runtime. Create a `NativeSecretVault` around the [platform vault](../README.md#credentials-and-cleanup). Call `RoamieRuntimeHandle.open` with the directories, vault, current `HostState`, `default_runtime_config()` and an `AudioSink`. The bridge drives Tokio. Retain the runtime for the worker's lifetime.
- `preview_pairing` reads the machine ID and expiry without network access. `pair` redeems the ticket. Keep the URI native and discard it after use. Get fresh `PairingHandle` objects from `pairings` after reopening. Each pairing belongs to its issuing runtime.
- `activate` returns one session generation. Forward host state, path changes, unlock and memory warnings to the runtime. Follow [selection recovery](../README.md#start-and-select-a-machine) after a locked activation. Route delayed results to the original `SessionHandle`. A stale result cannot select a replacement session.
- End a session with `end`. Await `shutdown` before tearing down native dependencies. Concurrent callers share completion and cancelling one waiter leaves cleanup running. Release native objects promptly, including with Kotlin `use` or `close`. Garbage collection provides only best-effort cleanup.

## Observers and commands

Call `subscribe`, read `latest` and then await `changed` on that observer. Create a separate observer for each consumer. A competing read on the same cursor returns `AtCapacity`. Call `cancel` on view exit to wake a pending read with `OperationCancelled` even if the host keeps the task alive. Cancellation is terminal for that cursor. Cancelling a host task cannot undo an admitted command. Reconcile interrupted writes by their original identity.

Runtime status coalesces changes. Compare revisions only within the same session. Use `snapshot` to refresh the conversation, `bot_activity` for roster changes and `upload_failures` for the full set of failed parts. Conversation rows reference messages, outbox entries and active trajectories by ID. Resolve an unloaded quote with `quoted_message`. Use `cancellable_turn_ids` to target a stop. The UniFFI chat snapshot and `home_view.session` both use `SessionSnapshot::can_cancel_turn`. A Control credential alone cannot cancel a turn shared with another source. The runtime rechecks the turn ID and session on dispatch. Forward the [current page boundary](../README.md#deliver-and-observe) to `earlier_messages`, including an explicit null `before` on recovery of an empty window. Rust serializes event IDs as decimal strings. Other channels expose [read-only pages](src/runtime_handle/control.rs).

A `home_view` machine with a non-null `blocked_outbox_count` has lost access, even when the count is zero. Exclude it from destinations. Only an explicit confirmation for that pairing and positive count may call `abandon_blocked_outbox`. Reread the directory after the receipt. Removing the pairing is a separate confirmation. A stale count or instance leaves the queue intact.

Each [Bot opening](../README.md#bot-management-and-execution) has a command handle and independent observers. Use `BotTimeline.preview` for streaming and `rows` for the committed process history. `load_earlier` returns a new timeline for that opening. A new opening invalidates earlier paging and command handles even for the same Bot. Keep the original `BotInstruction` for retries to the same channel and Bot. Call `BotSubscription.cancel` to detach a single consumer.

On view exit call `BotThread.leave` before releasing native handles. Repeated calls are safe. This ends local observation for that opening, including pending reads and retained observers. Late subscriptions return a closed cursor. Reads on those cursors report `OperationCancelled`, and further commands and paging report `StaleOperation`. Held timelines remain readable. A late exit cannot affect another opening. Remote work continues until completion or an explicit `stop` or `close_permanently` command. See [ADR 0063](../../../docs/decisions/0063-roamie-native-lifetimes.md).

Use the [session-bound delivery methods](../../../docs/decisions/0072-roamie-confirmed-bot-delivery.md) after a person confirms the recipient. Call `SessionHandle.upload_bot_attachment` for each selected file with a cancellable, bounded reader. Call `send_bot_share` with the share ID and resolved draft, or `send_bot_composition` with the saved editor revision and upload receipts. Both paths retain the session generation without opening a thread. A view exit can occur during staging. Release files after the submission settles.

## Values and callbacks

The mobile shell invalidates on status changes and reads a generation-scoped `home_view`. Use `process_view` for a Bot timeline and the closed [screen action list](src/runtime_handle/presentation/actions.rs) for screen commands. Keep decimal identifiers as strings. A native session rejects operations after pairing changes. Pairing links, platform keys, and media bytes stay in the native host.

For [speech](../../../extensions/speech/README.md), resolve the selected instance before entering a voice interaction. Deliver each `AudioRequest` once. Read `SessionHandle.voice_snapshot` before opening a recorder for `StartCapture`. The current listening operation must match. Keep its ID for the lifetime of that recorder. Recognition and playback have their own operation IDs. Returning to the foreground never replays a command from a snapshot.

Each reading owns a serial cursor. Pull `next_wave` until it returns no audio. Queue one pull while the current block plays, and call `cancel` or cancel that pull on interruption. A block can be shorter than a part or sentence. Do not schedule from JavaScript, replay a failed pull or reopen the reader after cancellation.

Give each recorder a single [`SpeechCapture`](src/capture.rs). Convert input to mono 16 kHz signed PCM16LE on the device. Pass 20 ms (640 bytes) per `accept_frame` and report device echo control. Publish the first input frame even in silence. Keep `inputLevel` and `callGeneration` separate from the playback meter. Use `elapsed_ms` and `limit_ms` for the current utterance countdown. Automatic capture retains a rolling lead of at most 720 ms including onset.

- For hands-free calls, open the capture via `SessionHandle.open_capture` and keep the microphone, communication focus and route across all operations. Forward `Start` and `End` in order as `SpeechDetected` and `SpeechEnded` with the same recorder ID. Feed the next frame immediately. On `TranscribeUtterance`, run `transcribe_utterance` off the audio queue using the session-bound input. Rust owns the completed buffers, single-revision recognition and submission, returning `UtteranceOutcome` (`Enqueued`, `AwaitingContinuation`, `Skipped`, or `AlreadyDiscarded`). Only a host that opts into background playback receives `StopCapture` to close the microphone while authorized playback finishes. Roamie keeps this permission off on both platforms and releases all audio when leaving the foreground.
- At `PlayReply` call `prepare_playback` on that recorder. A false result means the user already has the floor. Follow `pause_playback` in place. Call `playback_started` when the device starts playing the first buffer, independently of UI meter updates. Until then the speaker cannot cause an echo. A confirmed onset stops only the output. Call `playback_finished` on the capture when leaving playback and send the matching playback completion on natural finish. For a hands-free playback `BridgeError`, call `recover_failed_playback` to classify recoverable Speech errors and clear only the failed playback operation. Discard late completions. Manual read-aloud and previews never open the recorder.
- For an explicit recording, stop on release or `LimitReached`. Retain the recording until send or cancel. On `FinishCapture` consume `finish_wave` once and use `recognize_capture` followed by `submit_transcript`, or use `submit_recording` for original audio.
- An automatic `LimitReached` is a safety stop. [Capture](../core/src/capture/stream.rs) bounds one utterance to three minutes including retained lead and endpoint wait, and bounds waiting audio to four utterances or three minutes. Crossing either limit aborts the group. On mute, hangup, lost eligibility or failure, silence the hardware, cancel the pending work and `discard` input. Never submit partial audio on a stop.

Numeric IDs cross as canonical positive decimal strings, including the host's 128-bit local message and attachment IDs. Allocate a unique ID once per submission. Preserve strings verbatim through all presentation layers. Bot revisions, upload revisions and upload attempt IDs are decimal strings too. Times ending in `_ms` use milliseconds. Byte counts use unsigned integers. Handle `BridgeError.Failed` through [failure codes and recovery actions](src/error.rs). Only a pending-delivery conflict carries the delivery count.

[Native callbacks](src/callbacks.rs) can run on background threads. Keep them thread-safe and avoid synchronous calls back into the worker. Avoid strong cycles from retained callbacks to the runtime. Keep vault contents, native handles, local paths and signed media URLs out of JavaScript and logs.

- Dispatch each audio request once. Queue it promptly or report `AudioFailure`. Rejected requests with operation IDs trigger failure on the matching session. Send accepted completions with the original session and operation ID. Snapshots carry no replayable effects.
- Call `RoamieRuntimeHandle.serve_location(platform, sensor)` from the native host to attach an optional [`LocationSensor`](src/callbacks.rs) (`wait_interactive` and `observe(purpose)` returning [`LocationReading`](src/types/host.rs) with [`LocationFix`](src/types/host.rs) monotonic `observed_age_ms`). Keep location samples, permission prompts, and native listeners on the native side; cancel the host task before `shutdown` and await its exit before releasing the runtime.
- Use `prepare_photo` before staging a photo. `enqueue` accepts the complete staged parts for a durable message. For a direct Bot upload, provide a known length and a `MediaReader`. Return up to the requested limit (at most 256 KiB), with empty bytes only at EOF. A blocking read in progress can finish after cancellation. Keep the underlying file valid through that callback.
- Give each transfer or renewal wait a fresh `MediaCancellation`. Keep file callbacks independent of the UI thread and any locks needed for cancellation.

In `home_view`, each pending message owns its `staged_files` map. Keys are decimal attachment IDs scoped to that message. Each value contains a display name, MIME type and byte count. Use the normal blob reference once the upload is confirmed. Never use a label as a path.

### Reuse a conversation attachment

Read the [paired library](../README.md#compose-and-transfer-attachments) with the `attachments` screen action. Use `enqueue_composition` on the active session when sending a mixed draft. Pass the draft revision, the new uploads and a JSON array of [references](../core/src/contract/attachments.rs) containing `draft_index`, `position` and `blob_id`. Keep `position.event_id` as a decimal string. Pass an empty array for new uploads alone. The bridge bounds the JSON to 16 KiB and decodes it once. Core limits new drafts to eight files across both sources.

### Streamed files

At import, pass up to 32 bytes from the private copy to [`detect_image_type`](src/extension_entry.rs) for camera and image type hints. Preserve explicit document names and derive the camera suffix from detected content. Recognition alone does not authorize an image for display or export. When the platform cannot read an original, use `preview_original_photo` on the bounded private copy. A successful decode supplies display pixels. Save and share the verified original file.

Use [file_export](src/file_export.rs) for a native open, copy, share or save. Supply the declared MIME type and a sanitized display label. A missing result refuses export. For an image, inspect the bytes and use the decoder's format. For a file, use the returned MIME type and suffix. An octet stream can inherit a known document or media suffix. Other unknown types use a binary fallback. These rules affect only the temporary copy. Keep the history reference, name and bytes unchanged.

Use a separate provisional destination per transfer. `stream_media` reads from the network. `stream_viewer_original` allows [bounded offline replay](../README.md#compose-and-transfer-attachments). Both deliver one range at a time to `MediaWriter.write` in offset order. The bridge copies each borrowed range into a native buffer of at most 512 KiB. Finish the write before returning. Report `MediaIoFailure` to stop on an I/O error. Publish the file only after successful return. A network transfer includes final digest verification. The native thumbnail view uses `photo_thumbnail` for selected files and `cached_photo_thumbnail` for local reads of downloaded photos. For [visible conversation photos](../README.md#compose-and-transfer-attachments), use `visible_photo_thumbnail` with a fresh `MediaCancellation`. Use `derived_photo_thumbnail` for visible library tiles or a selected photo with no cached thumbnail and `viewer_photo_preview` for the selected image. Cancel each read when the source changes or the view detaches. Only rendered dimensions reach JavaScript.

Cancelling the token ends the wait even when a write is blocked. An admitted callback may finish later. Keep the file valid until that callback returns and discard partial output on failure or cancellation. The bridge admits up to four streaming writers per process across session changes. A stalled callback retains its slot until it returns. Further transfers can report `AtCapacity`.

### Renderer links

Give each visible renderer a scoped `MediaLink`. Serialize URL requests. Read `current_url`, then await `renewed_url`. To refresh early, cancel the wait's token and await its return before calling `refresh`. A competing URL request reports `AtCapacity`.

Read synchronous `metadata()` or await `expires_at_ms()` even during renewal. Metadata contains the last published server expiration and a decimal revision local to this link. Revision starts at `"0"` on issue and advances with each successful URL resolution, including reuse. Use it to order display updates. Use `current_url` to check freshness. Cancelling a wait preserves the current metadata. Cancelling the link on view exit ends pending requests and makes subsequent metadata and URL reads report `OperationCancelled`. Follow the [media lifetime rules](../README.md#conversation-and-media).

## Builds

Run from `apps/roamie` with Node.js and the workspace Rust toolchain. The generator and library share [Cargo.lock](../Cargo.lock). Keep generated artifacts outside source control. Use `--out-dir` on either script to select a dedicated output directory.

```sh
node scripts/build-ffi.mjs host
node scripts/sync-bindings.mjs
node scripts/sync-bindings.mjs --check
```

The [build script](../scripts/build-ffi.mjs) prints the Cargo library path for the host and generates sources under `target/native/host/bindings`. The [sync script](../scripts/sync-bindings.mjs) writes `ffi/bindings` by default. Its check compares fresh output byte for byte and rejects missing, stale and unexpected binding sources.

### Apple

Run `node scripts/build-ffi.mjs ios` with full Xcode and Rust targets `aarch64-apple-ios`, `aarch64-apple-ios-sim` and `x86_64-apple-ios`. Use a fresh destination. Link the static `RoamieCore.xcframework` from `target/native/ios` and compile the generated Swift source from its sibling `bindings` directory. The framework includes the C header and module map. The build copies [RoamieBindings.podspec](RoamieBindings.podspec) alongside it. The [mobile build](../mobile/README.md#apple-build) loads this local pod, then links the app bridge and audio module.

### Android

Keep [UniFFI's Kotlin compatibility setting](uniffi.toml) in the crate root. The generated bridge clones Rust object handles even on first launch. Android API 26 and 27 lack [Reference.reachabilityFence](https://developer.android.com/reference/java/lang/ref/Reference#reachabilityFence(java.lang.Object)). Use the generator's Java 8 lifetime barrier for every Kotlin build. Run [the installed startup test](../mobile/README.md#android-reference) on API 26 after changing the binding generator.

Run `node scripts/build-ffi.mjs android` with the Android NDK, cargo-ndk and Rust targets `aarch64-linux-android` and `x86_64-linux-android`. Include `target/native/android/jniLibs`, the generated Kotlin source, JNA for Android and Kotlin coroutines. Include the Android verifier AAR from the [upstream Maven archive](https://github.com/rustls/rustls-platform-verifier/tree/maven-archive/android-release-support/maven). The build prints its coordinates from the locked Android marker crate. The [published POM](https://raw.githubusercontent.com/rustls/rustls-platform-verifier/maven-archive/android-release-support/maven/org/rustls/rustls-platform-verifier/0.2.0/rustls-platform-verifier-0.2.0.pom) uses the group `org.rustls`.

Preserve the names and members of `dev.omachine.roamie.bridge.RoamieAndroid`, `org.rustls.platformverifier.**` and the generated JNA interfaces during shrinking. Call [`RoamieAndroid.initialize(context)`](../mobile/modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/RoamieAndroid.kt) to give the [verifier](https://docs.rs/crate/rustls-platform-verifier/0.7.1/source/README.md) the application class loader. Supply the process `Application` or a context that resolves to it. A missing or unsuitable application context raises `IllegalStateException` before JNI initialization. Retry with the `Application` when ready. Opening a runtime without initialization returns `RuntimeUnavailable`.

## Native verification

The [workspace checks](../README.md#local-verification) cover the Rust boundary. Run the matching host test below to generate bindings, compile the host and exercise it against a temporary gateway. Swift needs macOS, Swift 6 and Security. Kotlin needs a JDK and a `CLASSPATH` containing the Kotlin JVM compiler and its dependencies, standard library, annotations, coroutines and JNA.

```sh
cargo test --locked -p o-machine-roamie-ffi --test integration native::swift_binding -- --ignored --nocapture
cargo test --locked -p o-machine-roamie-ffi --test integration native::kotlin_binding -- --ignored --nocapture
```

Each host has independent deadlines for library build, binding generation, native compilation and execution. The [test driver](tests/integration/native.rs) creates the gateway and ticket after compilation and sends the ticket only through the host's input pipe. A timeout terminates the stage's process tree and waits for its driver to exit.

The hosts use an in-memory vault and audio queue. The Kotlin [context checks](tests/native/android/Initialization.kt) use JVM stand-ins for Android classes. Verify packaging, platform TLS, hardware-backed credentials, audio and app lifecycle in signed builds separately.

## Local progress

Use `SessionHandle.pin_progress(bot_id, expected)` with the previous reference or null. A null Bot identifies the paired conversation. Use `RoamieRuntimeHandle.unpin_progress(reference)` to withdraw. A [progress card](src/types/status.rs) contains only the opaque reference, last observation, expiration and running flag. Only this projection can be published to system views. Keep the app's `home_view` pairing and Bot fields private. A tap calls `open_progress(reference)` after foreground restoration. Only its verified generation may change navigation.

## Notification boundary

Use the [native-only enrollment functions](src/runtime_handle/notifications.rs) with an OS address and the signed distribution's relay origins. Never forward platform tokens, encrypted hints or callback bundles to JavaScript. The UI receives [settings and validated entries](../core/src/contract/push.rs) only. Register on explicit consent and device address changes. Store only non-secret consent and local pairing identifiers in the platform's preferences.

For locally rendered alerts, call [recognizes_notification](src/extension_entry.rs) off the main thread. Discard a failed lookup. After unlock and a foreground action pass the original hint to `accept_notification`. Check its returned pairing and generation against the latest home projection before navigation. See [enrollment and navigation](../README.md#notification-enrollment-and-navigation) for lifetimes and recovery.
