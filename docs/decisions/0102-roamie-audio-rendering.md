# Let the audio engine pull unread speech on Apple devices

## Status

Accepted
Class: architecture

## Context and Problem Statement

A voice call can continue while an input changes sample rate. The engine may stop before its configuration notification reaches the main actor. A pending resume can therefore target an already stopped engine. We need to keep the [call lifetime](0101-hands-free-call-lifetime.md) independent of a transient graph change and keep an interrupted reply from starting again.

## Decision Drivers

- Keep unplayed samples in order through a temporary format change.
- Never wait on the audio rendering thread.
- End the call on a system interruption or loss of an expected private destination.
- Keep PCM handling inside the native device boundary.

## Considered Options

1. Check engine state before each player-node command and end the call on a configuration change.
2. Stop the player and schedule the remaining audio again after restarting the engine.
3. Attach a source node that pulls from the current block and rebuild the microphone tap when the engine stops for a format change.

## Decision Outcome

Choose option 3. The source advances one cursor when it supplies frames. A pause or a busy buffer returns silence without moving the cursor. The main actor owns the buffer lifetime, completion, metering and stall deadline. A route must be ready before audio resumes. Each recovery belongs to one engine, and releasing the device retires its pending work. The same playback path serves previews, readings and calls.

## Pros and Cons of the Options

- A state check is cheap but cannot make the subsequent player command atomic with an operating system stop.
- Rescheduling retains the player API but requires reconciling scheduled buffers, pending completions and the playback position across resets.
- A source node removes that command race and preserves unread PCM. It requires a real-time render callback, explicit progress checks and an end-of-reading drain. Frames already supplied to hardware cannot be recovered from a device that disappears.

## Links

- [Apple engine configuration changes](https://developer.apple.com/documentation/avfaudio/avaudioengineconfigurationchangenotification)
- [Apple source node](https://developer.apple.com/documentation/avfaudio/avaudiosourcenode)
- [Conversation continuity](../specs/0057-roamie-conversation-continuity.md)
- [Offline render and route checks](../../apps/roamie/mobile/tests/apple/AudioProbe.swift)
