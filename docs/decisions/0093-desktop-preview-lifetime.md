# Scope desktop preview reuse to the paired session

## Status

Accepted
Class: architecture

## Context and Problem Statement

A tile and a detail view can request the same photo concurrently. A second render can also follow a reconnect to the same machine. Both direct and Iroh sessions serve previews through a local scheme. Preserving URLs for reuse alone leaves the WebView responsible for private bytes and stale grants.

## Decision Drivers

Reduce repeated network transfers. Keep a bounded memory footprint and isolate machines, session generations and original grants. A new preview cannot change the lifetime of an existing original. A retry needs to recover from failed reads.

## Considered Options

1. Allow the WebView to cache successful local protocol responses.
2. Store derivatives with original files on disk.
3. Share bounded encoded previews within the authenticated desktop session.

## Decision Outcome

Use option 3. Keep the local protocol private and uncached by the WebView. Check the requested grant before reuse and after waiting. The active session owns inspection results and a separate initialization cell for each size. Successful reads and confirmed unsupported previews can be reused for a short time. Reads that fail or are cancelled can start again. Separate handle pools keep browsing independent from original renewal.

## Pros and Cons of the Options

- WebView caching needs little native code but can serve the response without rechecking the session and hides eviction from the runtime.
- Disk caching survives restarts at the cost of persistent private derivatives and an additional cleanup policy.
- Session memory is shared across components and released on disconnect. The first read after reconnect pays the network cost again. A previously delivered derivative can remain visible in the same session until its short local lifetime expires.

## Links

- [Preview negotiation](0090-blob-previews.md)
- [Desktop preview cache](../../apps/homie/core/src/runtime/blob/previews.rs)
- [Counted transport tests](../../apps/homie/core/tests/integration/preview_cache.rs)
