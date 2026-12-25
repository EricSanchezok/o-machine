# Foreground location from paired phones

Artifact-Version: 1
Status: Implemented

## Intent

Let the same personal agent use the location of an Android or iOS phone from Roamie, Homie or another conversation on that machine. Keep [device selection](../decisions/0100-device-location.md) with the agent. Keep map search, directions, tracking, background collection and desktop sensors outside this contract.

## Contract

- Install one optional managed `omachine/location` service advertising `location@1.0`. Use existing Control access and the current pairing. If unavailable, incompatible or unauthorized, leave chat working without sampling, prompting or transmitting location. Preserve existing clients and wire formats.
- Identify each installation separately even when two phones share a message source. Keep the device handle stable within the pairing across service restarts. Report device identity, availability, sample time and uncertainty. A message source can inform the choice. Never merge the devices into a user position, rank a default phone, or substitute another phone.
- Use only the system foreground location permission. On first demand, a visible phone may request it and continue the same request. Respect approximate, denied, temporary and revoked access. Add no app switch, extra approval or background permission.
- With permission, refresh the coarse snapshot on foreground use or outbound text/voice send, with throttling independent of chat delivery. Reduce precision on the phone and transmit monotonic acquisition age (`observed_age_ms`) so the service anchors UTC timestamps on server time regardless of phone wall-clock skew. Keep at most one expiring coarse observation per device in memory. Use a bounded dynamic context (`<device_locations>`) for the main agent, emitting a compact superseding marker when full rows exceed the hook budget. Keep the static prompt independent of phones.
- Let the agent request one fresh fix from a named device. Return its actual precision and time or an actionable failure. A phone in the background, locked or disconnected cannot supply a live fix. Retain only time-labelled approximate information while valid. Cancel outstanding work on session change, loss of access, interruption or timeout. Reject duplicate, mismatched and late results.
- Keep raw fixes out of routine reports, private extension storage, diagnostics, notifications and test evidence. The model receives a successful exact tool result. The existing Foreground history and live stream can carry that result to other sessions on the same machine. Do not claim channel-private delivery.

## Plan

Use authenticated Control calls for bounded device waits and replies, a foreground-only tool and a context hook. Connect the shared Roamie runtime to native sensors through the mobile bindings. Include the daemon in existing bundle, registry and smoke checks.

## Verification

Exercise two installations, isolation, cancellation, expiry and replay against a local gateway. Verify permissions and lifecycle in both mobile hosts. Run root and mobile workspace checks and the repository gates.

Install Roamie on an isolated emulator with a known synthetic position. Drive an actual model through a local OMS and the packaged extension from mobile and another client. Compare selected device, returned accuracy and freshness with the supplied fix. Check no-extension, denial, coarse-only, revoke, lock and reconnect paths. Distinguish simulated positions, Apple build checks and physical hardware evidence.

## Evidence

- [Gateway tests](../../extensions/location/tests/integration/main.rs) verify two installations with one source, explicit targeting, monotonic age anchoring, rollover grace, immediate ghost eviction, budget-overflow superseding markers, expiry, replacement, replay and revocation. [Roamie tests](../../apps/roamie/core/tests/integration/runtime/location.rs) check the outgoing payload, provider caching, `RuntimeChanged` wakeups, cold-sensor retry safety, voice/composition immediate coarse refresh, inactive/unfocused parking, permission downgrade, service replacement and cancellation across backgrounding or a pairing switch. The [capacity test](../../apps/roamie/core/tests/integration/runtime/capacity.rs) keeps a watch open alongside four queries, downloads and cancellation.
- A local OMS with a packaged daemon and Qwen3-4B-Instruct-2507 served a release APK on Android 8 and 16 emulators and the Homie runtime. The selected phone returned two different simulated fixes to Roamie and Homie with 5 m reported uncertainty. Another phone with approximate access returned a rounded observation with 3 km uncertainty. The [Android listener test](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/PhoneLocationTest.kt) verifies monotonic elapsed-time freshness (including whole-second GPS timestamps on Android 8), provider prioritization and coarse window reuse. Only the selected device received the request.
- Chat worked before installation. The first request continued after the system grant. Revocation removed the observation. A denial after timeout was visible on the next turn. Locking during a fix removed the active listener. Disconnection left a dated coarse observation and reconnection allowed a fresh request.
- [Swift host checks](../../apps/roamie/scripts/test-ios-host.mjs) exercised the runtime, ran the deterministic [Apple location observation probe](../../apps/roamie/mobile/tests/apple/LocationProbe.swift), and type-checked Core Location for Mac Catalyst. No iPhone SDK was available. The checks did not exercise the iOS system permission sheet, a physical device or the desktop UI.
