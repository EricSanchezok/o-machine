# Speech endpoints also ended device ownership

Artifact-Version: 1

## Executive summary

A short hesitation could send an unfinished thought, and each response could trigger a new audio route. The call button also briefly reverted to idle during startup. Tests verified individual utterances and device teardown but missed what happened between them. The phone needs a continuous call lifetime, independent utterance boundaries and tests that observe what actually leaves the device.

## Summary

Reports described premature sends, changes in listening volume and uncertainty about when the microphone opened. The original device recording and route trace were unavailable. Reproduction established mechanisms for all three symptoms. It could not establish which physical device played a given sample or how loud it sounded.

## Timeline

- On December 24, 2026, local input replay reproduced a cutoff during a short pause and an automatic finish at the recording limit.
- In an Android emulator, four two-part inputs with 600–900 ms pauses each reached recognition without the second phrase in the first request. Nine successive replies in one call caused nine cycles of clearing and reselecting the audio device.
- Four of eight recorded starts showed the primary button returning briefly to idle. Reversing the command receipt and snapshot order reproduced the transition without hardware.

## Root cause

The end detector could close after 28 low-confidence windows. A provider duration bound could independently close a live turn. Both paths released capture before recognition and waiting. An interruption during playback used a separate handoff that did not cover those gaps. The screen treated promise resolution as the end of preparation before it had evidence of an active call.

A single-utterance test rewards a quick endpoint even when the next phrase belongs to the same thought. A device test that checks eventual release misses intermediate route changes. A settled screenshot cannot catch a transient idle frame.

## Guardrails

- [The call-lifetime decision](../decisions/0101-hands-free-call-lifetime.md) separates device, utterance and provider lifetimes. [Capture tests](../../apps/roamie/core/tests/unit/capture.rs) cover pauses, echo tails, backlog and safety stops.
- [Runtime tests](../../apps/roamie/core/tests/integration/runtime/speech/dictation.rs) inspect actual WAV requests, message contents and count through a loopback gateway. [The replay benchmark](../../apps/roamie/scripts/voice/README.md) measures full-turn outcomes and response delay together.
- [The Swift host](../../apps/roamie/mobile/tests/apple/VoiceProbe.swift) checks device reuse. [Call status tests](../../apps/roamie/mobile/tests/unit/recording.test.ts) exercise receipt, frame and snapshot permutations. [Mobile acceptance](../../apps/roamie/mobile/README.md#android-reference) keeps physical route and echo checks separate.
