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

## Guardrails

- [Local speech detection](../decisions/0083-local-speech-detection.md) separates tentative and confirmed interruptions. [Capture tests](../../apps/roamie/core/tests/unit/capture.rs) cover quiet speech, typing impulses, resumption, retained initial samples and exact duration.
- [Voice transitions](../../apps/roamie/core/tests/unit/voice_interaction.rs) keep stale and stopped operations from restarting a call.
- [Recording gestures](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/RecordingGesturesTest.kt) check an installed app. An injected audio stream cannot verify a physical speaker or microphone.
