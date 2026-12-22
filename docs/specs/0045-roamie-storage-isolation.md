# Roamie storage isolation and failure handling

Artifact-Version: 1
Status: Implemented

## Intent

Harden the [local storage contract](0044-roamie-local-storage.md) before the app and extensions share the device. Preserve durable work across cache eviction, credential delays and input errors.

## Contract

- Upgrade existing databases forward with a verified pre-migration snapshot. Keep staged bytes, history, profiles and queues in the durable database. Discard reproducible media on upgrade. Keep subsequent downloads under the cache root with per-pairing quotas, ordered eviction and independent recovery.
- Cache absence, eviction or corruption must not prevent session recovery. Never reset a durable, foreign or newer database. Reclaim unused durable space explicitly during idle maintenance.
- Distinguish a removed pairing from a live pairing with no results. Protect concurrent reads and deletion, including re-pairing the same channel. Never keep a database transaction open across a native credential read. Preserve serialization of native replacement against retirement.
- Check Android user unlock state before resolving credential paths when supported (the Roamie Android app enforces `minSdkVersion: 26` in [android-build.json](../../apps/roamie/mobile/plugins/android-build.json), while the bridge's `CredentialDirectory` helper retains a pre-Direct-Boot API 23 fallback for library compatibility). Preserve private directory and file permissions and never fall back to less protected storage.
- Reject malformed, duplicate and oversized supplied attachments before running a session operation. Preserve the active session on those errors. Verify exact ownership and completeness inside the enqueue transaction.

## Plan

Apply [ADR 0077](../decisions/0077-roamie-disposable-media.md) in Roamie. Keep network scheduling, platform signing and any change to hands-free attribution outside this increment.

## Verification

Exercise real databases, v1 and v2 fixtures, cache loss, concurrent reads and retirement, stale handles, attachment errors, Android API boundaries and both Rust workspaces. Run the shared gates.

## Evidence

- [Migration tests](../../apps/roamie/core/tests/integration/local_storage/migrations.rs) preserve old send intent, staged data and pre-upgrade backups and verify both maintenance modes.
- [Media tests](../../apps/roamie/core/tests/integration/local_storage/media.rs) exercise independent writers, budgets, cache recovery and foreign database refusal.
- [Credential tests](../../apps/roamie/core/tests/integration/local_storage/credentials.rs) exercise a second connection during native reads, re-pairing and deferred cleanup. [Delivery tests](../../apps/roamie/core/tests/integration/local_storage/delivery.rs) cover malformed media during capture.
- [JVM tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/CredentialDirectoryTest.kt) simulate first unlock and the API 23 fallback. See [native verification](../../apps/roamie/README.md#local-verification) for device-dependent checks.
