# 0050 — Share Contact invitations as links and keep conversation access explicit

## Status

Accepted
Class: feature

## Context and Problem Statement

Contact currently asks people to move a full JSON invitation file between machines and to remember or copy a `MachineId` for ordinary messages. A friendlier flow should use the existing single-use invitation and verified machine identity while keeping private message bodies outside default agent access.

## Decision Drivers

- Make the initial connection possible by copying a link or scanning a terminal QR code.
- Keep invitation acceptance explicit, single-use, expiring, and bound to the inviter's verified identity.
- Let an operator use a local nickname without treating it as identity or sending it to the peer.
- Make interactive message history an explicit profile grant scoped to accepted contacts.
- Preserve the boundary that Contact message bodies are not an automatic Foreground or Bot context injection.

## Considered Options

1. Keep file-based JSON invitations and MachineId-only messaging.
2. Share a compact, expiring invitation link with a QR rendering; store local nicknames; provide an explicit CLI conversation command with a separately granted history operation.
3. Add a public directory or globally registered handles and make message history part of the default profile grant.

## Decision Outcome

`om contact invite` emits an `om://c/...` link and terminal QR code, distinct from `om pair` tickets at `om://p/...`. The link carries the one-time signed invitation fields and the inviter's advertised endpoint; acceptance fetches the live signed identity and verifies both the identity and invitation signature before redeeming. The link is a bearer secret until first use or its 24-hour expiry.

Contacts have a receiver-local optional nickname. `om contact rename` changes it, and `send` or `chat` may resolve a unique nickname to the verified MachineId. `chat` is a local interactive CLI surface. Its bounded conversation history is available only through the non-default `conversation.read` Contact client operation, scoped to the authorized profile's accepted contacts; it is not a model capability. Repeating `om contact init --profile <name> --allow-operation ...` replaces the complete operation grant set without rotating that profile's credential.

## Pros and Cons of the Options

### Option 1: Keep file-based invitations and MachineId-only messaging

- Good: No new URI encoding or user-facing workflow.
- Bad: Requires file transfer and copying opaque IDs for routine contact.

### Option 2: Compact links, local nicknames, and explicit CLI conversations

- Good: Copy/paste and QR sharing fit a familiar contact flow; aliases stay local; private history requires an explicit grant.
- Bad: A copied invitation link is a bearer secret; nicknames can be ambiguous and must be checked; CLI profiles granted `conversation.read` can read bounded message text for their accepted contacts.

### Option 3: Public directory and default message-history access

- Good: Supports discoverable handles and requires fewer local setup steps.
- Bad: Adds a directory and global identity problem outside the current trust model; default transcript access gives every initialized CLI profile more private data than it needs.

## Links

- [Spec 0041 — Generated O-Machine Messaging](../specs/0041-contact-extension.md)
- [Decision 0048 — Contact Federation and Isolated Bot Delivery](0048-contact-federation-and-isolated-bot-delivery.md)
