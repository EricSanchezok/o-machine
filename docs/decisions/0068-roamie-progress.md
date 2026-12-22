# 0068 — Device-local progress with an expiring conversation link

## Status

Accepted
Class: architecture

## Context and Problem Statement

A widget or a lock screen can survive both the application and its active connection. A user may replace a pairing, switch machines or open a different Bot before tapping an old surface. A desktop alert enrollment may be absent. Local tracking needs a portable binding to the original recipient without disclosing the name or introducing a second transport.

## Decision Drivers

- A launcher start and a user-selected system entry have distinct meanings.
- Background access, notification consent, local tracking and remote work have independent lifetimes.
- Both platforms must reject the same retired entries and keep the durable owner private.

## Considered Options

1. Encode the machine and recipient in every deep link.
2. Let each platform extension connect and reconstruct the destination independently.
3. Keep one expiring conversation pin in Roamie storage and publish a neutral projection to each system surface.

## Decision Outcome

Choose option 3. An explicit action follows one conversation on this installation for up to eight hours. The private pairing foreign key and recipient stay in the app. A random reference, display time and activity state can leave the app for local presentation. Replacement, removal and expiry invalidate the reference. A tap authenticates and checks access before selecting a destination. Stopping local presentation leaves remote work alone. Missing observations never prove success.

## Pros and Cons of the Options

- A descriptive URL is easy to debug but leaks identity and cannot distinguish a new pairing on the same channel.
- An independently connected extension could query fresher state at the cost of distributing credentials and duplicating recovery logic.
- A device-local pin works without provider registration or an ongoing network service. The cost is one forward-only migration and an explicit last observation time while backgrounded.

## Links

- [Mobile host and interaction contract](../specs/0050-roamie-mobile-host.md) and [system presentation](../specs/0052-mobile-notifications.md).
- [Session ownership](0064-roamie-mobile-host.md) and [notification identity](0066-mobile-notifications.md).
