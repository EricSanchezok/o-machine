# Stream verified original downloads in the gateway client

## Status

Accepted
Class: architecture

## Context and Problem Statement

A responsive link can need more than a normal request deadline to deliver an attachment. Fetching one range at a time adds a round trip per block. Replaying a request after a sink has already accepted bytes would duplicate a prefix.

## Decision Drivers

Keep memory bounded for file sinks, preserve endpoint verification and cancellation on direct HTTP and Iroh, and distinguish a slow transfer from a stalled one.

## Considered Options

1. Extend every HTTP timeout and buffer the response.
2. Request consecutive fixed-size ranges.
3. Stream a full response and resume only a missing suffix.

## Decision Outcome

Use option 3. The gateway owns framing, header and idle deadlines, a size-based transfer budget, validated range recovery and content-address verification. Endpoint selection can retry the open before the consumer sees data. After a partial read the only legal continuation starts exactly at the delivered offset. The caller owns temporary output and publishes it only on success. In-memory callers use the same verification path.

## Pros and Cons of the Options

- A global timeout increase delays unrelated failures and still allocates complete responses.
- Fixed ranges bound buffers but serialize latency and repeatedly authorize a healthy transfer.
- Resuming a stream keeps the normal path to one request. It requires provisional writes and retaining the running digest until the transfer finishes. Cancelling deliberately discards that state.

## Links

- [Attachment contract](../specs/0060-conversation-attachments.md)
- [Gateway download implementation](../../crates/gateway/src/client/api/blobs/download.rs) and [transport tests](../../crates/gateway/tests/integration/blob_download.rs)
- [Replay boundaries](0056-control-request-replay.md)
