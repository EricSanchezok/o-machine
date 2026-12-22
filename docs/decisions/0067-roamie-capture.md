# 0067 — Share speech onset, buffering and endpointing across mobile platforms

## Status

Accepted
Class: architecture

## Context and Problem Statement

When a person speaks over a reply, the phone must stop playout locally and preserve the beginning of the new utterance. Device APIs supply buffers in different sizes and formats. Two independent detectors would make interruption and silence limits platform-specific.

## Decision Drivers

- Detect speech while the network and the UI are busy.
- Bound memory, erase discarded audio and keep the input off the JavaScript event queue.
- Exercise the same timeout, pre-roll and cut-off behavior on both platforms.

## Considered Options

1. Implement capture policy in each platform audio library.
2. Stream microphone samples to an OMS service for endpointing.
3. Convert samples in native audio workers and keep a synchronous capture buffer in Roamie's Rust library.

## Decision Outcome

Choose option 3. Swift and Kotlin own device access, echo processing, sample conversion and playout. Each recorder feeds one native capture handle. The detector operates on sample time. It reports the local meter and turn boundaries without performing I/O. A recording can be consumed once. The existing session state machine remains responsible for accepting the next operation.

## Pros and Cons of the Options

- Platform detectors can use device-specific acceleration but require separate behavior and cancellation tests.
- Remote endpointing adds round-trip latency and continuously transfers uncommitted microphone input.
- The shared detector requires one local binding call per frame. Measure that call separately from the detector's observation window, network latency and physical speaker response. Energy thresholds still require hardware testing across routes and noise levels.

## Links

- [Shared speech](0065-shared-speech.md) and [the native capture contract](../../apps/roamie/ffi/README.md).
