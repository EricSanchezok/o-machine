# Pull bounded audio blocks from one Speech synthesis

## Status

Accepted
Class: architecture

## Context and Problem Statement

Some providers can return playable audio long before the last sample. The existing Control transport carries one reply per operation. Opening a second transport would add another authentication and cancellation boundary. Splitting every answer into very short sentences changes prosody and increases provider traffic.

## Decision Drivers

- Preserve the existing authenticated Speech service, its installed clients, actor isolation and voice consistency.
- Start playing confirmed text early and stop fetching on interruption.
- Bound provider work, audio retention and time without background polling.

## Considered Options

1. Synthesize each tiny clause independently and always wait for its complete waveform.
2. Open another duplex media connection to the extension.
3. Negotiate a serial pull action and retain the current provider response only until the next pull or a short deadline.

## Decision Outcome

Choose option 3. Clients discover an optional action in the Control catalog. A single request starts a part. Further requests consume successive audio blocks from that same provider response. The client keeps one block ahead. A service without this action continues to use the original interface. The extension retains its existing concurrency charge across pulls, validates each continuation and drops an abandoned response. The device specifies no provider endpoint and receives canonical PCM audio only. Conversation delivery and attribution remain unchanged.

## Pros and Cons of the Options

- Short clauses work with every provider but produce more requests, pauses and inconsistent inflection.
- A dedicated transport can lower overhead for continuous duplex media but would add a second connection and require new session semantics.
- Pulling blocks fits the existing short-turn model. It requires explicit idle expiry and incurs a Control round trip per block. A slow connection can still starve the audio device.

## Links

- [Progressive playback contract](../specs/0057-roamie-conversation-continuity.md#progressive-playback), [shared Speech](0065-shared-speech.md) and [provider selection](0081-speech-providers.md).
- [DashScope streaming speech](https://help.aliyun.com/zh/model-studio/qwen-tts-api).
