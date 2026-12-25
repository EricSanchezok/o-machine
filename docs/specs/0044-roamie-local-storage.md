# Roamie local storage and restart recovery

Artifact-Version: 1
Status: Implemented

## Intent

Make the [mobile session contract](0054-roamie-session-reliability.md) durable across app and extension lifetimes. Keep local storage inside Roamie and leave the network runtime, generated bindings and app lifecycle to their respective layers.

## Contract

- Open only an identified Roamie database in a host-selected private directory. Use WAL, foreign keys, durable commits, forward-only schema upgrades and a verified pre-upgrade snapshot. Refuse corrupt, foreign and newer stores without resetting data.
- Scope data by the verified machine and source and fence stale writes across processes and re-pairing. Store typed profiles, preferences, safe Bot activity and projected chat rows. Preserve unsigned ID order and exclusive backwards pagination. Never store raw gateway frames, pairing material, signed access URLs or runtime device state as metadata.
- Persist each accepted send with its staged bytes and persist each attempt before releasing its frame. Restore the original order, priority, content, references and retry identity after interruption. Cache eviction must never drop staged bytes. Advance the synchronized cursor, projected history and delivery reconciliation in one transaction. Expose no failed write as a successful transition.
- Inject platform secret storage. Keep bearer credentials and push private keys out of SQLite, backups, snapshots and diagnostics. Distinguish missing, locked and failed reads. Reject removal while deliveries remain. Retire credential slots durably before removing native values and make cleanup retryable without affecting a new pairing.
- Keep the domain free of I/O. Recovery requires fresh host authentication and session scope. It cannot transmit, resume recording or trigger speech.

## Plan

Implement [ADR 0075](../decisions/0075-roamie-local-storage.md) in the independent mobile workspace. Provide native Keychain and Android Keystore adapters, with platform composition owned by the mobile host.

## Verification

Exercise isolated file-backed databases, abrupt process exit, a loopback gateway, competing writers, upgrade failures, rollback, corrupted state, pending media, cache quotas, credential failures and redaction. Check both workspaces and repository gates. Distinguish host compilation from signed-device testing.

## Evidence

- [Upgrade fixtures](../../apps/roamie/core/tests/integration/local_storage/migrations.rs) cover schema identity, live WAL snapshots, existing serialized rows and rollback.
- [Delivery recovery](../../apps/roamie/core/tests/integration/local_storage/delivery.rs) exercises abrupt process exit, concurrent writers and attachment ownership. [Loopback delivery](../../apps/roamie/core/tests/integration/runtime/delivery.rs) verifies the original retry frame against a real gateway.
- [History transactions](../../apps/roamie/core/tests/integration/local_storage/history.rs) cover rollback, full-width identifiers, stale receipts, paging and machine isolation.
- [Vault isolation](../../apps/roamie/core/tests/integration/local_storage/credentials.rs) covers failed deletion, redaction and re-pairing. The [Android envelope tests](../../apps/roamie/mobile/modules/roamie-core-bridge/android/src/test/java/dev/omachine/roamie/bridge/CredentialEnvelopeTest.kt) exercise authenticated storage with a JVM test key. Signed-device checks belong to [host verification](../../apps/roamie/README.md#local-verification).
