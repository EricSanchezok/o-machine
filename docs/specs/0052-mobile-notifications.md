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

- **Push extension broker (`om-ext-push`)**: [extensions/push/README.md](../../extensions/push/README.md), [registration.rs](../../extensions/push/tests/integration/registration.rs), and [end_to_end.rs](../../extensions/push/tests/integration/end_to_end.rs) cover disabled-by-default health probes, loopback gateway delivery across multi-installation shared sources, one-time encrypted receipt consumption, revocation suspension, quiet windows across DST transitions, monotonic retry scheduling, and stale-relay isolation.
- **Standalone push relay (`roamie-push-relay`)**: [apps/push-relay/README.md](../../apps/push-relay/README.md) and [limits.rs](../../apps/push-relay/tests/integration/limits.rs) cover encrypted address storage, durable local and shared admission quotas, authorization and cross-deployment grant rejection, lost-acknowledgement recovery, Web Push encryption/origin restrictions, and all eight provider payload and outcome codecs.
- **Mobile client, packaging, and emulator checks**: [notifications/mod.rs](../../apps/roamie/core/tests/integration/notifications/mod.rs) covers explicit consent before address submission, origin-switch re-consent, preference updates, visibility leases, replay rejection, and unpairing; [android-permissions.mjs](../../apps/roamie/scripts/android-permissions.mjs) and [roamie-native-notifications/README.md](../../apps/roamie/mobile/modules/roamie-native-notifications/README.md) cover merged permission allowlists and debug/release builds across all six Android provider SDKs plus UnifiedPush.
- **Remaining physical-device and store boundaries**: Android emulator verification covers the local UnifiedPush test distributor on unlocked/swipe-lock AVDs, and macOS Swift probes cover APNs payload fixtures plus Catalyst extension API checks. Production APNs, FCM, and OEM provider accounts, physical device wake delivery, and store review approvals remain external to automated CI.
