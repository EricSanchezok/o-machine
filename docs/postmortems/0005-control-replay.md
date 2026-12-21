# Lost responses replayed control operations

Artifact-Version: 1

## Executive summary

A single control call could execute twice on a multi-endpoint machine. A failed response read looked like a failed connection. The regression suite covered endpoint availability but never counted committed writes after an interrupted reply.

## Summary

A loopback reproduction with a shared counter observed two increments for one client request. This was reproduced from both the v0.1.2 client source and the Iroh integration. No production incident was established.

## Timeline

The first endpoint read the POST, incremented the counter and closed during the success body. The client probed healthy candidates, repeated the POST and reported a single success.

## Root cause

The retry flag only excluded timeouts. Other transient failures retained the same retry eligibility before and after sending the request. The original tests exercised refusal and identity mismatch before submission, where switching endpoints is safe.

## Guardrails

[Control failover tests](../../crates/gateway/tests/integration/http_failover.rs) count submissions on a truncated success and a refused connection. [Decision 0056](../decisions/0056-control-request-replay.md) defines the boundary.
