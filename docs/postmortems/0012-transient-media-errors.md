# A proxy error retired a valid pairing

Artifact-Version: 1

## Executive summary

A temporary failure loading one photo sent Roamie back to the pairing screen. The client treated an intermediary's missing machine header as proof that the paired machine had changed. Existing fault tests returned gateway-shaped errors with the correct header. The client now rejects unverified transient errors, invalidates the endpoint verification and keeps the pairing available for a fresh probe.

## Summary

A paired phone had the thumbnail and a working conversation. An HTTP 503 from the preview route stopped both connections and left the machine unavailable. This was reproduced with synthetic data on an isolated Android emulator. No production outage was needed.

## Timeline

Offline page turns succeeded. After reconnection a fault injected ahead of the gateway returned a bare 503. A separate runtime test reproduced the terminal identity state with no network transition. The test kept the original pairing, thumbnail and service available throughout.

## Root cause

The shared HTTP client checked the machine header before interpreting any status. A missing header always raised an identity failure. Roamie correctly retires both planes on an identity failure. The test proxy for ordinary gateway refusals supplied the machine header, so it could never model an upstream outage.

## Guardrails

- [Runtime authentication tests](../../apps/roamie/core/tests/integration/runtime/authentication.rs) require a fresh health probe after an unverified transient error. Missing identity on success and an explicit identity mismatch remain terminal. A potentially delivered Control request retains its unknown outcome.
- [Photo tests](../../apps/roamie/core/tests/integration/runtime/photo_previews.rs) simulate a failed viewer request followed by a failed metadata read. The thumbnail remains available and the next explicit open succeeds in the same session.
- [Control replay tests](../../crates/gateway/tests/integration/http_failover.rs) count writes across endpoints. Only a failure before submission permits automatic failover for a mutation.
