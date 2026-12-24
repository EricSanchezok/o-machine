# Contact Federation and Isolated Bot Delivery

## Status

Superseded by [0051](0051-foreground-contact-actions-and-explicit-conversation-reads.md)
Class: feature

## Context and Problem Statement

O-Machines need a message channel that lets separate machines and authorized local CLI agents communicate while keeping peer content away from Foreground's private context and capabilities. The channel must identify the owning machine, let each receiver govern its own relationships, and acknowledge only messages persisted locally.

## Decision Drivers

- Reuse each O-Machine's existing signed `MachineId` without creating another machine identity for a CLI process.
- Keep peer delivery separate from the general Control Plane and device-pairing credentials.
- Make relationship levels and profile authorization decisions local to the receiving O-Machine.
- Persist accepted messages before acknowledging delivery and preserve retry idempotency.
- Isolate peer content and replies from Foreground context and memory access.
- Keep the first release small enough to operate without a public directory or media relay.

## Considered Options

1. Reuse general Control Plane credentials for peer delivery and let callers invoke contact operations directly.
2. Add narrow Gateway-owned Contact routes, signed invitations and message envelopes, and a private extension inbox.
3. Inject peer messages into Foreground and let the existing agent decide whether to reply.
4. Route messages to a persistent Contact Bot isolated by peer profile and thread.
5. Carry small bounded attachment bytes inside the signed envelope, use a separate cross-machine blob service, or omit attachments from the first contract.
6. Store CLI Contact credentials in the owner's general credential vault, return them to an agent for each request, or keep a dedicated private local profile file while storing only a digest on the O-Machine.

## Decision Outcome

The Contact extension uses the existing machine identity and a receiver-verified, single-use invitation redemption to bind each peer's authorized client profile. The Gateway exposes only public signed-envelope ingress, invitation redemption, and a local Contact-client route authenticated by a Contact-only profile credential. It hands ingress to the extension as a typed contract; the extension enforces local relationship policy and persists each message in a bounded SQLite WAL inbox before returning a receipt. The sender persists signed messages to a bounded outbox and retries delivery with increasing backoff until the signed expiry; `message.status` returns only the status owned by the caller's CLI profile.

Each accepted message wakes a persistent Bot bound to its remote machine, authorized remote profile, and thread. The Bot receives only the Contact reply capability by default, with its destination fixed by the extension. A local owner can explicitly add selected capability groups per peer; Memory groups remain unavailable in this phase. Relationship policy changes stop current peer Bots before the next message can spawn a Bot under the new policy. Peer messages and Bot history do not enter Foreground automatically; the explicit bounded-read refinement is recorded in [0051](0051-foreground-contact-actions-and-explicit-conversation-reads.md). The extension has no Memory interface or runtime dependency.

Phase 1 attachments carry bounded inline bytes protected by the message signature and validated by MIME sniffing and size limits. A Contact CLI profile file is created with private directory and file permissions; the O-Machine stores only the credential digest and applies profile operation, contact, and message-rate scopes.

This contract is specified in [0041](../specs/0041-contact-extension.md) and implemented in `extensions/contact`, `crates/proto`, and `crates/gateway`.

## Pros and Cons of the Options

### Narrow Gateway routes with a private durable inbox

- Good, peer requests cannot invoke arbitrary Control Plane actions or reuse pairing tickets.
- Good, the extension can acknowledge only after durable persistence and deduplicate retries by message ID.
- Good, local policies and profile authorization stay on the receiving machine.
- Bad, the extension must manage its own invitation, inbox, retention, and rate-limit state.

### Foreground delivery

- Good, it can reuse the owner's normal conversation and existing agent interface.
- Bad, untrusted peer text reaches private Foreground context and its broader tools, creating a direct prompt-injection path.

### Isolated Contact Bot

- Good, peer content gets a separate context and a single explicit reply action.
- Good, per-peer/profile/thread conversations can retain bounded local state without sharing it with Foreground.
- Bad, active conversations consume Bot storage and need lifecycle cleanup on contact revocation.

### Bounded inline attachments

- Good, signature verification covers the content, and receivers do not need an unauthenticated external blob fetch.
- Bad, message envelopes are larger and attachment sizes must stay small; larger media needs a separately reviewed transport.

### Dedicated local Contact profile file

- Good, a CLI agent can use a narrowly scoped credential without receiving the machine's Control Plane bearer token or a new `MachineId`.
- Good, the local profile can be removed independently while the O-Machine can revoke its server-side digest.
- Bad, the owner must protect and back up the local configuration directory as a credential store.

## Links

- [Contact Extension specification](../specs/0041-contact-extension.md)
- [Embodied extension specification](../specs/0025-embodied-extension.md)
- [CLI-First Capability Bridge](0046-cli-first-capability-bridge-and-group-prerequisites.md)
