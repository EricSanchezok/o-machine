# Roamie runtime recovery and failure isolation

Artifact-Version: 1
Status: Implemented

## Intent

Preserve the selected pairing across recoverable local failures and keep independent work moving under the [runtime contract](0046-roamie-runtime.md).

## Contract

- Keep the selected pairing in memory when opening or reloading a session fails with locked credentials or temporary storage contention. Wait for unlock on a locked vault. Respect cancellation, switch, removal and shutdown. Resume with a new generation and committed data.
- Use separate storage and network counters under the configured retry policy. A successful local open resets storage retries. Clear network retries after synchronization has resolved any uncertain sends. Retry temporary local storage failures in the foreground even when offline. Suspend network retries while offline and automatic session recovery outside the foreground. Keep the retry budget across interruptions.
- Treat loss of authentication or identity on any current authenticated channel as a session failure. Stop transmission and automatic recovery. Isolate ordinary permission errors and ignore obsolete callbacks.
- Give each staged attachment an independent retry budget and deadline. Keep failed parts observable and retryable. Allow an earlier part that fits to retry on request or at its deadline while a later part waits for capacity. Preserve the upload bound, ordered sends and existing host entry points.
- Collect Bot changes for one fixed 100 ms window from the first change after a refresh. A steady stream must still produce refreshes.

## Plan

Keep ownership in the Roamie worker and its scoped tasks. Use the existing SDK, protocol, vault and local schema. Document the failure boundaries in [ADR 0079](../decisions/0079-roamie-recovery-ownership.md).

## Verification

Run focused regressions with real storage, a lockable test vault, a loopback gateway and controlled response ordering. Run both Rust workspaces and governance gates.

## Evidence

- [Activation tests](../../apps/roamie/core/tests/integration/runtime/activation.rs) cover first unlock, repeated offline writer timeouts, foreground recovery, conflicting durable writes, selection changes, cancellation and retirement.
- [Authentication tests](../../apps/roamie/core/tests/integration/runtime/authentication.rs) exercise HTTP rejection, Signal subscription, roster refresh, continuing Bot activity and a response racing reconnection.
- [Upload tests](../../apps/roamie/core/tests/integration/runtime/uploads.rs) control completion order, retry exhaustion, manual recovery, discard and failure visibility for multiple parts. [Capacity tests](../../apps/roamie/core/tests/integration/runtime/capacity.rs) cover earlier manual and timed retries under memory pressure.
