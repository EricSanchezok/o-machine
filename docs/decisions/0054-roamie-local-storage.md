# 0054 — Local durability and credential ownership in Roamie

## Status

Accepted
Class: architecture

## Context and Problem Statement

The app can stop after the gateway accepted a message and before the acknowledgment arrived. An extension can write while a foreground session is suspended. A successful database commit cannot guarantee a successful platform credential deletion.

## Decision Drivers

- Keep the retry identity and exact attachment content available offline.
- Avoid publishing a cursor ahead of its rows or letting an old session undo a newer write.
- Allow platform security and database migrations to evolve independently.

## Considered Options

1. Serialize the entire session on suspension and keep attachments in the cache directory.
2. Use a database plus independently managed staging files and a filesystem recovery journal.
3. Commit staged bytes and durable conversation facts together in SQLite and use a separate native vault.

## Decision Outcome

Choose option 3. A single synchronous storage owner per connection runs off the UI thread. Pairing incarnations and conditional revisions fence independent writers. A history page, delivery changes and its cursor share a transaction. Persist only typed projections and the recovery subset of the session. Use a separate bounded pool of disposable media. Store stable unsigned identifiers as big-endian bytes for ordered comparisons.

Use a fresh opaque credential namespace per pairing. Commit a deletion record with local removal before trying idempotent vault cleanup. A denied or interrupted cleanup remains retryable. Only platform adapters handle native credential protection. The host supplies private, device-local storage and controls file protection and backup exclusions.

## Pros and Cons of the Options

- Suspension snapshots are simple but abrupt termination can skip them and restored transient state can replay effects.
- Separate staging files allow streaming large uploads but require a second recovery protocol for rename, crash and garbage collection.
- SQLite transactions simplify recovery and cross-process coordination. Bounded BLOBs increase WAL traffic and backup size. Native cleanup may require a later unlock.

## Links

- [Domain boundary](0052-roamie-domain-boundary.md), [reply attribution](0053-roamie-reply-attribution.md) and [storage contract](../specs/0044-roamie-local-storage.md).
- SQLite documents [WAL synchronization](https://www.sqlite.org/pragma.html#pragma_synchronous) and the [online backup API](https://www.sqlite.org/backup.html).
- Platform references cover [device-only Keychain accessibility](https://developer.apple.com/documentation/security/ksecattraccessibleafterfirstunlockthisdeviceonly) and [Android Keystore key protection](https://developer.android.com/privacy-and-security/keystore).
