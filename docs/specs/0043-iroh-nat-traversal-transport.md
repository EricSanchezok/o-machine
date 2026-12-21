# Iroh NAT-Traversal Transport (`iroh://`)

Artifact-Version: 1
Status: Implemented

## Intent

Enable O-Machine servers running behind residential or corporate NAT without a public IP or domain to accept authenticated, end-to-end encrypted three-plane connections (Data, Control + Blobs, Extension) from `om`, `Homie.app`, and remote extensions using standard single-use `om://p/...` pairing tickets — with zero `crates/kernel` changes, zero server-route duplication, and privacy-first opt-in defaults.

## Contract

1. **Canonical Endpoint Grammar & Transport Classification (`crates/proto::transport`)**:
   - Canonical `iroh://` URI format: `iroh://<endpoint_id>` or `iroh://<endpoint_id>?relay=<url>[&relay=<url>...]`, where:
     - `endpoint_id` is strictly 64 ASCII hexadecimal characters (32-byte Ed25519 public key), canonicalized to lowercase;
     - `relay` query parameters (at most `MAX_IROH_RELAY_URLS = 4`) are deduplicated, normalized `https://` URLs (or loopback `http://127.0.0.1` / `http://localhost` strictly for local testing), rejected on path segments, fragments, userinfo, unknown query keys, or control/whitespace characters.
   - `IROH_ALPN = b"o-machine/1"` is the single ALPN negotiated by both `GatewayServer::serve_iroh` and `IrohClientDialer`.
   - `EndpointTransport` (`DirectHttps | DirectHttp | Iroh`) classifies static URI strings; `ConnectionTransport` (`DirectHttps | DirectHttp | IrohDirect | IrohRelayed`) reports the live active connection path.
   - `PairingTicket` v1 encodes `iroh://` endpoints via existing `SCHEME_TAG_RAW` (`0x00`) without breaking v0.1.x binary ticket decoding.
2. **Server-Side Iroh Listener (`crates/gateway::server::iroh`, `apps/server`)**:
   - `GatewayServer::serve_iroh(&self, endpoint: iroh::Endpoint)` accepts QUIC connections on `IROH_ALPN`, enforces bounded connection concurrency, wraps each accepted bidirectional QUIC stream into `IrohBiStream`, and serves it through the existing `axum::Router` via `hyper` HTTP/1.1 with `.with_upgrades()`.
   - Every Iroh peer receives a deterministic RFC 4193 IPv6 ULA synthetic `PeerSocketAddr` derived from `SHA-256("omachine:iroh:peer:" || remote_endpoint_id)` inside `fd6f:6d69::/32`. `X-Forwarded-For` headers from Iroh peers are ignored fail-closed, ensuring unforgeable per-peer rate limiting across `Identity`, `PairRedeem`, and `AuthFailure` buckets.
   - `[server.iroh]` (`OMACHINE_IROH_{ENABLED,RELAY_MODE,RELAY_URLS,PUBLISH_DISCOVERY}`) defaults to `enabled = false`, `relay_mode = "default"`, `relay_urls = []`, `publish_discovery = false`.
   - Enabling `[server.iroh]` persists a dedicated `0600` Ed25519 transport private key at `<data-dir>/identity/iroh.key` (separate from KERI `signing.key`) and atomically synchronizes the server's live `iroh://<endpoint_id>[?relay=...]` into KERI-signed `SignedIdentityProfile.endpoints` (re-signing only on actual change and stripping stale `iroh://` entries when disabled).
   - `host.doctor` reports an `iroh_transport` check verifying key permissions (`0600`) and relay configuration when enabled.
3. **Client-Side Single-Track Transport (`crates/gateway::client::{transport,iroh}`, `crates/sdk`, `apps/cli`)**:
   - `ClientTransport` encapsulates HTTP (`reqwest` for `http(s)://`; pooled `IrohClientDialer` + `hyper` HTTP/1.1 for `iroh://`) and WebSocket (`tokio-tungstenite` over TLS/TCP or `IrohBiStream`) in one private choke point so `EndpointPool`, `OMachineClient`, and all 20+ domain sub-clients stay transport-agnostic.
   - `IrohClientDialer` initializes its `iroh::Endpoint` lazily via `tokio::sync::OnceCell` strictly on the first `iroh://` request (zero UDP sockets, relay traffic, or background tasks for pure HTTP/HTTPS clients).
   - `is_secure_or_loopback_endpoint` treats `iroh://` as secure (never prompting `allow_insecure_http`).
   - `OMachineClient::active_transport() -> Option<ConnectionTransport>` reports the active endpoint path to `om status`. `ResilientDataConnection::transport()` samples the connected Data socket independently. Missing selected QUIC paths yield `None`. HTTP setup shares the request deadline and WebSocket setup shares the connect deadline through stream allocation and handshake. [Control requests](../decisions/0056-control-request-replay.md) can switch endpoints only before submission.
4. **Homie Desktop Companion (`apps/homie`)**:
   - `MachineSnapshot.transport: Option<MachineConnectionTransport>` (mirrored via `ts-rs`) reports live transport posture to the UI, rendered as a subtle status pill on connected machines.
   - When `active_endpoint` uses `iroh://`, `resolve_presigned_url` emits a platform-appropriate Tauri `om-blob` custom URI scheme URL (`om-blob://localhost/v1/blobs/{id}` on macOS/Linux; `http://om-blob.localhost/v1/blobs/{id}` on Windows) handled asynchronously in `apps/homie/desktop` via `OMachineClient::blobs()` (including HTTP `Range` support for media seeking), while keeping direct `https://` presigned URLs unchanged for HTTPS servers.

## Plan

1. Add `crates/proto/src/transport.rs` and unit tests; verify `PairingTicket` round-trips.
2. Add feature-gated `iroh-server` and `iroh-client` transports (`iroh_io.rs`, `server/iroh.rs`, `client/transport.rs`, `client/iroh.rs`) in `crates/gateway` and full offline integration tests using `iroh/test-utils`.
3. Expose `iroh-client` through `crates/sdk` and wire `[server.iroh]`, `0600 identity/iroh.key`, `SignedIdentityProfile` auto-sync, `ServerDaemon::serve_iroh`, `host.doctor`, and `oms init` wizard in `apps/server`.
4. Update `apps/cli` (`machines.toml`, env overrides, `om status` transport display) and `apps/homie` (`MachineConnectionTransport`, `om-blob` Tauri protocol, CSP, and UI status pill).
5. Sync `docs/architecture.md` and `docs/development.md`, run full lint, tests, and governance gates, and flip ADR 0055 / Spec 0043 statuses to `Accepted` / `Implemented`.

## Verification

- `cargo test -p proto --all-features`
- `cargo test -p gateway --all-features`
- `cargo test -p o-machine-server --all-features`
- `cargo test -p o-machine-cli --all-features`
- `cargo test --manifest-path apps/homie/Cargo.toml --workspace`
- `pnpm --dir apps/homie/web check`
- `cargo fmt --all -- --check && cargo clippy --workspace --all-targets --all-features -- -D warnings && cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Pure transport contracts & URI/ticket round-trip tests: [`crates/proto/src/transport.rs`](../../crates/proto/src/transport.rs), [`crates/proto/tests/unit/transport.rs`](../../crates/proto/tests/unit/transport.rs) (`cargo test -p proto --all-features`).
- Single-track server & client Iroh QUIC transport + offline loopback `iroh-relay` integration suite (KERI pairing, HTTP Control RPC, streaming Blob upload & `Range` download, Data/Signal/Extension WebSockets, per-`EndpointId` rate-limit isolation, Happy-Eyeballs failover, and live `ConnectionTransport` reporting): [`crates/gateway/src/iroh_io.rs`](../../crates/gateway/src/iroh_io.rs), [`crates/gateway/src/server/iroh.rs`](../../crates/gateway/src/server/iroh.rs), [`crates/gateway/src/client/transport.rs`](../../crates/gateway/src/client/transport.rs), [`crates/gateway/src/client/iroh.rs`](../../crates/gateway/src/client/iroh.rs), [`crates/gateway/tests/integration/iroh_transport.rs`](../../crates/gateway/tests/integration/iroh_transport.rs) (`cargo test -p gateway --all-features`).
- SDK passthrough, `oms` `[server.iroh]` config/`OMACHINE_IROH_*` env overrides, `0600 identity/iroh.key`, automatic KERI `SignedIdentityProfile` endpoint sync, `host.doctor` `iroh_transport` check, and `oms init` wizard + end-to-end daemon lifecycle test: [`crates/sdk/src/lib.rs`](../../crates/sdk/src/lib.rs), [`apps/server/src/config/schema.rs`](../../apps/server/src/config/schema.rs), [`apps/server/src/keystore.rs`](../../apps/server/src/keystore.rs), [`apps/server/src/runtime.rs`](../../apps/server/src/runtime.rs), [`apps/server/src/cli/ops.rs`](../../apps/server/src/cli/ops.rs), [`apps/server/tests/integration/server_lifecycle.rs`](../../apps/server/tests/integration/server_lifecycle.rs) (`cargo test -p o-machine-server --all-features`).
- `om` CLI `OMACHINE_IROH_RELAY_{MODE,URLS}` resolution & `om status` live `Transport` display: [`apps/cli/src/env.rs`](../../apps/cli/src/env.rs), [`apps/cli/src/target.rs`](../../apps/cli/src/target.rs), [`apps/cli/src/cli/ui/runtime.rs`](../../apps/cli/src/cli/ui/runtime.rs), [`apps/cli/tests/unit/env_and_cli.rs`](../../apps/cli/tests/unit/env_and_cli.rs) (`cargo test -p o-machine-cli --all-features`).
- Homie `MachineConnectionTransport` contract & `ts-rs` bindings, `om-blob` async custom URI scheme protocol (`GET`/`HEAD`/`Range` + traversal rejection), CSP, and `MachinesView` transport pill: [`apps/homie/core/src/contract/machine.rs`](../../apps/homie/core/src/contract/machine.rs), [`apps/homie/core/src/runtime/blob.rs`](../../apps/homie/core/src/runtime/blob.rs), [`apps/homie/desktop/src/lib.rs`](../../apps/homie/desktop/src/lib.rs), [`apps/homie/web/src/features/machines/MachinesView.tsx`](../../apps/homie/web/src/features/machines/MachinesView.tsx) (`cargo test --manifest-path apps/homie/Cargo.toml --workspace`, `pnpm --dir apps/homie/web check`).
- [Control submission and response loss](../../crates/gateway/tests/integration/http_failover.rs) exercise both sides of the failover boundary.
- Full repository governance gates & workspace verification: `node scripts/run-gates.mjs`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features`.
- Architecture decision record: [ADR 0055](../decisions/0055-iroh-quic-transport-layer.md)
