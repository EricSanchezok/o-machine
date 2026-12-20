# 0065 — Shared speech configuration and local interruption

## Status

Accepted
Class: architecture

## Context and Problem Statement

A machine should speak in the same voice across clients. A phone can detect that its user has started speaking before an online provider can recognize the words. Playback, microphone access and an outstanding server turn have different lifetimes.

## Decision Drivers

- One voice and one set of credentials per managed Speech instance.
- Prompt local interruption with a short pre-roll, even during network latency.
- Keep the normal conversation, confirmation and cancellation contracts intact.

## Considered Options

1. Provision provider credentials separately in each mobile or desktop application.
2. Introduce a duplex media session with a second conversation lifecycle.
3. Provide bounded recognition and synthesis operations through an optional OMS extension and coordinate turns in the client.

## Decision Outcome

Choose option 3. The extension provides an interface shared by authorized clients. It reads secrets from managed configuration and identifies the configuration currently loaded. Clients can preview a permitted voice and explicitly change the shared selection. A phone handles routes, onset detection, echo control and playout. Only its active hands-free turn can request automatic playback. Interrupting it retires the local operation. Submitting text and stopping a server task remain distinct commands.

## Pros and Cons of the Options

- Local provider clients reduce a network hop but duplicate credential distribution and voice policy.
- Duplex sessions support continuous overlapping speech but require independent semantics for the transcript, tool work and corrections.
- Bounded operations reuse existing authorization and attribution. They impose utterance limits and a wait for recognition or synthesis to finish.

## Links

- [Speech contract](../specs/0051-shared-speech.md), [playback attribution](0053-roamie-reply-attribution.md) and [mobile host](0064-roamie-mobile-host.md).
- [Bailian speech recognition](https://help.aliyun.com/zh/model-studio/non-realtime-speech-recognition-user-guide) and [speech synthesis](https://help.aliyun.com/zh/model-studio/tts-model/).
