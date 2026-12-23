# Keep browser input ordered and distinguish clicks from their effects

## Status

Accepted
Class: architecture

## Context and Problem Statement

A Bot can request a link activation followed by a wait and a snapshot. Navigating may replace the document before the input call returns. A slow handler may take effect before a timeout. Retrying on either signal can activate a control twice, and pointer movement can put an unrelated control under the cursor.

## Decision Drivers

- Issue at most one activation per ordinary click, including clicks in multi-step requests.
- Keep Bot and operator behavior consistent and make uncertain outcomes explicit.
- Retain the six tools and the default restrictions on evaluation and credentials.
- Make browser upgrades reviewable at the adapter boundary.

## Considered Options

1. Keep the default pointer path and treat navigation conflicts as successful.
2. Use the DOM click mode with the generic action or macro handler.
3. Use the single-dispatch click path and execute steps in the extension.
4. Implement a separate CDP driver for trusted input.

## Decision Outcome

Choose option 3. The session owns validation, ordering, handoff and the decision to stop before further input. The PinchTab adapter encodes a `click` with `submit: true`. In 0.15.2 this selects one DOM activation without pointer fallback or stale-ref recovery. The flag is private to this adapter and specific to click. On a fill operation it would press Enter. HTTP redirects and automatic retries are disabled on the local control client.

Only an acknowledged, non-timed-out receipt with a recognized state establishes dispatch. A URL transition invalidates old element references. A pending result with no terminal change calls for observation. A failed read after input leaves the input receipt intact. A page can ignore an untrusted DOM event, issue multiple requests or handle it asynchronously. Separate calls and deliberate `dblclick` or pointer operations have their own effects.

## Pros and Cons of the Options

- Handling the navigation conflict alone preserves physical input but cannot undo a duplicate event.
- Generic DOM mode avoids pointer motion but leaves generic recovery in the dispatch path. A macro also conceals intermediate results needed for page and credential checks.
- The chosen path keeps the browser dependency isolated and exposes uncertainty. PinchTab may observe for around three seconds if the URL and dialog state stay unchanged. An application that requires a trusted pointer gesture may need human handoff.
- Direct CDP offers control of event timing and input fidelity. It introduces a second browser control channel with separate ownership, targeting, authorization and lifecycle requirements.

## Links

- [Browser architecture](0016-browser-extension-architecture.md), [delivery contract](../specs/0058-browser-action-delivery.md) and [incident analysis](../postmortems/0010-browser-action-replay.md).
- PinchTab v0.15.2 [pointer sequence](https://github.com/pinchtab/pinchtab/blob/v0.15.2/internal/bridge/cdpops/pointer.go#L341-L385), [timeout fallback](https://github.com/pinchtab/pinchtab/blob/v0.15.2/internal/bridge/action_pointer.go#L39-L60), [single dispatch](https://github.com/pinchtab/pinchtab/blob/v0.15.2/internal/bridge/action_pointer.go#L294-L313) and [post-dispatch navigation check](https://github.com/pinchtab/pinchtab/blob/v0.15.2/internal/bridge/action_request.go#L327-L350).
- PinchTab v0.15.2 [receipt construction](https://github.com/pinchtab/pinchtab/blob/v0.15.2/internal/handlers/actions.go#L610-L669) and [post-action observation](https://github.com/pinchtab/pinchtab/blob/v0.15.2/internal/handlers/action_execution.go#L103-L148).
