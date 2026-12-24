# Roamie conversation continuity

Artifact-Version: 1
Status: Approved

## Intent

Keep the visible conversation useful when focus moves. Let a person enable notifications during first use and hold a spoken conversation through short pauses and failed recognition. Preserve one authoritative channel and a single machine-managed Speech provider selection.

## Contract

- A visible Android conversation stays readable while the user operates an adjacent window or a temporary system panel. Guard new permission gestures by focus. Keep sensitive surfaces and recent task snapshots private. A privacy cover also conceals the conversation from accessibility navigation. Restore it when a focused window resumes, even without a focus change. Stop capture on actual background, lock, revocation, device loss or explicit exit. A focus change alone must not retire the call.
- Keep one live conversation host per Android process. If the launcher restores a second historical task, keep the existing host, protect the duplicate from previews and prevent it from resuming. Preserve split screen with other apps, activity results, deep links and notification taps. Queue incoming entries until the window can verify them, including taps delivered before foreground restoration. Leaving full screen releases foreground presence before the launcher animation finishes. A tap transferring focus into a split pane may wait briefly for focus, and cannot survive a background transition.
- Proactively offer system notifications at first use. Enable the default supported route for a consenting user without a trip through settings. Scope enrollment to the current pairing and its trusted service. Respect explicit opt-out, prompt cooldown, existing registrations and service changes. Never initialize providers before consent, transfer a pending choice to another machine or silently select a third-party distributor.
- A device must still prove receipt under the [notification contract](0052-mobile-notifications.md). Deliver Huawei foreground challenges to the app and keep the tap path available outside it. Distinguish obtaining an address, waiting for proof, receipt, timeout and provider failures. Use an explicit localized tap prompt for verification. Offer the system notification controls when app or channel permission is blocked. Allow a bounded retry even if the device restarts before its address arrives. Keep an earlier working route through failed rotation. Never log addresses, secrets or message content.
- Tap to start a recording in the composer. Show real capture feedback, a time warning and explicit send and cancel controls. Preserve deliberate release and cancellation, microphone consent, drafts and the distinction between text and audio. Reaching the cap must not silently discard the recording or send a cancelled gesture.
- Keep the [shared capture boundary](../decisions/0067-roamie-capture.md). Detect voice locally. Separate a tentative interruption from committed user speech and discard incidental sounds without hanging up. Keep silence, no transcript and transient provider failures local to a turn. Show the microphone as ready only after an input frame. Keep the countdown and most recent caption readable in a split pane. Collapsing and reopening the call preserves the current conversation boundary without showing pre-call history. Route changes must leave the main thread responsive. Stop promptly on mute, hangup and loss of eligibility, including during startup. Do not cancel unrelated OMS work. Never play stale, unattributed or uncommitted text.
- Preview and manual reading use media output. Calls respect private audio routes and use the speaker when appropriate. If an accessory disappears or a selected route is unavailable while audio focus is released, end the call before automatic speaker playback. Preserve the text reply. A new call starts with current device availability. Explicit stop revokes a pending microphone request even when a system permission dialog temporarily owns focus. Keep ASR and TTS credentials inside the [Speech extension](0056-speech-providers.md). Preserve installed clients and the existing short-turn interface when negotiating additional capabilities. Unsent push-to-talk audio stays local.

### Hands-free calls

- One foreground call owns the microphone and communication route. Keep both across transcription, waiting and playback. A confirmed onset retires the preceding automatic reading or wait. A tentative onset during playback is reversible. Continue to require [reply evidence](../decisions/0074-roamie-reply-attribution.md) for the most recent voice message.
- Keep the original audio on the phone until a local endpoint. The 30-second Speech request bound does not end a hands-free turn. Split longer recordings near quiet intervals only after the endpoint. Preserve every included sample exactly once and recognize the parts in order against one service revision. Reject unavailable capabilities before transferring multi-part audio. One complete transcript enters the outbox, including a correction begun before submission. A recording or recognition failure must not submit partial text.
- After enqueue, a supplement becomes a new message on the same channel. Do not replay or retract the earlier send. Unrelated, ambiguous and late replies stay readable. Expiry, mute, device loss and hangup must release capture and invalidate pending work. Deliberate recordings retain the existing [send gesture and duration](0051-shared-speech.md).
- Keep the call visible and cancellable across asynchronous startup. The first input frame establishes readiness. Show microphone activity separately from output and distinguish capture, recognition, waiting and playout.

### Progressive playback

- A Speech instance may advertise `synthesize_next` alongside the four required `speech@1.1` actions. Negotiate by action presence. Retain the original single-response behavior for existing clients and services. Use only the selected instance. No provider credentials, result URLs or uncommitted text cross this boundary.
- Each part begins with its text. Only the first part can select the current loaded revision automatically. Each pull returns one nonempty canonical audio block. Subsequent pulls identify the original reading, actor, revision, part and next block. Never re-submit an uncertain part to a provider. Keep the established voice, speed, destination and reading limits.
- Bound the entire provider request, total decoded audio, number of blocks, idle time and concurrent responses. Release abandoned responses without another client request. Expired, stale, malformed and cross-actor continuations cannot deliver audio.
- Keep one block of lookahead on the device. Verify operation identity and cancellation on both sides of network work. A pause preserves queued audio. An interruption retires playback and stops fetching. At a natural hands-free playback boundary, retire only playback. A word that spans the boundary produces one onset and one endpoint on the same recorder. Terminating the call takes precedence over any pending completion. Explicit read-aloud does not open a microphone.

## Plan

Separate visible window lifetime from gesture admission. Bind onboarding to the same trusted registration path as Settings and recover stalled handshakes. Update shared voice policy, native capture and playout, composer and service support together. Retain the [reply attribution boundary](../decisions/0074-roamie-reply-attribution.md).

## Verification

Exercise consent and cooldown across launches, unpair and re-pair, denying permission, foreground and tapped verification, unknown outcomes, late callbacks and retry. Check provider payloads and a local end-to-end registration. Exercise an installed Android build with window focus changes, system panels, background, short speech, noise, time limits, cancellation and transient failure. Test bilingual labels and both native hosts. Report external provider receipt, speaker routing and physical-device echo separately from synthetic probes.

Include split transport frames, stalled producers, incompatible services, exact audio reconstruction, stale sequences, quota release and interruption with an outstanding pull. Measure first playable audio separately from recognition, model time and final completion.

Compare the same Mandarin turns on the sample clock, without exposing later audio, transcripts or reference endpoints to the detector. Measure early cutoff per turn, missing endpoints and median and tail delay separately. Verify full capture across short hesitations, corrections on both sides of enqueue, long turns, service changes and the last frame before hangup. Check route lifetime and startup ordering in an installed build.

## Evidence

[Task tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/ConversationTaskTest.kt) cover duplicate tasks and interrupted permission prompts. [Entry tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/IncomingTest.kt) cover the early tap. [Transport tests](../../apps/roamie/mobile/modules/roamie-native-notifications/android/tests/unit/TransportTest.kt) cover versioned notification hint validation. Track physical receipt independently.

[Progressive playback tests](../../extensions/speech/tests/integration/progressive.rs) cover a stalled provider, exact reconstruction, actor separation, idle expiry, stale requests and changed destinations. [Client tests](../../extensions/speech/tests/integration/client.rs) verify required-action compatibility and that a failed, changed or ambiguous response retires the cursor. The optional cloud test measures first audio and completion on fixed Mandarin and English phrases.

[The local voice benchmark](../../apps/roamie/scripts/voice/README.md) measures cutoffs, latency and sample continuity. [Gateway dictation tests](../../apps/roamie/core/tests/integration/runtime/speech/dictation.rs) verify the first transfer, ordered assembly, refused or unsupported parts, concurrent additions and late results. [Speech compatibility tests](../../extensions/speech/tests/integration/compatible.rs) reject stale revisions before provider I/O.

[Capture tests](../../apps/roamie/core/tests/unit/capture.rs) exercise low-volume speech, false starts, pre-roll and duration. [Voice transitions](../../apps/roamie/core/tests/unit/voice_interaction.rs) exercise recovery without reopening stale calls. [The Android speech probe](../../apps/roamie/mobile/tests/e2e/android_speech.py) separates onset, device stop and response timing. Synthetic audio on Android and the Swift host does not establish speaker echo behavior or cloud provider latency.

See the [mobile host](../../apps/roamie/mobile/README.md) for platform checks and the [notification contract](0052-mobile-notifications.md) for deployment boundaries.
