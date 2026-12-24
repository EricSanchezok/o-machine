# Keep one recorder across spoken turns and recognize only completed utterances

## Status

Accepted
Class: architecture

## Context and Problem Statement

Speech accepts at most 30 seconds per recording. A person can speak longer than that, hesitate mid-sentence or correct a request while the machine is preparing a reply. Tying device ownership to a recognition request creates gaps in capture and allows a route change on every turn. The [capture boundary](0067-roamie-capture.md) places sample processing on the phone and device control in the native hosts.

## Decision Drivers

- Keep uncommitted audio local, bound memory and preserve the ability to interrupt during every phase of a foreground call.
- Keep the channel authoritative for delivery and [reply attribution](0074-roamie-reply-attribution.md).
- Make interruption reversible for an uncertain voice. Avoid claiming that a local classifier can identify the speaker.
- Preserve explicit recording gestures, existing provider limits and compatibility with older Speech services.

## Considered Options

1. Release the microphone at each endpoint and recognize or submit at the provider limit.
2. Stream input continuously to a remote turn detector or recognizer.
3. Keep a call-scoped recorder and local detector. Separate utterance completion, recognition and playback from device ownership.

## Decision Outcome

Choose option 3. This supersedes the capture handoff and duration policy in [local speech detection](0083-local-speech-detection.md). Keep Earshot, reversible pauses and sample-clock decisions in Roamie Rust. A resumed hesitation informs the next silence budget. A sustained onset ends a read or a wait. Native audio keeps the same recorder and route through those transitions. Ending eligibility retires the recorder.

Require both voice confidence and a recent window of correlated sample differences to start a pause. This rejects sustained broadband noise without changing the audio or using an absolute level gate. During actual playout without system echo control, pause first, allow the output to decay and reset the local detector before assessing fresh evidence. Confidence carried over from the loudspeaker can otherwise convert room noise into an interruption. While synthesis is still pending, ordinary speech confirmation is sufficient.

Separate in-memory utterances from bounded WAV requests. Once an utterance ends, partition near quiet intervals and recognize in order. Multipart recognition requires a Speech action that checks the loaded revision before contacting a provider. Discard an incomplete group on failure. Fold corrections received before outbox admission into one draft. A later correction enters the same channel under its own identity. Only a reply attributed to the current request can speak automatically.

## Pros and Cons of the Options

- Releasing the device is simple but cuts off corrections and renegotiates audio focus. A longer fixed timeout alone still leaves the phone deaf during recognition.
- Remote streaming can reduce response latency and support semantic endpointing. It exposes ambient audio and changes the machine and provider contracts.
- Local detection keeps ambient input on the phone and works with the existing message path. It adds a bounded backlog and a longer wait for recognition after long turns. Short utterances, nearby voices and residual echo remain difficult. A separate semantic model adds a runtime, model assets and per-pause inference. The [local benchmark](../../apps/roamie/scripts/voice/README.md) measures the trade between early endpoints and latency without requiring a model download in the app.

## Links

- [Conversation continuity](../specs/0057-roamie-conversation-continuity.md) and [native capture](../../apps/roamie/ffi/README.md).
- [Earshot](https://docs.rs/earshot/2.0.0/earshot/), [LiveKit EoT Bench](https://github.com/livekit/eot-bench) and [Smart Turn v3.2](https://huggingface.co/pipecat-ai/smart-turn-v3/tree/f766f81d3cfdf7737ac64aad813d91bbfd56bf93).
