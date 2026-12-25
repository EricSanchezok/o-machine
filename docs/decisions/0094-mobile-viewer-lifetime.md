# Keep an open photo visible while its mobile connection changes

## Status

Accepted
Class: architecture

## Context and Problem Statement

The phone starts a new session generation when its network path changes. A user can still be looking at a photo on the same pairing. Replacing each page on a generation change can briefly clear every native view, including the picture in front of the reader.

## Decision Drivers

Keep the image recognizable during reconnection. Invalidate stale work. Respect the lifetime of each pairing, including a replacement on the same channel. Keep image bytes on the native side and bound memory by the existing viewer window.

## Considered Options

1. Recreate the entire viewer window on each session generation.
2. Cache decoded pictures by digest outside the viewer.
3. Preserve only displayed derivatives of immutable blobs in the attached viewer of the same pairing.

## Decision Outcome

Use option 3. A page can keep its display identity inside the credential-specific pairing instance. The native view must still be attached and show the same blob and rendition. Only a thumbnail or a viewer image can survive. The latest generation owns every new read, including reads after detachment. Replace pending requests and reject late events by request identity. Retire full originals, local draft views and all state belonging to a replaced pairing. A pairing identifier cannot authorize any read.

## Pros and Cons of the Options

- Rebuilding pages is simple and discards work quickly, but a warm cache still requires asynchronous decoding and can leave a gap.
- Sharing decoded images would speed up repeated opens at the cost of a second private cache, explicit eviction and additional access checks.
- Preserving attached views keeps the existing memory bound and lets reconnects retire asynchronous work. Native platforms need the same identity checks and a detached view must reload.

## Links

- [Mobile conversation previews](../specs/0059-roamie-conversation-previews.md)
- [Conversation attachments](../specs/0060-conversation-attachments.md)
- [Mobile viewer regression tests](../../apps/roamie/mobile/tests/unit/photoPages.test.ts)
