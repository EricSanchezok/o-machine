# 0072 — Keep confirmed Bot delivery independent of the visible timeline

## Status

Accepted
Class: feature

## Context and Problem Statement

Roamie follows one Bot at a time. A system share can target another Bot. A person can also press Send and leave while a photograph is still being prepared. Opening another timeline to deliver a file evicts the observer. Using the live view to look up a recipient after preparation can lose the send or target a different conversation.

## Decision Drivers

- Only the person confirming a send chooses the recipient and content.
- Leaving a page must release its observers, history and management commands promptly.
- Shares must preserve existing drafts. A composition with an uncertain receipt must keep its exact retry identity.
- Changing the session or losing access must stop new work on the old session.

## Considered Options

1. Open a temporary Bot thread for each share and restore the visible Bot afterwards.
2. Keep several subscriptions until every editor and share completes.
3. Give a confirmed send the original session, exact Bot ID and local send identity. Keep observations and view commands on the focused thread.

## Decision Outcome

Choose option 3. [Session delivery](../../apps/roamie/core/src/runtime/bot/delivery.rs) uses the same upload budget, attachment validation, Control client and receipt checks as a focused send. A share uses its own ID and never opens a composition. An editor send reserves the exact revision and releases only that revision after acknowledgement. Retain staged files until completion. A view exit leaves an already confirmed delivery alone. There is no automatic retry or cross-session forwarding.

[Thread ownership](0059-roamie-bot-threads.md) still applies to observation, paging, explicit thread commands and transfers requested through a focused handle. The mobile hosts match the opening token before moving a cursor. A new opening can interrupt the old observer without closing a native handle in use.

## Pros and Cons of the Options

- Restoring a previous thread interrupts scrolling, can replace a newer selection and requires another history read.
- Several subscriptions increase traffic and complicate cache ownership and revocation.
- A session-bound delivery adds explicit native entry points. Both mobile hosts can use them without creating a second observation or transferring ownership of a live thread.

## Links

- [Mobile host contract](../specs/0050-roamie-mobile-host.md)
- [Bot commands and observation](../specs/0049-roamie-bot-threads.md)
- [Conversation interaction](0071-roamie-bot-conversations.md)
