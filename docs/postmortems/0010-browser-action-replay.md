# One browser click could activate two controls

Artifact-Version: 1

## Executive summary

A navigation produced a failure receipt and a subsequent page showed an unrelated action. Local Chrome tests confirmed that one Browser click could dispatch twice or reach a neighboring control. The extension selects the backend's single-activation path and reports ambiguous results without replaying input.

## Summary

The reported trace contains one click followed by a wait, a navigation conflict, a read of a login page and a network entry for a vote URL. There is no second Browser action in that interval. The network entry identifies the original page as the referrer. The trace establishes neither a recorded vote nor the precise event sequence on the original site.

## Timeline

- The Bot selected a link by its snapshot reference and requested a two-second wait.
- The browser reported a transition to the expected destination as HTTP 409. The next Bot call read the page.
- An isolated reproduction counted DOM events and destination requests in a fresh foreground Chrome tab. Moving the link on pointer motion activated a neighboring button and the intended link. A slow handler and a same-document link each saw two events. An ordinary cross-document link navigated once despite the conflict.
- With single activation, each of the four controls received one event, the destination loaded once and neither unrelated control fired.

## Root cause

PinchTab's default node click moves the pointer, presses and releases, then invokes a link through JavaScript if the original node still resolves. Its 250 ms trusted-input deadline can also trigger JavaScript fallback after an event has arrived. Separately, a navigation guard can raise a conflict after successful input. These mechanisms explain the local failures independently. The old tests checked final page state without counting events, and a background tab could take a different input path.

The extension also used different execution paths for individual steps and batches. A later wait could run after a failed action. A missing receipt or failed observation left the caller unable to tell which input was safe to issue next.

## Guardrails

- [Live event counters](../../extensions/browser/tests/integration/activation.rs) bring the tab to the foreground and assert event and destination counts. Run these against each PinchTab upgrade.
- [HTTP receipt tests](../../extensions/browser/tests/integration/action_receipts.rs) count actual requests through malformed responses, redirects, timeouts and failed follow-up reads.
- [Tab navigation](../../extensions/browser/tests/integration/tab_navigation.rs) and [session tests](../../extensions/browser/tests/unit/session/actions.rs) cover document changes, waits, queued handoffs, popup cleanup and canceled work.
- [ADR 0086](../decisions/0086-browser-action-dispatch.md) records the dispatch choice, alternatives and limits.
