# Cryptographic identity, device pairing, multi-endpoint failover, and headless server (`apps/server`)

Artifact-Version: 1
Status: Implemented

## Intent

Give every self-hosted O-Machine instance a globally unique, self-certifying cryptographic identity (`MachineId`) that survives hot-key compromise and VPS/domain migration via KERI-inspired Ed25519 pre-rotation, support mutable Ed25519-signed human profiles (`display_name`, `handle`, `endpoints`), enable headless QR/URI onboarding from an authorized Device A to a new Device B without adding any server web UI, add multi-endpoint sticky failover (`EndpointPool`) to `OMachineClient`, and ship the headless daemon `apps/server` (`o-machine-server`) isolating the hot private key in a POSIX `0600` keystore file.

Non-goals: global DNS/handle registries, peer-to-peer NAT traversal relays, concrete persistent SQLite/PostgreSQL storage drivers (`crates/storage`), or visual client applications (`apps/cli`, `apps/desktop`, `apps/mobile`).

## Contract

1. **Pure serializable identity & pairing contracts (`crates/proto/src/identity.rs`, `crates/proto/src/id.rs`)**:
   - `MachineId` (`om1_<52 lowercase RFC 4648 base32 chars>`) validates strictly on construction and JSON deserialization while sharing `Arc<str>` allocation semantics with `SourceId`, `BlobId`, and `BotId`.
   - `IdentityLog` (`machine_id`, ordered `Vec<KeyEvent>`), `KeyEvent` (`seq`, `KeyEventKind::{Inception, Rotate}`, `created_at_ms`, `current_pubkey`, `next_key_hash`, optional `prev_event_hash`, `signature`), `IdentityProfile` (`version`, `updated_at_ms`, `display_name`, `handle`, `endpoints`), `SignedIdentityProfile`, `FieldPatch<T>` (`Unchanged | Clear | Set(T)` distinguishing omitted vs `null` vs value), `IdentityProfilePatch`, `IdentityChallengeProof`, `IdentitySnapshot`, `PairingTicket` (`om://pair?v=1&data=<base64url>`), `PairingTicketSummary`, `PairingRedeemRequest`, and `PairingRedeemResponse` redact `code` and `token` in `Debug`.
2. **KERI-inspired Ed25519 pre-rotation & single-use pairing store (`crates/kernel/src/identity.rs`, `crates/kernel/src/gateway/pairing.rs`)**:
   - `LocalIdentity::generate` creates an Ed25519 hot signing key (`ed25519-dalek 3.0`, `ZeroizeOnDrop`) plus an offline cold `RecoveryKey` (`om-rec-<base64url>`, never persisted on disk by the server), derives `MachineId` from SHA-256 over the canonical domain-separated `Inception` payload, and signs the initial `SignedIdentityProfile` (`version = 1`).
   - `verify_identity_log`, `verify_signed_profile`, and `verify_identity_challenge` enforce `verify_strict`, hash-chain linkage, pre-rotated `next_key_hash == SHA-256(new_pubkey)`, and `MachineId` self-certification cleanly offline.
   - `LocalIdentity::rotate` requires the matching offline `RecoveryKey` (verifying `SHA-256(recovery_pubkey) == last.next_key_hash`), generates a fresh hot signing key and next `RecoveryKey`, appends a `Rotate` event without changing `MachineId`, and re-signs the profile (`version += 1`).
   - `PairingStore` stores only SHA-256 digests of single-use pairing codes in `StateStore` (`kernel:gateway:pair:*`) and consumes them atomically via `compare_and_set` (`used = true`, `used_at_ms`, `redeemed_by`) before minting a scoped bearer token.
   - `Gateway` exposes `identity.get`, `identity.update_profile`, `pair.create`, `pair.list`, and `pair.revoke` Control Plane RPCs plus `redeem_pairing_code` and `identity_snapshot`.
3. **Public identity/pairing HTTP endpoints & multi-endpoint `OMachineClient` (`crates/gateway`)**:
   - `GET /v1/identity` (optional `?nonce=...`) returns the verified `IdentitySnapshot` with an optional live Ed25519 challenge signature; `POST /v1/pair/redeem` exchanges a single-use pairing code for a scoped bearer token; `GET /healthz` advertises `machine_id`.
   - `EndpointPool` manages ordered candidate HTTP(S) endpoints (`ClientConfig.endpoints`) with sticky active-endpoint preference, dual loopback (`.no_proxy()`) / remote pooled `reqwest 0.13` clients, and parallel `JoinSet` Happy-Eyeballs failover on transport failures.
   - `OMachineClient::pair_from_uri` and `OMachineClient::pair` verify `expected_machine_id`, full `IdentityLog`, `SignedIdentityProfile`, and fresh random `nonce` challenge proof against the server before redeeming the single-use pairing code and returning a configured client bound to `expected_machine_id` and all verified endpoints.
4. **Headless daemon with `0600` key isolation, 4-tier configuration, and modular CLI (`apps/server` / `o-machine-server`)**:
   - `keystore.rs` (`Keystore` handle) and `fs_atomic.rs` enforce POSIX `0700` data directories and crash-safe atomic (`temp -> sync_all -> rename`) `0600` writes for `signing.key`, refusing to boot if `signing.key` has group/other permissions (`mode & 0o077 != 0`), supporting offline signed profile updates (`update_profile_offline`) and offline KERI key rotation (`rotate_offline`) while never writing `RecoveryKey` to disk.
   - `config/{schema,env,validate,mod}.rs` (`DaemonConfig`) enforces a strict 3-tier source-of-truth boundary (`schema_version = 1`, `#[serde(deny_unknown_fields)]`, `[server]`, `[storage]` tagged enum starting with `backend = "in_memory"`, `[kernel]`, `[oracle]`, excluding `[identity]` because `identity_profile.json` is its sole cryptographic authority), deterministic 4-tier precedence (`Default < config.toml < OMACHINE_* env < CLI flags`), fail-fast `validate()`, atomic starter writes, and redacted `Debug` / `config show`.
   - `assembly.rs` isolates concrete `StorageBundle` / `OracleRouter` wiring and `PreflightReport` diagnostics; `runtime.rs` (`ServerDaemon`, `DaemonStartOptions`, `BootstrapPairingPolicy::{AutoIfNoTokens, Always, Never}`) manages TCP binding, automatic first-device QR minting when `Gateway::token_count() == 0`, profile sync on shutdown, and `SIGINT`/`SIGTERM` graceful draining.
   - `cli/{mod,init,serve,config,identity,ui}.rs` ships `o-machine-server {init, serve, config {validate|show}, identity {show|update|rotate-key}}`, preserving the `OnboardingMode::{NonInteractive, Interactive}` + `InitParams` seam for both headless automation and future interactive SSH wizards alongside Unicode terminal QR rendering (`cli/ui.rs`).

## Plan

1. Align repository-wide naming symmetry (`OMachineClient`, `ClientConfig`, `ServerConfig`, `DataClientFrame`/`DataServerFrame`, `CapabilityNodeFrame`/`CapabilityServerFrame`, `ResilientDataConnection`/`ResilientCapabilityConnection`, `handle_data_frame`, `route_aliases`), consolidate SHA-256 on `sha2 0.11`, and extend `scripts/verify-rust-hygiene.mjs` to scan both `crates/` and `apps/`.
2. Implement pure serializable identity & pairing contracts in `crates/proto`.
3. Implement KERI-inspired Ed25519 identity authority, single-use CAS `PairingStore`, and `identity.*`/`pair.*` Control Plane RPCs in `crates/kernel`.
4. Implement `GET /v1/identity`, `POST /v1/pair/redeem`, `EndpointPool`, and `OMachineClient` pairing/identity flows in `crates/gateway`.
5. Implement `apps/server` (`o-machine-server`), verify unit + integration + 5x soak + CLI smoke checks + governance gates, and synchronize documentation.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features server -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features client -- -D warnings`
- `cargo test --workspace --all-features`
- `for i in 1 2 3 4 5; do cargo test -p gateway --test integration && cargo test -p o-machine-server --test integration || exit 1; done`
- `node scripts/run-gates.mjs`

## Evidence

- Pure serializable identity & pairing contracts: [crates/proto/src/id.rs](../../crates/proto/src/id.rs), [crates/proto/src/identity.rs](../../crates/proto/src/identity.rs), [crates/proto/tests/unit/identity.rs](../../crates/proto/tests/unit/identity.rs)
- Kernel KERI pre-rotation identity, pairing store, and Control Plane RPCs: [crates/kernel/src/identity.rs](../../crates/kernel/src/identity.rs), [crates/kernel/src/gateway/pairing.rs](../../crates/kernel/src/gateway/pairing.rs), [crates/kernel/src/gateway/session.rs](../../crates/kernel/src/gateway/session.rs), [crates/kernel/src/gateway/control.rs](../../crates/kernel/src/gateway/control.rs), [crates/kernel/tests/unit/identity.rs](../../crates/kernel/tests/unit/identity.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- Gateway public identity/pairing routes, `EndpointPool`, and `OMachineClient` pairing/identity API: [crates/gateway/src/server/identity.rs](../../crates/gateway/src/server/identity.rs), [crates/gateway/src/server/mod.rs](../../crates/gateway/src/server/mod.rs), [crates/gateway/src/client/endpoints.rs](../../crates/gateway/src/client/endpoints.rs), [crates/gateway/src/client/mod.rs](../../crates/gateway/src/client/mod.rs), [crates/gateway/tests/integration/identity_and_pairing.rs](../../crates/gateway/tests/integration/identity_and_pairing.rs)
- Headless server daemon (`apps/server` / `o-machine-server`): [apps/server/Cargo.toml](../../apps/server/Cargo.toml), [apps/server/src/lib.rs](../../apps/server/src/lib.rs), [apps/server/src/main.rs](../../apps/server/src/main.rs), [apps/server/src/error.rs](../../apps/server/src/error.rs), [apps/server/src/fs_atomic.rs](../../apps/server/src/fs_atomic.rs), [apps/server/src/config/mod.rs](../../apps/server/src/config/mod.rs), [apps/server/src/config/schema.rs](../../apps/server/src/config/schema.rs), [apps/server/src/config/env.rs](../../apps/server/src/config/env.rs), [apps/server/src/config/validate.rs](../../apps/server/src/config/validate.rs), [apps/server/src/keystore.rs](../../apps/server/src/keystore.rs), [apps/server/src/assembly.rs](../../apps/server/src/assembly.rs), [apps/server/src/runtime.rs](../../apps/server/src/runtime.rs), [apps/server/src/cli/mod.rs](../../apps/server/src/cli/mod.rs), [apps/server/src/cli/init.rs](../../apps/server/src/cli/init.rs), [apps/server/src/cli/serve.rs](../../apps/server/src/cli/serve.rs), [apps/server/src/cli/config.rs](../../apps/server/src/cli/config.rs), [apps/server/src/cli/identity.rs](../../apps/server/src/cli/identity.rs), [apps/server/src/cli/ui.rs](../../apps/server/src/cli/ui.rs)
- Headless server unit & lifecycle integration suites: [apps/server/tests/unit/main.rs](../../apps/server/tests/unit/main.rs), [apps/server/tests/unit/config.rs](../../apps/server/tests/unit/config.rs), [apps/server/tests/unit/keystore_and_ui.rs](../../apps/server/tests/unit/keystore_and_ui.rs), [apps/server/tests/integration/main.rs](../../apps/server/tests/integration/main.rs), [apps/server/tests/integration/server_lifecycle.rs](../../apps/server/tests/integration/server_lifecycle.rs)
