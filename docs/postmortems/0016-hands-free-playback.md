# A cleared pause could silence the next player

Artifact-Version: 1

## Executive summary

A brief sound could pause a hands-free reply before Android finished creating the player. The microphone lifted the pause while the player was still absent. A delayed level update then paused the new player indefinitely. The detector and player each passed their own tests. Playback needs a single owner for the current interruption decision and a test that controls when the two components meet.

## Summary

A Huawei user heard manual readings but reported a silent voice call. A manual reading uses a media output and has no listening microphone. It could not exercise the failing sequence. The original call had no device-side trace, so the exact cause on that handset remains unknown.

## Timeline

- During investigation of the 0.1.7 build, a short fragment of the Mandarin fixture produced a tentative pause at 40 ms and a resume at 100 ms on the input clock.
- A controlled Android run moved the resume across player publication. The playback head advanced through 4,800 frames when the resume came before or after creation. In the intervening window it stayed at zero until another pause cycle.
- The iOS review found a related ordering risk. Delayed microphone callbacks could affect the next reading on the same call. The Android reproduction does not establish an iPhone incident.

## Root cause

The Android microphone applied pause changes to an optional player. The coordinator initialized a new player from the most recently processed meter observation. Neither path owned both the decision and player publication. A valid pause deliberately stops the drain timeout, so the timeout could not repair a missed resume.

The previous tests checked that a known player could pause and resume. They also checked speech onset and interruption with an active output. Neither held the UI meter behind the microphone while constructing that output. A successful route request alone also left the destination of a silent call uncertain.

## Guardrails

- [Android playback tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/CallPlaybackTest.kt) hold back observations, move the resume across publication and require a real track to drain. Confirmed speech rejects late attachment and stops an active writer.
- [Swift audio tests](../../apps/roamie/mobile/tests/apple/AudioProbe.swift) exercise pending decisions before a wave starts and discard callbacks from earlier readings.
- [The mobile verification guide](../../apps/roamie/mobile/README.md) separates playback progress, route checks and physical audibility. An opt-in diagnostic summary identifies the last stage reached without retaining voice or message contents.
