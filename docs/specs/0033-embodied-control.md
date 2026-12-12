# Body control and execution provenance

Artifact-Version: 1
Status: Approved

The owner approved the S0 implementation and acceptance plan on 2026-12-12, including a single coordinated Body protocol change and a Body-declared disconnect policy.

## Intent
Protect interrupted decisions and local overrides across games, simulated devices and physical adapters. Keep the kernel, model drivers and binary media framing independent of actuator policy.

## Contract
- Use om-body/0-beta throughout. Reject incompatible handshakes. One ordered control command replaces stop and covers pause, hold and explicit release. A release never resumes a cancelled action or bypasses a local interlock.
- The Body owns a control revision distinct from directive revision, perception sequence and command sequence. Discrete, structured and continuous decisions retain their original control revision and frame. Bind tool requests at dispatch. Reject outdated actuation even if an intervening local action has already ended.
- Preserve command acknowledgements separately from physical outcomes. Admission may be deferred, stale or rejected. Reconsider from fresh evidence after interruption. Keep the latest interruption visible beyond a single frame.
- On transport loss cancel remote work. Default to safe stop. Only explicitly declared local protection may continue, subject to existing holds and local safety requirements.

## Plan
Synchronize the extension, reference clients and SDKs. Use the ordered transport for authority changes and local execution ownership for final cancellation checks.

## Verification
Exercise stale replies across preemption, same-directive reuse, pause, hold, release, reconnection, human takeover and acknowledgement delivery for discrete and continuous execution. Run the workspace lint, test and governance suites.

## Evidence
Pending implementation. See the [extension scenarios](../../extensions/embodied/tests/integration/scenarios.rs).
