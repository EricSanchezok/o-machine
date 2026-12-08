# Public-Internet Hardening, Domain-Migration Sync, and Token Lifecycle Hygiene

Artifact-Version: 1
Status: Implemented

## Intent

Harden O-Machine's public-internet transport perimeter, zero-RTT domain-migration sync, bearer-token lifecycle, and container first-boot recovery-key handoff across `proto`, `kernel`, `gateway`, `sdk`, `host`, `apps/server` (`oms`), and `apps/cli` (`om`) before cloud container deployment.

Non-goals: server-side remote extension URL fetching / static registry (Wave 2), Sidecar bootstrap token files (Wave 2), streaming blob upload refactoring / Telemetry TTL pruning / `oms backup` (Wave 2), or PostgreSQL / S3-compatible persistence backends (Wave 3).

## Contract

1. **Private blob cache-control (`crates/gateway/src/server/blobs.rs`)**:
   - `GET /v1/blobs/{id}` and `HEAD /v1/blobs/{id}` emit `Cache-Control: private, max-age=31536000, immutable` (never `public`) so shared CDNs and edge proxies never cache authenticated user attachments.
2. **Minimal unauthenticated `GET /healthz` and authenticated `StatusSnapshot.platform` (`proto`, `kernel`, `gateway`, `apps/cli`)**:
   - Unauthenticated `GET /healthz` returns strictly `{ "status": "ok", "machine_id": <optional MachineId> }`, never exposing host OS/architecture (`platform`) or live presence/activity gauges.
   - `proto::control::StatusSnapshot` adds `platform: Option<String>` populated by `kernel` (`proto::current_platform_target()`) on authenticated `"status"`.
   - `om ext install` reads server target `platform` from authenticated `status` instead of `/healthz`.
3. **Zero-dependency bounded-memory rate limiting & `trusted_proxies` (`gateway`, `apps/server`)**:
   - `gateway::protocol` provides pure zero-dependency `IpNet` CIDR parsing (`parse_ip_net`, canonicalizing IPv4-mapped IPv6 addresses) and `resolve_client_ip_from_xff` (ignoring `X-Forwarded-For` unless peer IP matches `trusted_proxies`, and walking `X-Forwarded-For` right-to-left skipping trusted hops to block spoofing).
   - `GatewayServer` serves via `into_make_service_with_connect_info::<PeerSocketAddr>()` (`NoDelayListener` implementing `Connected`) and enforces bounded-RAM (`MAX_TRACKED_IPS = 4096`) per-IP and global token-bucket limits across `GET /v1/identity` (default `30/min` per IP), `POST /v1/pair/redeem` (default `10/min` per IP), and `401` authentication failures (default `20/min` per IP, checked pre-auth and incremented strictly on auth failure so valid high-QPS traffic is never throttled), emitting HTTP `429 Too Many Requests` + `Retry-After` and mapping to `GatewayError::RateLimited`.
   - `[server]` adds `trusted_proxies` (`OMACHINE_TRUSTED_PROXIES`, validated fail-fast via `parse_ip_net`) and `[server.rate_limit]` (`enabled` default `true`, `identity_per_min`, `pair_redeem_per_min`, `auth_failures_per_min`).
4. **Public plaintext HTTP guardrail (`gateway`, `host`, `sdk`, `apps/server`, `apps/cli`)**:
   - `gateway::protocol::is_secure_or_loopback_endpoint` permits `https://`, `wss://`, and local loopback (`localhost`, `127.0.0.0/8`, `[::1]`).
   - `OMachineClient` (`ClientConfig::allow_insecure_http`, default `false`) and `PairOptions::allow_insecure_http` (default `false`) refuse transmitting Bearer tokens or pairing codes over non-loopback plaintext `http://`/`ws://` (`GatewayError::InsecureEndpoint`) unless explicitly opted in.
   - `oms` preflight warns when advertising non-loopback `http://` or binding a non-loopback address without `advertised_endpoints`.
   - `om` adds global `--allow-insecure-http` (`OMACHINE_ALLOW_INSECURE_HTTP`), persists `allow_insecure_http = true` per paired `MachineProfile` in `machines.toml` when paired with that opt-in, and forwards `OMACHINE_ALLOW_INSECURE_HTTP=1` to external companion `om-<name>` CLIs when enabled.
5. **Zero-RTT durable domain-migration endpoint sync (`kernel`, `gateway`, `apps/cli`)**:
   - `GatewayServer` emits `x-o-machine-profile-version` (exposed in CORS `expose_headers`) alongside `x-o-machine-id` from `Gateway::machine_id_and_profile_version()`.
   - `OMachineClient` tracks `known_profile_version` (`AtomicU64`) and an optional `on_identity_updated` callback (`IdentityUpdateHook`); whenever an authenticated HTTP response or WS `101` handshake advertises a strictly newer profile version (with `expected_machine_id` pinned), it executes a single-flight cryptographically verified `GET /v1/identity` fetch, updates `EndpointPool` (promoting verified endpoints while retaining the working endpoint as trailing fallback), and invokes `on_identity_updated`.
   - `apps/cli` persists `profile_version` in `MachineProfile` (`machines.toml`) and wires `on_identity_updated` inside `ConnectionTarget::resolve` to persist migrated endpoints atomically.
6. **Bearer token lifecycle & safe container `RecoveryKey` handoff (`proto`, `kernel`, `gateway`, `apps/server`, `apps/cli`)**:
   - `TokenSummary` and `TokenStore` add optional `created_at`, lock-free `last_used_at` (periodically flushed to `StateStore` by `Kernel::run()` and on shutdown), and optional `expires_at` enforced deterministically against `Kernel`'s `Clock`.
   - Control Plane adds `"token.create"` (`CreateTokenRequest` -> `CreatedToken`) and `"token.rotate"` (`RotateTokenRequest { id, ttl_secs, grace_secs }` -> `RotatedToken`, persisting the replacement token before revoking/tightening the previous token; default `grace_secs = 0` revokes immediately and evicts active sessions; `grace_secs` in `1..=3600` tightens the previous token's `expires_at` for zero-downtime cutover).
   - `om token` adds `create` and `rotate` (automatically persisting rotated `0600` credentials and updated `token_id` into `MachineStore` when rotating the active paired machine's own token) and displays `Created` / `Last Used` / `Expires` columns in `om token list`.
   - `oms serve` and `oms init` add `--recovery-key-file <path>` (`OMACHINE_RECOVERY_KEY_FILE`), atomically writing freshly generated `om-rec-...` keys with POSIX `0600` (refusing paths overlapping `<workspace_dir>`) and suppressing plaintext recovery-key output in stdout logs.

## Plan

1. Add DTOs (`StatusSnapshot.platform`, `TokenSummary` timestamps/expiry, `CreateTokenRequest`/`CreatedToken`, `RotateTokenRequest`/`RotatedToken`) in `crates/proto`.
2. Implement `TokenStore` expiry, lock-free `last_used_at` + periodic flush, `Gateway::{create_token, rotate_token, machine_id_and_profile_version}`, and `"status"` `platform` in `crates/kernel`.
3. Implement `blobs.rs` `Cache-Control: private`, minimal `/healthz`, `IpNet` + `resolve_client_ip` + `RateLimiter`, `x-o-machine-profile-version`, plaintext HTTP guardrail, `on_identity_updated` auto-sync, and `TokensApi::{create, rotate}` in `crates/gateway` and re-export in `crates/sdk` / `crates/host`.
4. Wire `trusted_proxies`, `[server.rate_limit]`, preflight plaintext HTTP warnings, and `--recovery-key-file` in `apps/server`, plus `--allow-insecure-http`, durable `machines.toml` profile sync, `om ext install` `status` platform check, and `om token {create, rotate}` in `apps/cli`.
5. Lock every contract with unit and real loopback TCP/HTTP/WS integration tests, update owning docs/specs, and run the full lint/test/governance matrix.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features server -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features client -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p o-machine-cli --edges normal | grep -E "kernel|oracle|mcp|rmcp|sqlite|axum"` (empty)
- `cargo tree -p gateway --no-default-features --features client --edges normal | grep "kernel"` (empty)
- `node scripts/run-gates.mjs`

## Evidence

- Proto token lifecycle & `StatusSnapshot.platform` contracts: [crates/proto/src/permissions.rs](../../crates/proto/src/permissions.rs), [crates/proto/src/control.rs](../../crates/proto/src/control.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs)
- Kernel token lifecycle (`create`/`rotate`/`expires_at`/lock-free `last_used_at` + periodic/shutdown flush), `machine_id_and_profile_version`, and authenticated `status.platform`: [crates/kernel/src/gateway/auth.rs](../../crates/kernel/src/gateway/auth.rs), [crates/kernel/src/gateway/identity.rs](../../crates/kernel/src/gateway/identity.rs), [crates/kernel/src/gateway/control/auth.rs](../../crates/kernel/src/gateway/control/auth.rs), [crates/kernel/src/gateway/control/runtime.rs](../../crates/kernel/src/gateway/control/runtime.rs), [crates/kernel/src/kernel.rs](../../crates/kernel/src/kernel.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- Gateway private blob cache-control, minimal `/healthz`, `IpNet` + anti-spoofing XFF + bounded-RAM `RateLimiter`, `x-o-machine-profile-version` zero-RTT auto-sync, plaintext HTTP guardrail, and `TokensApi::{create, rotate}`: [crates/gateway/src/protocol.rs](../../crates/gateway/src/protocol.rs), [crates/gateway/src/error.rs](../../crates/gateway/src/error.rs), [crates/gateway/src/server/rate_limit.rs](../../crates/gateway/src/server/rate_limit.rs), [crates/gateway/src/server/mod.rs](../../crates/gateway/src/server/mod.rs), [crates/gateway/src/server/blobs.rs](../../crates/gateway/src/server/blobs.rs), [crates/gateway/src/server/control.rs](../../crates/gateway/src/server/control.rs), [crates/gateway/src/server/identity.rs](../../crates/gateway/src/server/identity.rs), [crates/gateway/src/server/auth.rs](../../crates/gateway/src/server/auth.rs), [crates/gateway/src/client/mod.rs](../../crates/gateway/src/client/mod.rs), [crates/gateway/src/client/endpoints.rs](../../crates/gateway/src/client/endpoints.rs), [crates/gateway/src/client/api/identity.rs](../../crates/gateway/src/client/api/identity.rs), [crates/gateway/src/client/api/tokens.rs](../../crates/gateway/src/client/api/tokens.rs), [crates/gateway/tests/unit/protocol.rs](../../crates/gateway/tests/unit/protocol.rs), [crates/gateway/tests/integration/control_and_blobs.rs](../../crates/gateway/tests/integration/control_and_blobs.rs), [crates/gateway/tests/integration/identity_and_pairing.rs](../../crates/gateway/tests/integration/identity_and_pairing.rs)
- Shared host & SDK propagation (`OMACHINE_ALLOW_INSECURE_HTTP`, token lifecycle re-exports): [crates/host/src/extension.rs](../../crates/host/src/extension.rs), [crates/host/src/fs.rs](../../crates/host/src/fs.rs), [crates/sdk/src/lib.rs](../../crates/sdk/src/lib.rs), [crates/sdk/src/cli.rs](../../crates/sdk/src/cli.rs), [crates/sdk/tests/unit/main.rs](../../crates/sdk/tests/unit/main.rs)
- Server `trusted_proxies`, `[server.rate_limit]`, plaintext HTTP preflight warnings, and `0600 --recovery-key-file` handoff: [apps/server/src/config/schema.rs](../../apps/server/src/config/schema.rs), [apps/server/src/config/validate.rs](../../apps/server/src/config/validate.rs), [apps/server/src/env.rs](../../apps/server/src/env.rs), [apps/server/src/assembly.rs](../../apps/server/src/assembly.rs), [apps/server/src/cli/init.rs](../../apps/server/src/cli/init.rs), [apps/server/src/cli/serve.rs](../../apps/server/src/cli/serve.rs), [apps/server/tests/unit/config.rs](../../apps/server/tests/unit/config.rs), [apps/server/tests/unit/logging_and_cli.rs](../../apps/server/tests/unit/logging_and_cli.rs)
- Follow-up security, RFC, and standards remediations (monotonic token/pairing privilege attenuation, linearizable `TokenStore`, RFC 3986 loopback/redirect hardening, IPv6 `/64` rate limiting, `/livez` & `/readyz`, symlink/overwrite-hardened `--recovery-key-file`, and two-phase `om token rotate`): [0012-cloud-ops-extension-distribution-and-packaging.md](0012-cloud-ops-extension-distribution-and-packaging.md)
- CLI `--allow-insecure-http`, durable `machines.toml` profile auto-sync, `om ext install` authenticated platform check, and `om token {create, rotate}`: [apps/cli/src/env.rs](../../apps/cli/src/env.rs), [apps/cli/src/store.rs](../../apps/cli/src/store.rs), [apps/cli/src/target.rs](../../apps/cli/src/target.rs), [apps/cli/src/cli/mod.rs](../../apps/cli/src/cli/mod.rs), [apps/cli/src/cli/ext.rs](../../apps/cli/src/cli/ext.rs), [apps/cli/src/cli/external.rs](../../apps/cli/src/cli/external.rs), [apps/cli/src/cli/pair.rs](../../apps/cli/src/cli/pair.rs), [apps/cli/src/cli/token.rs](../../apps/cli/src/cli/token.rs), [apps/cli/src/cli/ui/identity.rs](../../apps/cli/src/cli/ui/identity.rs), [apps/cli/src/cli/ui/runtime.rs](../../apps/cli/src/cli/ui/runtime.rs), [apps/cli/tests/unit/layout_and_store.rs](../../apps/cli/tests/unit/layout_and_store.rs), [apps/cli/tests/unit/env_and_cli.rs](../../apps/cli/tests/unit/env_and_cli.rs), [apps/cli/tests/integration/cli_end_to_end.rs](../../apps/cli/tests/integration/cli_end_to_end.rs)
