# 0056 — Limit control failover to connection setup

## Status

Accepted
Class: architecture

## Context and Problem Statement

A client can lose a reply after a peer commits a mutation. Control operations include arbitrary extension calls. The caller cannot infer from a retryable network error whether a second call will duplicate the first.

## Decision Drivers

Keep multi-endpoint recovery before submission, preserve identity verification, and expose ambiguous outcomes to callers. Keep the v1 request format compatible with installed peers.

## Considered Options

1. Retry all transient failures on the next healthy endpoint.
2. Require a durable, shared deduplication ledger for every operation.
3. Permit a second control attempt only when the transport proves it failed before submission.

## Decision Outcome

Use the third option. Direct HTTP classifies connection establishment errors. Iroh tracks setup through opening the bidirectional stream and completing the HTTP handshake. Once submission starts, clients report a lost or undecodable result as a non-retryable unknown outcome. Callers can reconcile state before deciding whether another operation is appropriate. Public reads and authenticated idempotent blob transfers retain their own failover policy.

## Pros and Cons of the Options

- A health probe establishes reachability but gives no evidence about prior execution.
- Durable deduplication could recover a lost receipt automatically. It requires an operation identity, retention policy and atomic cooperation from every extension performing side effects.
- Conservative failover works across existing peers. Even read-only control calls can require an explicit retry after an ambiguous failure.

## Links

- [Transport boundary](0055-iroh-quic-transport-layer.md)
- [Control failover tests](../../crates/gateway/tests/integration/http_failover.rs)
