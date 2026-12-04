# Three-plane HTTP/WebSocket transport server, reusable client SDK, and wire codec (`crates/gateway`)

Artifact-Version: 1
Status: Implemented

## Intent

Implement O-Machine's pure network transport layer (`crates/gateway`) binding [`kernel::gateway::Gateway`](../../crates/kernel/src/gateway/mod.rs) to real HTTP/WebSocket sockets (`server` feature) alongside a reusable full-platform async Rust client SDK (`client` feature) and a shared extensible `WireCodec` framing seam (always available). Platform-specific channel bridges (Feishu, WeChat, Telegram, Slack) remain outside `crates/gateway` under `extensions/channels/` and consume `OMachineClient` over standard three-plane transport.

Non-goals: executable startup/CLI/daemon wiring (`apps/server`, `apps/cli`, `apps/node`), concrete persistence drivers (`crates/storage`), or third-party IM channel adapters (`extensions/channels/`).

## Contract

1. **Shared extensible `WireCodec`, protocol helpers, and errors (`codec.rs`, `protocol.rs`, `error.rs`)**:
   - `WireCodec` separates transport encoding/compression/encryption cleanly from `proto::wire` frames; ships with `JsonCodec` (`o-machine.v1`, UTF-8 text frames) and `GzipJsonCodec` (`o-machine.v1.gzip`, binary frames guarded against decompression bombs via `GzDecoder::take(max_decoded_bytes + 1)`). Future custom compression or AEAD encryption plugs into `WireCodec` with zero `proto` or `kernel` changes.
   - `parse_ws_subprotocols` negotiates codec preference order and extracts browser-compatible `bearer.<token>` secrets while **strictly never** echoing any `bearer.*` token back in `echo_subprotocol` (`101 Switching Protocols`), rejecting unknown subprotocol versions before upgrade.
   - `ByteRange::parse` implements RFC 9110 single-range (`bytes=start-end`, `bytes=start-`, `bytes=-suffix`) parsing with exact `416 Range Not Satisfiable` and multi-range rejection; `is_loopback_endpoint` identifies loopback endpoints (`localhost`, `127.0.0.0/8`, `[::1]`) cleanly.
2. **Feature-gated three-plane `axum 0.8` server (`server/` behind `server` feature)**:
   - Mounts `GET /healthz` (unauthenticated lock-free metrics snapshot + optional `machine_id`), `GET /v1/identity` (unauthenticated self-certifying `IdentitySnapshot` with optional `?nonce=` Ed25519 challenge proof), `POST /v1/pair/redeem` (single-use pairing ticket redemption), `POST /v1/control` (JSON RPCs with configurable body limit), `POST/HEAD/GET /v1/blobs` (zero-Base64 raw binary upload `201`, `O(1)` `HEAD`, full `200`, conditional `If-None-Match` `304`, RFC 9110 `Range` `206` / `416`, strong `ETag`, `Cache-Control: private, max-age=31536000, immutable`), `WS /v1/data` (full-duplex Data Plane), and `WS /v1/extension` (unified Extension Plane serving all 4 Upcalls with `register_timeout` first-frame `Register` handshake and `Registered` confirmation).
   - Enables `TCP_NODELAY` on every accepted socket (`NoDelayListener`), authenticates strictly pre-upgrade via `Authorization: Bearer` or `Sec-WebSocket-Protocol` `bearer.<token>` (never `?token=` URL query strings), runs split reader/writer tasks with Ping/Pong dead-peer eviction (`ping_interval` / `pong_timeout`), per-frame `write_timeout`, pending outbound flush before reader-triggered teardown, and coordinated `CancelToken` graceful `Close(1001)` draining.
   - Reuses [`kernel::gateway::Gateway::head_blob`](../../crates/kernel/src/gateway/mod.rs) and [`kernel::gateway::Gateway::download_blob_range`](../../crates/kernel/src/gateway/mod.rs) for `O(1)` metadata checks and true partial-slice reads.
3. **Feature-gated full-platform reusable Rust client SDK (`client/` behind `client` feature)**:
   - `OMachineClient` provides pooled multi-endpoint `EndpointPool` HTTP access (`healthz`, `fetch_identity`, `update_identity_profile`, `create_pairing_ticket`, `list_pairing_tickets`, `revoke_pairing_ticket`, single-track `pair` / `pair_from_uri` over `PairOptions`, `control`, `upload_blob`, `head_blob`, `download_blob`, `download_blob_range`) with sticky active-endpoint selection, parallel Happy-Eyeballs transport failover across candidate URLs, `TCP_NODELAY`, automatic `.no_proxy()` on loopback endpoints to prevent OS proxy blackholing, full `Error::source()` chain formatting, and redacted `Debug` output for `ClientConfig.token`.
   - `DataConnection` (`send(idempotency_key, parts, priority)` + `send_frame`) and `ExtensionConnection` dial `tokio-tungstenite 0.30` (`rustls-tls-webpki-roots`, `disable_nagle = true`) with symmetric `WireCodec` negotiation, client-side Ping/Pong liveness watchdogs, write timeouts, and optional browser-mode `auth_via_subprotocol`.
   - `ResilientDataConnection` wraps `DataConnection` with Exponential Backoff + Full Jitter (`ReconnectPolicy`), monotonic `last_seen_event_id` cursor tracking across `Ack`/`Event`/`Sync`, and automatic post-reconnect `DataClientFrame::Sync` catch-up; `ResilientExtensionConnection` and `ExtensionClient` wrap `ExtensionConnection` with automatic reconnect, live capability/observe state re-registration triggering seamless monotonic `epoch` takeover, concurrent Upcall dispatch, and typed 5-Syscall helpers (`syscall.rs`).

## Plan

1. Add `head_blob` and `download_blob_range` helpers to `kernel::gateway::Gateway` and wire `crates/gateway` plus `axum 0.8`, `tower-http 0.6`, `tokio-tungstenite 0.30`, `futures-util 0.3`, and `rand 0.10` into workspace dependencies.
2. Implement always-available `error`, `protocol`, and `codec` modules.
3. Implement feature-gated `server` (`mod`, `auth`, `ws`, `data`, `extension`, `control`, `blobs`) and `client` (`mod`, `ws`, `data`, `extension`, `control`, `syscall`, `sdk`) modules.
4. Verify all four Cargo feature combinations (`all-features`, `no-default-features`, `server`, `client`), offline unit tests, real loopback TCP/HTTP/WS end-to-end integration tests, 5x flake-free soak, and repository governance gates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features server -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features client -- -D warnings`
- `cargo test --workspace --all-features`
- `for i in 1 2 3 4 5; do cargo test -p gateway --test integration || exit 1; done`
- `node scripts/run-gates.mjs`

## Evidence

- Kernel blob helpers & crate facade/foundations: [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/gateway/Cargo.toml](../../crates/gateway/Cargo.toml), [crates/gateway/src/lib.rs](../../crates/gateway/src/lib.rs), [crates/gateway/src/error.rs](../../crates/gateway/src/error.rs), [crates/gateway/src/protocol.rs](../../crates/gateway/src/protocol.rs), [crates/gateway/src/codec.rs](../../crates/gateway/src/codec.rs)
- Three-plane `axum 0.8` server: [crates/gateway/src/server/mod.rs](../../crates/gateway/src/server/mod.rs), [crates/gateway/src/server/auth.rs](../../crates/gateway/src/server/auth.rs), [crates/gateway/src/server/ws.rs](../../crates/gateway/src/server/ws.rs), [crates/gateway/src/server/data.rs](../../crates/gateway/src/server/data.rs), [crates/gateway/src/server/extension.rs](../../crates/gateway/src/server/extension.rs), [crates/gateway/src/server/control.rs](../../crates/gateway/src/server/control.rs), [crates/gateway/src/server/blobs.rs](../../crates/gateway/src/server/blobs.rs), [crates/gateway/src/server/identity.rs](../../crates/gateway/src/server/identity.rs)
- Reusable async Rust client SDK: [crates/gateway/src/client/mod.rs](../../crates/gateway/src/client/mod.rs), [crates/gateway/src/client/endpoints.rs](../../crates/gateway/src/client/endpoints.rs), [crates/gateway/src/client/ws.rs](../../crates/gateway/src/client/ws.rs), [crates/gateway/src/client/data.rs](../../crates/gateway/src/client/data.rs), [crates/gateway/src/client/extension.rs](../../crates/gateway/src/client/extension.rs), [crates/gateway/src/client/control.rs](../../crates/gateway/src/client/control.rs), [crates/gateway/src/client/ext.rs](../../crates/gateway/src/client/ext.rs), [crates/gateway/src/client/syscall.rs](../../crates/gateway/src/client/syscall.rs), [crates/gateway/src/client/sdk.rs](../../crates/gateway/src/client/sdk.rs)
- Unit tests: [crates/gateway/tests/unit/main.rs](../../crates/gateway/tests/unit/main.rs), [crates/gateway/tests/unit/codec.rs](../../crates/gateway/tests/unit/codec.rs), [crates/gateway/tests/unit/protocol.rs](../../crates/gateway/tests/unit/protocol.rs), [crates/gateway/tests/unit/reconnect.rs](../../crates/gateway/tests/unit/reconnect.rs)
- Real loopback HTTP/WS integration tests: [crates/gateway/tests/integration/main.rs](../../crates/gateway/tests/integration/main.rs), [crates/gateway/tests/integration/harness.rs](../../crates/gateway/tests/integration/harness.rs), [crates/gateway/tests/integration/data_plane.rs](../../crates/gateway/tests/integration/data_plane.rs), [crates/gateway/tests/integration/control_and_blobs.rs](../../crates/gateway/tests/integration/control_and_blobs.rs), [crates/gateway/tests/integration/extension_plane.rs](../../crates/gateway/tests/integration/extension_plane.rs), [crates/gateway/tests/integration/resilience.rs](../../crates/gateway/tests/integration/resilience.rs), [crates/gateway/tests/integration/identity_and_pairing.rs](../../crates/gateway/tests/integration/identity_and_pairing.rs)
