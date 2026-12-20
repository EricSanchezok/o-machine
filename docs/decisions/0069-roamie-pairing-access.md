# 0069 — Remember loss of access across mobile restarts

## Status

Accepted
Class: bug-fix

## Context and Problem Statement

A user can select a previously verified pairing while offline. During Android acceptance, a Data revocation hid a conversation and cleared the launcher selection. After a process restart, selecting that row without a network restored its draft. The terminal decision existed only in the previous connection. A profile and a bearer in the vault were sufficient to open another connection.

## Decision Drivers

- Preserve normal offline reading and composition on pairings in good standing.
- Keep a confirmed denial effective through a switch, a restart, a delayed callback and a locked vault.
- Avoid deleting pending work or moving it to another channel.
- Keep the policy in the shared Roamie implementation for all mobile entry points.

## Considered Options

1. Require a live server check before every local read.
2. Delete the bearer or hide the connection on each platform.
3. Persist a terminal decision against the original pairing in the local store.

## Decision Outcome

Choose option 3. After a terminal authentication or identity failure, store the decision with the removal of launcher and progress references and journal retirement of both native slots. A new credential, a matching machine name or a new session generation cannot revive that instance. Temporary network failure, vault lock and refusal of an optional action leave access unchanged.

An authenticated Control reply can carry an extension's own `unauthorized` error. A second tap on a consumed push receipt produced that response during testing. The SDK's `control_ok` maps it and an HTTP 401 to the same error variant. Use the existing structured `control` API at the extension boundary. Only the transport can invalidate the pairing in these calls.

The machine picker shows which connection needs pairing again. It may disclose the number of remaining deliveries. Removing the pairing still requires an empty outbox. A separate action can explicitly abandon the blocked local outbox after confirming the pairing and exact count. Explain that any attempted delivery may already be on the server. This action never retries, transfers, or recalls a message. Normal authenticated sessions continue to protect uncertain sends during reconciliation.

## Pros and Cons of the Options

- A live check would prevent legitimate offline work and still require a policy for active sessions.
- A platform-only check could miss other readers or fail when native deletion is deferred.
- A durable decision adds a forward migration. It keeps the restriction local to the original installation and permits independent credential cleanup. A client cannot infer a denial it never observed, including on older installations that did not retain it.

## Links

- [Mobile host and interaction contract](../specs/0050-roamie-mobile-host.md)
- [Recovery and failure isolation](../specs/0047-roamie-runtime-recovery.md)
- [Local storage](../specs/0044-roamie-local-storage.md)
