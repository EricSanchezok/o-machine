# Mobile notifications and deployable relay

Artifact-Version: 1
Status: Approved

## Intent

Deliver private wake-up hints for an opted-in mobile installation. Support a common deployment and a self-hosted installation with the same relay software. The foreground Data and Signal connections remain usable without push.

## Contract

- The push extension owns registration, preferences, quiet hours, event filtering, delivery identity and retry state. Bind a registration to an authenticated source and a specific installation and pairing. Re-enrollment invalidates stale credentials and receipts. Channel presence alone does not establish foreground state on another device.
- Consider only eligible committed replies and authorized, followed Bot activity. Backfill, local echoes and unrelated channels must not trigger alerts. Ending a turn does not imply task success. On ambiguous revocation, suspend affected registrations until revalidated.
- The relay accepts authenticated, bounded requests and opaque wake-up hints for authorized targets. Keep provider credentials separate from OMS and pairing credentials. No arbitrary upstream URLs or plaintext chat, names or failure details. Rate-limit sending. Treat provider acceptance, rejection, unknown outcomes and invalid addresses separately. Never broadcast one alert to every provider for a phone.
- Support APNs, FCM, Huawei, Xiaomi, HONOR, OPPO and vivo registrations and sends. Allow compatible UnifiedPush distributors when available. On devices without a working route, preserve foreground chat and explain the limitation. Distinguish absence of consent from a provider failure.
- Check each registration against the current service owner, namespace and approved origin before offering preference edits. Keep local removal available if a check fails. A change of service or relay requires explicit removal and enrollment, including between two trusted origins.
- System presentation uses neutral localized text. On a tap, validate the registration and original pairing, authenticate and obtain authoritative data before opening the destination. Retired links cannot change the active machine. A normal launcher start follows the [mobile host contract](0050-roamie-mobile-host.md).

## Plan

Separate extension policy, platform transport, relay and OS entry points. Support configuration of independent deployments without embedding server secrets into the client.

## Verification

Exercise local enrollment and encrypted delivery with an unreachable proxy for HTTP and an empty proxy exclusion list. Validated numeric loopback HTTP must reach only the selected listener. Keep HTTPS proxy policy unchanged.

Test duplicate and late events, two devices sharing one source, revocation, address rotation, quiet hours, foreground, locked phone, interrupted delivery and tapping an old alert. Exercise the installed app on Google APIs and AOSP images. Report each provider's implementation, build, registration, submission, device receipt, navigation and production approval separately. Missing credentials or hardware defer only the affected verification.

## Evidence

- Built, packaged and installed the [broker](../../extensions/push/README.md) on an isolated OMS. Verified the disabled initial state, a negative health probe and rejection of extra status fields.
- The loopback gateway test runs the real extension with two operator credentials sharing a source and a third on a different source. A recording relay observes one encrypted wake-up for the background device. Backfill, other channels, echoes, duplicate facts and interrupted replies are ignored. Only the original installation can consume that receipt once. Revocation pauses both installations until each reauthenticates.
- Unit tests cover malformed hints, stale registrations, rotation, unknown outcomes, finite retries, quiet windows through a repeated daylight-saving hour and paused recovery. These results cover the OMS boundary only.
- The [relay](../../apps/push-relay/README.md) integration tests check encrypted address storage, quotas, authorization, concurrent requests across reopened connections, lost acknowledgements, stale failure callbacks and Web Push encryption and origin restrictions. Provider payload and outcome tests cover all eight transports.
- The [admission checks](../../apps/push-relay/tests/integration/limits.rs) fill each local and shared quota independently and inspect durable counters. The [broker checks](../../extensions/push/tests/integration/registration.rs) inject failures before and after persisting a verified route, reject a different source, installation or key when recovering a committed route, and check that a stale relay cannot pause a current device. The [retry test](../../extensions/push/tests/integration/end_to_end.rs) advances a monotonic timer ahead of UTC and observes one retry of the same delivery.
- Two isolated relay processes with independent keys and databases ran on loopback. An independent Web Push subscriber confirmed the challenge and decrypted one message for two identical submissions. The other deployment rejected both verification and sending with the first deployment's grant. Revocation disabled further delivery. This exercises self-hosting and the local distributor transport only.
- [Mobile gateway tests](../../apps/roamie/core/tests/integration/notifications/mod.rs) run a real push extension with a recording distributor. They cover approval before address submission, pending enrollment across restart, preferences, explicit opt-out, visibility release, gateway verification before switching, replay, address rotation and unpairing. Background inspection rejects unknown, locked and malformed slots without opening a session.

- A default dual-ABI Android package and ARM64 debug and release builds with all six provider SDKs passed the [merged permission checks](../../apps/roamie/scripts/android-permissions.mjs). An isolated debug package with an added SDK-scoped contacts permission failed verification before installation.
- The [Android distribution](../../apps/roamie/mobile/modules/roamie-native-notifications/README.md) built debug and embedded release APKs against all six Android platform SDKs plus the UnifiedPush connector with synthetic client identifiers. The manifest excludes automatic FCM and HMS initializer providers. New FCM addresses explicitly signal an installation ID. Previously serialized token addresses retain their original HTTP v1 target.
- API 36 Google APIs and AOSP AVDs used a separate test distributor and the real connector, broker and relay. Verified permission denial and recovery, discovery after channel loss, language selection, quiet hours and Bot subscription changes. A background chat reply and a followed Bot reached the AOSP notification tray. Cold notification taps opened the original conversation and Bot. The foreground sender and sleeping recipient test verified neutral swipe-lock presentation and a cold Bot open. Repeated turns inside one minute coalesced.
- Switching the broker between two approved local relay origins exposed a stale registered label. The [gateway regression](../../apps/roamie/core/tests/integration/notifications/mod.rs) requires consent again before sending an address. Both Android images then showed the change. Only the device that opted back in received a followed Bot alert through the second relay. After switching back, tapping a pending alert from that relay kept the app on the main conversation, where the same pairing sent and received a new message.
- Two API 36 emulators paired with separate credentials on the same channel. Each sent a message in turn. In both directions only the background installation received an alert, localized to that phone. Revoking one credential blocked its pending alert and hid its draft. The surviving installation still received and opened a followed Bot notification.
- These device observations cover the local UnifiedPush path. No APNs, FCM or OEM provider account, physical delivery or release approval is implied. The swipe-lock AVD had no passcode.

- Relay fixtures require a generic APNs fallback alert and the service extension flag. The Swift host probe exercised two opt-ins, timeout, explicit removal, late completion, replacement and malformed hints. The service extension passed an application-extension API check using the local Catalyst SDK. APNs registration, system display and tap delivery still require a signed installation and a matching provider account.
