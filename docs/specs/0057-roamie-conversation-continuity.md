# Roamie conversation continuity

Artifact-Version: 1
Status: Approved

## Intent

Keep the visible conversation useful when focus moves. Let a person enable notifications during first use and hold a spoken conversation through short pauses and failed recognition. Preserve one authoritative channel and a single machine-managed Speech provider selection.

## Contract

- A visible Android conversation stays readable while the user operates an adjacent window or a temporary system panel. Guard new permission gestures by focus. Keep sensitive surfaces and recent task snapshots private. Stop capture on actual background, lock, revocation, device loss or explicit exit. A focus change alone must not retire the call.
- Proactively offer system notifications at first use. Enable the default supported route for a consenting user without a trip through settings. Scope enrollment to the current pairing and its trusted service. Respect explicit opt-out, prompt cooldown, existing registrations and service changes. Never initialize providers before consent, transfer a pending choice to another machine or silently select a third-party distributor.
- A device must still prove receipt under the [notification contract](0052-mobile-notifications.md). Deliver Huawei foreground challenges to the app and keep the tap path available outside it. Distinguish obtaining an address, waiting for proof, receipt, timeout and provider failures. Allow a bounded retry. Keep an earlier working route through failed rotation. Never log addresses, secrets or message content.
- Tap to start a recording in the composer. Show real capture feedback, a time warning and explicit send and cancel controls. Preserve deliberate release and cancellation, microphone consent, drafts and the distinction between text and audio. Reaching the cap must not silently discard the recording or send a cancelled gesture.
- Keep the [shared capture boundary](../decisions/0067-roamie-capture.md). Detect voice locally. Separate a tentative interruption from committed user speech and discard incidental sounds without hanging up. Keep silence, no transcript and transient provider failures local to a turn. Stop promptly on mute, hangup and loss of eligibility. Do not cancel unrelated OMS work. Never play stale, unattributed or uncommitted text.
- Preview and manual reading use media output. Calls respect private audio routes and use the speaker when appropriate. Keep ASR and TTS credentials inside the [Speech extension](0056-speech-providers.md). Preserve installed clients and the existing short-turn interface when negotiating additional capabilities. Unsent push-to-talk audio stays local.

## Plan

Separate visible window lifetime from gesture admission. Bind onboarding to the same trusted registration path as Settings and recover stalled handshakes. Update shared voice policy, native capture and playout, composer and service support together. Retain the [reply attribution boundary](../decisions/0074-roamie-reply-attribution.md).

## Verification

Exercise consent and cooldown across launches, unpair and re-pair, denying permission, foreground and tapped verification, unknown outcomes, late callbacks and retry. Check provider payloads and a local end-to-end registration. Exercise an installed Android build with window focus changes, system panels, background, short speech, noise, time limits, cancellation and transient failure. Test bilingual labels and both native hosts. Report external provider receipt, speaker routing and physical-device echo separately from synthetic probes.

## Evidence

[Capture tests](../../apps/roamie/core/tests/unit/capture.rs) exercise low-volume speech, false starts, pre-roll and duration. [Voice transitions](../../apps/roamie/core/tests/unit/voice_interaction.rs) exercise recovery without reopening stale calls. [The Android speech probe](../../apps/roamie/mobile/tests/e2e/android_speech.py) separates onset, device stop and response timing. Synthetic audio on Android and the Swift host does not establish speaker echo behavior or cloud provider latency.

See the [mobile host](../../apps/roamie/mobile/README.md) for platform checks and the [notification contract](0052-mobile-notifications.md) for deployment boundaries.
