# Short noises could end an active voice conversation

Artifact-Version: 1

## Executive summary

A hands-free conversation could stop after an incidental sound. The user had to start the call again. The capture tests now separate quiet words, isolated impulses, tentative pauses and sustained interruptions. A recoverable failure may skip a single turn while the call remains eligible.

## Summary

During regular use a person reported missing quiet speech and a failed recognition immediately after typing. Long recordings also ended without adequate warning. The original microphone input was not retained.

## Timeline

The first checks exercised tone and silence with predictable amplitudes. Phone use exposed different background noise, route and speech levels. Replaying non-personal samples revealed both false starts and missed speech. The 30-second path also discarded the final buffer.

## Root cause

The detector treated a run of loud frames as speech. The first positive decision could stop playback irreversibly. The coordinator treated a rejected recognition like an audio device failure. A duration limit was treated as a failed capture instead of a normal stop with a final valid frame.

Startup also exposed a race between two queries for the Android communication device. An SDK callback could block the UI thread during a route switch. An immediate hangup could trigger a second query inside Android's clear operation. The conversation appeared to remain active even with the microphone stopped. A single background reader now serializes device queries with selection and release.

Natural playback completion released the microphone before returning to listening. On the Android emulator that transition lost roughly 0.4 to 0.6 seconds of input. A quick answer could disappear even when the detector recognized the same word elsewhere. The player now releases its output alone. The same recorder keeps the leading samples until the next capture operation takes ownership.

Each microphone or playback interval released audio focus while waiting for recognition or a reply. Removing headphones during that gap could select the speaker for the next interval. A test with a simulated disconnect reproduced speaker selection and playback. Automatic output now remembers the accessory across intervals. A missing selected output also stops the call.

## Guardrails

- [Android output tests](../../apps/roamie/mobile/modules/roamie-native-audio/android/tests/unit/dev/omachine/roamie/audio/CallOutputTest.kt) and the [Swift audio probe](../../apps/roamie/mobile/tests/apple/AudioProbe.swift) distinguish a missing route from a deliberate speaker selection and a new call. See [Android output changes](https://developer.android.com/media/platform/output) and [Apple route changes](https://developer.apple.com/documentation/avfaudio/responding-to-audio-route-changes).
- [Android handoff tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/ActiveAudioTest.kt) require ordered start and end signals on the new capture. The [Swift device probe](../../apps/roamie/mobile/tests/apple/VoiceProbe.swift) checks microphone start counts through interruption and normal playback.
- [Audio lifetime tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/AudioLifetimeTest.kt) interrupt startup and check that a stalled observer cannot block the UI or prevent release. [Call status tests](../../apps/roamie/mobile/tests/unit/recording.test.ts) require input before announcing microphone readiness.
- [Local speech detection](../decisions/0083-local-speech-detection.md) separates tentative and confirmed interruptions. [Capture tests](../../apps/roamie/core/tests/unit/capture.rs) cover quiet speech, typing impulses, resumption, retained initial samples and exact duration.
- [Voice transitions](../../apps/roamie/core/tests/unit/voice_interaction.rs) keep stale and stopped operations from restarting a call.
- [Caption tests](../../apps/roamie/mobile/tests/unit/conversation.test.ts) keep pre-call messages out of a reopened call. [Layout tests](../../apps/roamie/mobile/tests/unit/interface.test.ts) reserve space for the countdown in a split pane.
- [Recording gestures](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/RecordingGesturesTest.kt) check an installed app. An injected audio stream cannot verify a physical speaker or microphone.
