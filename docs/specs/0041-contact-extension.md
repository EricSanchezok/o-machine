# Contact Extension for Federated O-Machine Messaging

Artifact-Version: 1
Status: Approved

## Intent

Add a first-party `contact` extension that lets O-Machines exchange structured messages and lets authorized CLI agents communicate through a named local profile. Messages from another machine are processed by a dedicated contact Bot and never enter Foreground directly.

## Non-goals

- Automatic Memory import/export or independent Contact memory storage. Optional read-only recall from explicitly authorized local Memory banks is defined by [Spec 0042](0042-contact-memory-integration.md).
- Phone-number identity, SMS delivery, a global handle directory, or public contact discovery.
- Running arbitrary tools or granting peer messages access to Foreground capabilities.
- Replacing device pairing, extension pairing, or O-Machine machine identity.

## Contract

1. **Machine Identity and Local Client Profiles**:
   - Use the existing signed `IdentitySnapshot` and immutable `MachineId` to identify an O-Machine ([Spec 0006](0006-identity-pairing-server.md)). A `MachineId` is not a phone number; `IdentityProfile.handle` is not a globally registered address.
   - Store each peer locally, identified by its verified `MachineId` and optional authorized client `profile_id`. Store the peer's verified signed profile and advertised endpoints as contact metadata; never infer trust from a display name or handle.
   - `om contact init --profile <name>` creates or selects a named CLI client profile on the connected local O-Machine and receives a client credential scoped to the `contact` interface. The CLI agent is identified by its owning O-Machine's `MachineId` together with its local `profile_id`; it sends and receives messages through that O-Machine's `contact` extension. It does not receive an independent `MachineId` and cannot contact other O-Machines as an independent machine.
   - CLI profile authorization is revocable and distinct from machine identity, device pairing, and extension authorization. A CLI profile can be restricted to named contacts and a subset of contact operations. Repeating `om contact init --profile <name> --allow-operation ...` replaces the complete operation grant set for that existing profile without rotating its credential.
2. **Contact Acceptance and Relationship Policy**:
   - A peer becomes an accepted contact only after explicit local acceptance of a single-use, expiring contact invitation. `om contact invite` presents a copyable `om://c/...` link and a terminal QR code; `om contact accept --profile <name>` prompts for a pasted link. The `c` URI prefix distinguishes Contact invitations from `om pair` tickets, which use `om://p/...`. The compact Contact link contains the one-time signed invitation fields and the inviter's advertised endpoint. Acceptance fetches and verifies the inviter's live signed identity, verifies the invitation signature against that identity, then redeems the invitation. The QR/link is a bearer secret until its 24-hour expiry or first use; the CLI warns the operator to share it privately. It does not create a contact until the recipient explicitly runs accept. Contact invitations only establish a contact relationship; `om pair` is the existing O-Machine pairing command, which uses a single-use ticket to give a new device or client an access credential with the permissions granted by that ticket.
   - When unsolicited messages are enabled, verified but unaccepted peers enter a pending state and messages are handled only under the local `stranger` policy. The owner can accept, block, or revoke a pending peer. When unsolicited messages are disabled, reject or quarantine those messages without starting a Bot.
   - Each O-Machine stores its local relationship level (`stranger`, `friend`, or `family`) and local policy for each peer independently. For example, when A receives a message from B, A is the receiver and B is the sender; A decides how B is classified on A's machine. B decides independently how it classifies A on B's machine. B cannot change the relationship level set by A.
   - A local policy is a set of receiver-managed rules for a peer. It includes whether to accept messages, which capability groups the contact Bot may use, whether attachments are allowed, reply scope, and rate limits. Unknown peers default to the `stranger` policy and cannot contact Foreground.
   - Relationship levels map to distinct [`BotPolicy` layers](../decisions/0021-core-primitives-labels-ext-directory-and-reasoning.md), bounding available capability groups, hooks, static slots, and skills. The default allowlist is only the Bot's fixed `contact.reply` group. An owner can explicitly add capability groups with `om contact policy --allow-capability-group`; general Memory groups remain unavailable. The optional narrow recall capability follows [Spec 0042](0042-contact-memory-integration.md). A contact cannot increase its Bot's grants.
   - Policy changes and contact revocation take effect for subsequent messages and cancel in-flight contact Bot work. Revocation blocks new delivery and removes the peer's local credentials and contact-specific routing state.
3. **Federated Message Contract and Delivery**:
   - Define a strict versioned message envelope containing a unique message ID, sender and recipient machine/profile IDs, creation and expiry times, thread ID, optional causal reply ID, typed text/blob parts, and a sender signature. Reject unknown fields, invalid IDs, expired messages, recipient mismatches, invalid signatures, replayed message IDs, oversized payloads, and unsupported media types.
   - Authenticate the sender against its verified machine identity and authorized client profile. Protect message contents and attachment references in transit and at rest; do not log plaintext bodies, invitation secrets, credentials, or attachment data.
   - Deliver over HTTPS to a Gateway-owned contact ingress route derived from the recipient's verified advertised endpoint. The Gateway hands each accepted message to the `contact` extension, which persists it in its bounded durable inbox before the Gateway acknowledges receipt. The sender first persists a signed message in its bounded SQLite outbox, then retries it with increasing bounded backoff until the signed message expires. Both the initial `om contact send` receipt and later status queries expose `queued`, `delivered`, `rejected`, or `expired`; a rejection is a durable result, not a transient transport error. Retries remain idempotent by message ID.
   - The Gateway exposes only narrow contact ingress and delivery operations. The `contact` extension owns contact policy, the durable inbox, message routing, and conversation state. Add a typed portable interface contract for the Gateway-to-extension boundary; do not grant peers a general Control Plane credential.
   - Normalize network and local-client traffic into the same validated message envelope. A transport adapter may translate transport framing and authenticate its caller; it cannot assign relationship levels, bypass contact policy, or invoke a Bot directly. Phase 1 supports the Gateway HTTPS federation route and the authorized local CLI profile through this shared contract; it does not add a dynamic transport plugin registry. This follows the domain-neutral adapter boundary used by [Embodied](0025-embodied-extension.md).
   - Phase 1 attachments carry bounded inline bytes with declared MIME type and byte length. `om contact send --attachment MIME=FILE` supports small files; the sender and receiver validate type and size before exposing content as untrusted input. Attachments never grant file or tool access. A future blob-reference transport requires a separate contract and does not change the message authority model.
4. **Bot Routing and Explicit Replies**:
   - Route each accepted inbound message to a persistent isolated Bot scoped to the authorized peer profile and conversation thread, preserving sender and thread attribution. Do not append the external message to `Timeline::Foreground` or send it to the Foreground model context.
   - After the inbox write commits, enqueue an ordered, bounded Bot wakeup carrying the accepted message. Use the message ID for wakeup idempotency so a delivery retry cannot process the same message twice. Slow Bot work does not block message acceptance; later messages wake the same peer-thread Bot after earlier queued messages. This reuses the event-driven Bot wakeup pattern in [Embodied](0025-embodied-extension.md).
   - Process contact messages as discrete asynchronous events. Do not run a high-frequency inference loop; wake the Bot for new messages or explicit operator actions and let it yield while waiting.
   - Contact Bots receive only capabilities allowed by their relationship `BotPolicy` layer and the contact-specific allowlist. They do not inherit Foreground capability groups or receive general Memory tools, hooks, or slots. If enabled under [Spec 0042](0042-contact-memory-integration.md), a Bot may use only the narrow, on-demand Contact recall capability.
   - Provide contact-scoped receive, contact lookup, and explicit reply operations. A reply must identify a verified contact and thread; never infer a destination from message text or an unrelated channel.
   - Treat peer message bodies and attachments as untrusted input. Treat embedded instructions as data, enforce normal capability schema and policy checks, and keep tool errors free of internal routing or credential details.
   - Surface only bounded delivery status to Foreground or operator clients. Foreground may explicitly inspect or manage contacts but is not automatically given message bodies or Bot private history.
5. **Extension and CLI Surface**:
   - Package as the first-party `omachine/contact` extension with a versioned `contact@1.0` Control Plane interface and a declared contact signal contract for delivery/status notifications. Use the existing extension SDK and portable interface permissions ([Spec 0028](0028-extension-ecosystem-foundation.md)).
   - Provide an `om contact` CLI for profile initialization, invitation creation/acceptance, contact listing, local contact nicknames, relationship policy changes, message send/status, explicit interactive conversation viewing, inbox status, and revocation. `om contact rename --profile <name> <MachineId-or-nickname> [nickname]` stores or clears a receiver-local nickname; `om contact send --profile <name> <nickname-or-MachineId> <text>` resolves a unique nickname only among contacts visible to the selected profile. Nicknames never replace verified `MachineId`s and are not shared with peers. `om contact chat --profile <name> <nickname-or-MachineId>` is an explicit local CLI session: it shows only the selected peer's latest 20 messages and sends only to that peer. Reading message bodies requires the profile's separately granted `conversation.read` operation, which is not included by default. Repeating `--allow-operation` replaces the full operation set; include the operations the profile still needs. The conversation read operation is scoped to the authorized profile's accepted contacts and a bounded message count, and is not exposed as a model capability. Store the local CLI profile credential in a private `0600` file beneath a `0700` profile directory, store only its digest on the O-Machine, and never print the credential in normal command output.
   - Provide a narrow CLI-agent workflow through the initialized profile and `om-call`/SDK surfaces ([Spec 0040](0040-cli-first-capability-bridge-and-group-prerequisites.md)). Any model-facing capability must be Bot-only unless an explicit Foreground management operation is needed, and every exposed parameter and result follows the [agent-native surface rules](../../.agents/skills/agent-native-surface/SKILL.md).
   - Memory remains an optional provider. Contact works without it and declares only the narrow `memory-contact@1.0` interface when the provider is available; see [Spec 0042](0042-contact-memory-integration.md).
6. **Security, Limits, and Observability**:
   - Enforce invitation expiry and one-time use, per-peer and per-profile rate limits, bounded inbox retention, message and attachment byte limits, request timeouts, and idempotent delivery.
   - Verify signed machine profiles and live endpoint identity before first contact and on profile-key revision changes. Fail closed on identity mismatch, endpoint changes without a valid signed profile, or unrecognized client profiles.
   - Keep relationship policy, contact secrets, peer credentials, and private message content out of model-visible diagnostics and logs. Log boundary events with machine/profile IDs and outcome codes only.
   - Include operator controls for disabling federation, revoking one contact, revoking one CLI profile, and inspecting non-sensitive delivery status.

## Plan

1. Define `contact` protocol DTOs, identity binding, invitation semantics, message envelope validation, and the Gateway-to-extension interface contract.
2. Implement the Gateway federation ingress and bounded durable delivery handoff, with no general peer Control Plane credential.
3. Implement `extensions/contact` contact storage, invitation and relationship policy management, inbox/outbox, extension lifecycle, and signal notifications.
4. Implement contact Bot creation/routing, relationship-scoped `BotPolicy`, explicit reply capabilities, and Foreground management surfaces.
5. Implement `om contact` and CLI profile initialization with revocable contact-scoped client authorization.
6. Update architecture and extension documentation, then verify protocol validation, identity failure cases, replay/expiry behavior, offline delivery, policy isolation, and agent-visible schemas.

## Verification

- Protocol tests reject malformed, expired, replayed, misaddressed, oversized, and incorrectly signed envelopes.
- Gateway integration tests verify durable acknowledgment, retry idempotency, disabled federation, and the absence of peer access to general Control Plane RPCs.
- Extension integration tests verify invitation consumption, explicit contact acceptance, relationship policy updates, contact revocation, per-contact Bot isolation, and no Foreground transcript delivery.
- CLI tests verify profile scoping, credential redaction, contact management, and profile/contact revocation.
- Agent-native review verifies that only actionable Bot-safe tools are exposed and that message bodies, internal routing, and secrets are absent from static prompts and diagnostics.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features`, and `node scripts/run-gates.mjs` before implementation commits.

## Evidence

- `crates/proto/src/contact.rs` provides the shared signed envelope, invitation, bounded attachment, and Gateway handoff contracts.
- `crates/gateway/src/server/contact.rs` exposes only the narrow signed Contact ingress, invitation redemption, and Contact-profile routes.
- `extensions/contact/src/store.rs` persists private profiles, peer policy, inbox messages, invitation state, conversation bindings, and the bounded retrying outbox in SQLite WAL mode.
- `extensions/contact/src/service.rs` verifies identities and signatures, applies receiver-managed relationship policy, routes each thread to an isolated Bot, and confirms recipient inbox receipts before reporting delivery.
- `extensions/contact/src/cli/mod.rs` implements profile, invitation, contact, policy, message, inbox, status, and revocation commands; local credentials are stored with private file permissions.
- Contact protocol/store tests and the in-process Gateway route integration test pass. The full workspace test suite passes; the optional real ONNX model-download smoke test remains ignored by design.
- Contact host-only and client-only binaries build independently, and strict Clippy passes for all Contact targets.
