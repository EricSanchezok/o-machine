# First boot failed after persisting a new identity

Artifact-Version: 1

## Executive summary

Four individually valid relay URLs could overflow one compact pairing address. The daemon persisted a signing identity and a redemption record before encoding the ticket, then exited before delivering the recovery key. A successful restart could load the identity without a second chance to receive that key.

## Summary

A fresh, isolated data directory with four offline loopback relays reproduced the failure. This concerned first-boot delivery and pending grants. No user recovery material was inspected.

## Timeline

The daemon bound a listener, assembled a multi-relay address, created its identity and persisted a ticket. Encoding the raw endpoint then exceeded the one-byte length field. A restart with a shorter address succeeded but treated the identity as existing.

## Root cause

Validation covered each relay URL and binary decoder round trips. It missed the final combined, escaped size and the order of irreversible side effects. Tests using one ready relay missed both the overflow and the timing gap between listener binding and address availability.

## Guardrails

[Pairing codec tests](../../crates/proto/tests/unit/identity.rs) exercise compact endpoint limits. [Daemon regressions](../../apps/server/tests/integration/server_lifecycle/iroh_pairing.rs) verify first-boot recovery delivery after a later failure, rejection before identity creation, pending records after restart and delayed relay publication.
