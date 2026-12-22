# 0061 — Server time for Roamie media links

## Status

Accepted
Class: architecture

## Context and Problem Statement

A media ticket carries an absolute server expiry. A device clock ahead of the server can reject a fresh ticket. A device clock behind the server can hide a shorter bearer lifetime. The client already verifies a nonce challenge during authentication.

## Decision Drivers

- Preserve the server's authority over ticket expiry and avoid dependence on device clock settings.
- Avoid an extra request for each visible renderer.
- Keep credentials and time estimates local to one authenticated connection.

## Considered Options

1. Count down the requested lifetime from the start of the presign call.
2. Add a server issuance time to the shared receipt.
3. Anchor elapsed time to a verified identity challenge on the current transport.

## Decision Outcome

Choose option 3. Take the signed timestamp from the SDK's verified proof. Measure elapsed time from the start of the challenge to charge the full round trip against the remaining lifetime. Cap that interval by the duration requested at presign. Use the device wall clock only to detect divergence from monotonic elapsed time. Readers share a new challenge on demand after a discontinuity or when the sample ages out. Each new transport authenticates independently.

## Pros and Cons of the Options

- A request countdown is inexpensive but can exceed an earlier expiry imposed by the bearer.
- An issuance timestamp gives a per-ticket reference but requires a shared protocol change and another strategy for older servers.
- The challenge works with existing servers. It can cause early renewal on slow connections and a stale sample adds one challenge. Server refusals remain authoritative between samples.

## Links

- [Media lifetime](0058-roamie-conversation-and-media.md) and [media contract](../specs/0048-roamie-conversation-media.md).
- [Identity verification](../../crates/gateway/src/client/api/identity.rs), [ticket issuance](../../crates/kernel/src/gateway/auth.rs) and [mobile time estimate](../../apps/roamie/core/src/runtime/server_clock.rs).
