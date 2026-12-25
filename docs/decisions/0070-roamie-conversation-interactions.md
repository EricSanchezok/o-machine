# 0070 — Present chat by message and expose work on demand

## Status

Accepted
Class: feature

## Context and Problem Statement

A single input can contain an image and a caption. Several inputs can belong to one foreground operation. A Bot can keep working after the person moves on. A chat that repeats operation headers or uses the global running count to signal a reply conflates these relationships. Giving each rendered part its own reply identity would change the meaning of an existing conversation.

## Decision Drivers

- People need to recognize what they sent, what the machine has said and whether it still owes them a response.
- Reading, copying an image and starting a reply have different scopes. A drag must be reversible until release.
- A draft, a delivery receipt and a foreground operation have different lifetimes. A disconnected phone must preserve those distinctions.
- A moving list can recycle the row under an open photo. Leaving the app can retire the native generation behind the gallery.

## Considered Options

1. Render one permanent status card for each operation in the chronological list.
2. Create a separate conversation and reply target for each attachment.
3. Present independent parts of one message, with a quiet reply indicator and an explicit path to Activity.

## Decision Outcome

Choose option 3. The [conversation screen](../../apps/roamie/mobile/src/features/chat/ChatScreen.tsx) owns the reading position, editor and open photo. The [timeline](../../apps/roamie/mobile/src/features/chat/timeline/conversation.ts) combines display observations without owning delivery. Place one reply indicator at the newest loaded input for a foreground operation. Keep other work and the scope of a stop request in [Activity](../../apps/roamie/mobile/src/features/chat/ActivityScreen.tsx). A visible answer and unfinished work can coexist.

Each image and caption has its own menu and time reveal. Copying or saving applies to the selected part. Replying and locating refer to the channel event, including its other parts. A horizontal drag exposes times for the list in one direction and arms a reply for the touched part in the other. Commit on release. Keep equivalent menu and accessibility actions.

Menus, sheets and photos share an [overlay host](../../apps/roamie/mobile/src/navigation/OverlayHost.tsx) inside the application window. This keeps the Android window focused during a gesture and leaves Overview protection intact. Only the top layer handles Back and receives touch, keyboard or accessibility input. A photo measures its return target again when closing. Rebind display identities through the current row or draft. Only an explicit open permits fetching the selected original. Neighbors use cache previews. Native code keeps ownership of private files, decoding and export.

## Pros and Cons of the Options

- Permanent cards make work immediately discoverable but consume space and disclose implementation details in ordinary messages.
- Attachment-specific threads give precise submessage replies but require a durable identity, cross-client navigation and delivery semantics that the event contract does not provide.
- Message-level replies preserve delivery and cross-client history. People take one more action to inspect work and cannot direct a quote exclusively to a caption.

## Links

- [Conversation feedback](../specs/0059-roamie-conversation-previews.md) moves the working indicator below all replies. [Visible photo previews](0088-roamie-conversation-previews.md) refine the original cache-only rule.

- [Mobile ownership](0064-roamie-mobile-host.md), [mobile requirements](../specs/0050-roamie-mobile-host.md) and [native lifetimes](0063-roamie-native-lifetimes.md).
- [Grok Bot for Android](https://play.google.com/store/apps/details?id=ai.x.grok.bot), version 1.32.0, observed on Android 16 on 2026-12-21. Direct visual and gesture observations informed neutral colors, bubble geometry, directional drags, contextual menus and photo transitions. Roamie implements them independently with its own artwork and interaction code.
- [Homie design icons](../../apps/homie/web/src/design/icons.tsx) inform the native navigation glyphs. [Luce Bot Avatar](https://www.npmjs.com/package/@luce-ui/bot-avatar/v/0.10.2) supplies the animated face.
