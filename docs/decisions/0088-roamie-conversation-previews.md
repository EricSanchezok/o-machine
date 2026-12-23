# Load photo previews for visible conversation rows

## Status

Accepted
Class: feature

## Context and Problem Statement

An incoming photo can have a valid blob reference and no local bytes. A cache-only tile then stays blank until something else downloads the file and the view binds again. A virtualized list can mount messages several screens away. Treating a mount as a request to download would spend bandwidth on pictures the reader never sees.

## Decision Drivers

Show the picture in the conversation without a tap. Bound data use, keep explicit transfers responsive and preserve offline reading and session isolation. Keep private bytes out of JavaScript.

## Considered Options

1. Keep all tiles cache-only and notify them when a viewer closes.
2. Fetch every picture as history arrives or a cell mounts.
3. Let a visible row request a bounded preview from the current session.

## Decision Outcome

Choose option 3. The shared list identifies rows that remain in view. The native view ties the request to its current binding. Roamie checks the pairing cache, then admits an automatic read only for an eligible image on an online foreground session. Automatic reads share one download slot per runtime. A waiting tile rechecks the cache. Explicit opens keep their own capacity. Deliver the thumbnail only after verification and a session check.

This narrows the cache-only rule in [the conversation interaction decision](0070-roamie-conversation-interactions.md). The same decision still governs gestures and event identity. Quotes, menus and neighboring gallery pages remain cache-only. Opening a file and exporting it remain explicit actions.

## Pros and Cons of the Options

- Viewer notifications avoid automatic traffic but leave every new image unidentified until opened.
- Eager fetching can hide latency while filling the cache with unread history and competing with user actions.
- Visibility limits speculative work and shares verified bytes with the viewer. The current gateway has no thumbnail endpoint. A small picture still costs a complete download, and large or unsupported files require a tap.

## Links

- [Conversation feedback and preview contract](../specs/0059-roamie-conversation-previews.md)
- [Disposable media lifetime](0077-roamie-disposable-media.md)
- [Automatic photo reads](../../apps/roamie/core/src/runtime/downloads/photos.rs) and [range verification](../../apps/roamie/core/src/runtime/downloads.rs)
