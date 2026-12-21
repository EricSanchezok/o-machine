# 0057 — Project pairing routes from a single device grant

## Status

Accepted
Class: architecture

## Context and Problem Statement

The v1 ticket carries a machine ID, one redemption code, an expiry and endpoint hints. A direct-only client can decode a ticket containing Iroh yet reject the unknown scheme when it builds an endpoint pool. Dynamic relay readiness can also change during the lifetime of a ticket or an identity update.

## Decision Drivers

Keep a single use, expiry and revocation boundary for each grant. Preserve operator edits across relay changes. Keep the kernel independent of QUIC and avoid requiring an upgrade to pair over an existing direct route.

## Considered Options

1. Issue a second ticket for each route set.
2. Issue only direct routes whenever a TCP listener exists.
3. Encode alternate views of the same grant and reconcile host-managed endpoints under the identity lock.

## Decision Outcome

Use the third option. The host owns the routable listener address. The identity sink reconciles it alongside manual addresses inside the same mutation that signs the profile. The v1 encoder checks address capacity before persistence. A direct-only projection and a refreshed startup QR retain the original code and expiry. The advertised host identity and the code are verified independently of the routing hints.

## Pros and Cons of the Options

- Separate tickets make independent revocation possible but leave another unspent grant after a successful pairing.
- Every server has a TCP listener. A loopback listener alone gives a remote device no usable route.
- Projecting one grant preserves both remote access and single-use semantics. Older clients need a reachable direct address and the direct-only view. A printed code cannot acquire a relay hint after printing.

## Links

- [Iroh transport](0055-iroh-quic-transport-layer.md)
- [Pairing and listener contract](../specs/0043-iroh-nat-traversal-transport.md)
- [Daemon lifecycle regressions](../../apps/server/tests/integration/server_lifecycle/iroh_pairing.rs)
