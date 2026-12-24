# Distinguish a possible interruption from confirmed speech on the device

## Status

Superseded by [0100](0100-hands-free-call-lifetime.md)
Class: architecture

## Context and Problem Statement

A keystroke can be louder than a person. A loudness gate can interrupt a reply, submit noise for transcription and end an otherwise healthy call. A person speaking softly needs the first syllable preserved. Explicit recordings may contain sounds other than speech.

## Decision Drivers

- Pause quickly while preserving the ability to continue playing the same audio.
- Keep uncommitted samples local, use the same detector on both platforms and bound memory during long silences.
- Keep a recoverable recognition or synthesis error from ending the conversation. Preserve strict operation identity, explicit mute and foreground eligibility.

## Considered Options

1. Calibrate the existing energy threshold per device.
2. Ask a remote recognizer to identify speech continuously.
3. Classify speech locally and use separate thresholds for a reversible pause, confirmed onset and end of speech.

## Decision Outcome

Choose option 3 within the [shared capture boundary](0067-roamie-capture.md). [Earshot](https://github.com/pykeio/earshot) runs on the Rust audio path. Use sample time for all decisions. A tentative interruption pauses the native playback queue in place. A false start releases that pause. A confirmed interruption stops local playback, retains a short rolling input lead and transfers the recorder to the next operation. Without echo control require more evidence after pausing. Keep deliberate recordings independent of this classifier.

The device stops recording on the last allowed frame. A hands-free utterance can then finalize. Explicit input waits for the send gesture. Only an eligible hands-free operation may return to listening on a recoverable service failure. Never retry an uncertain message submission. Do not reopen a stopped or backgrounded recorder.

## Pros and Cons of the Options

- A volume threshold is cheap but cannot reliably separate speech from typing.
- Remote endpointing supports richer models but would send ambient input before speech is confirmed.
- An on-device classifier adds a dependency and inference cost. It reduces sensitivity to absolute volume and leaves interruption responsive without a round trip. Coughs, nearby voices and speaker echo can still produce false starts. Validate them on physical devices.

## Links

- [Conversation continuity](../specs/0057-roamie-conversation-continuity.md), [capture contract](../../apps/roamie/ffi/README.md) and [capture tests](../../apps/roamie/core/tests/unit/capture.rs).
- [Turn handling and interruptions](https://docs.livekit.io/agents/build/turns/) and [Earshot](https://docs.rs/earshot/2.0.0/earshot/).
