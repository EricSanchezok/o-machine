# Address derived images separately from originals

## Status

Accepted
Class: architecture

## Context and Problem Statement

An attachment can be large enough to delay every visible tile. Original routes accept extra query parameters. Sending a size hint on that route to a server that ignores it could silently fetch a full original. Launching a decode per tile can also exhaust the host.

## Decision Drivers

Keep old clients working. Keep bytes private and bounded on a slow link. Protect originals, ephemeral expiration and session isolation. Make one media contract available to both companion apps.

## Considered Options

1. Fetch originals and resize independently on every device.
2. Store thumbnails as public, permanently pinned blobs.
3. Negotiate disposable renditions with separate addresses and memory budgets.

## Decision Outcome

Use option 3. The authenticated metadata response advertises preview support. A dedicated route identifies the size class. The response binds source, class, version, encoded type and derivative digest. A preview cannot satisfy an original read. A cache hit requires a live grant and the original to exist. The gateway admits a bounded number of requests and limits background thumbnail work separately from viewer decoding. Each lane rechecks the cache after admission. Rendered bytes contain no original metadata.

Roamie extends [the conversation preview policy](0088-roamie-conversation-previews.md) to visible library tiles. Quotes, neighbors and offscreen cells still cannot initiate a transfer. Desktop uses its own session-bound media handles. Explicit exports always fetch original content.

## Pros and Cons of the Options

- Local resizing works with legacy services but transfers and decodes a full file on a cold cache.
- Permanent renditions are cheap to retrieve but need new owners, removal rules and access grants.
- Disposable renditions cap network and decode cost without a durable data migration on the server. Cache eviction or restart requires regeneration. Unsupported containers keep the explicit file path.

## Links

- [Attachment contract](../specs/0060-conversation-attachments.md)
- [Gateway rendering](../../crates/gateway/src/server/blobs/previews.rs) and [preview negotiation tests](../../crates/gateway/tests/integration/blob_previews.rs)
- [Verified original downloads](0089-blob-downloads.md)
