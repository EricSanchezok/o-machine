# 0055 — Independent lifetime for downloaded Roamie media

## Status

Accepted
Class: architecture

## Context and Problem Statement

Rebuildable media can dominate a mobile database and its migration snapshots. Clearing rows can leave their space allocated. A device can also reclaim its cache directory while the app is suspended.

## Decision Drivers

- Protect offline delivery and avoid backing up reproducible downloads.
- Preserve ordered, quota-based eviction across the app and extensions.
- Keep schema upgrades and storage maintenance predictable on a constrained device.

## Considered Options

1. Retain downloads in the durable file and compact periodically.
2. Maintain individual content files and a separate metadata index.
3. Place a disposable SQLite database under the host cache directory.

## Decision Outcome

Choose option 3. Keep pending uploads in the same transaction as their intents. Open the media database on demand, key rows by pairing incarnation and serialize eviction with insertion. Discard old downloads during migration after snapshotting the complete old database. Reclaim durable space during explicit idle maintenance so normal session startup does not require a second full database rewrite.

## Pros and Cons of the Options

- A single file provides cascading deletion but couples cache traffic, disk usage and every migration backup.
- Individual files support streaming large objects but require reconciliation after partial writes and external eviction.
- A separate SQLite file retains ordering and bounded eviction with one transaction. It adds a second database lifecycle and separate removal cleanup. A cache miss may require another download.

## Links

- [Local durability and credential ownership](0054-roamie-local-storage.md) and [isolation contract](../specs/0045-roamie-storage-isolation.md).
- SQLite documents [auto-vacuum modes](https://www.sqlite.org/pragma.html#pragma_auto_vacuum), [compaction](https://www.sqlite.org/lang_vacuum.html) and [online backups](https://www.sqlite.org/backup.html).
