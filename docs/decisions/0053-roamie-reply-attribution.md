# 0053 — Evidence for hands-free replies on a shared channel

## Status

Accepted
Class: architecture

## Context and Problem Statement

Ordinary Foreground sends can omit a reply reference. Several concurrent trajectories may write to the same channel. An output can be visible before its execution receipt arrives. A stream can lose frames.

## Decision Drivers

- Avoid speaking unrelated private messages.
- Support ordinary answers without changing the shared protocol.
- Require a durable channel event for the text that reaches the speaker.

## Considered Options

1. Require an explicit reply reference for every spoken response.
2. Infer the response from channel order or a single visible turn.
3. Supplement explicit references with confirmed delivery evidence for a uniquely bound trajectory.

## Decision Outcome

Keep explicit references authoritative. For an unquoted response, join the matching input binding, the released successful `send` receipt and the live channel event. Require a completed, unambiguous trajectory. Its end marker closes the evidence window. The receipt identifies the channel event. Keep only scoped identifiers during the wait and read the text exclusively from the channel projection.

## Pros and Cons of the Options

- Explicit references alone are simple and precise but miss ordinary answers.
- Ordering is inexpensive but can select a proactive notification or a reply to a concurrent request.
- Confirmed execution supports ordinary answers while keeping speech independent of speculative tool output. It can delay speech until completion. Dropped evidence, multiple eligible sends or a changed receipt shape leave manual playback available.

## Links

- [Mobile domain ownership](0052-roamie-domain-boundary.md)
- [Explicit channel replies](../specs/0029-channel-message-reply-to.md)
- [Roamie session reliability](../specs/0043-roamie-session-reliability.md)
