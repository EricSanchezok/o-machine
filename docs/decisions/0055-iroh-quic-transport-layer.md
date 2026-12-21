# Iroh 1.x QUIC NAT-Traversal Transport Layer (`iroh://`)

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's existing three-plane gateway (`crates/gateway`) assumes the `oms` server is reachable over direct HTTP(S)/WebSocket (`https://` or `http://`). This works cleanly for cloud VPS deployments, but prevents personal users from running `oms` directly on a home macOS/Windows/Linux machine behind residential or corporate NAT without renting a public VPS, configuring port forwarding, or installing external VPN software (such as Tailscale or Cloudflare Tunnel) on every device.

At the same time, O-Machine's architectural boundaries forbid coupling `crates/kernel` to network transport details, duplicating route/authentication/rate-limiting logic across multiple protocols, weakening cryptographic `MachineId` identity verification, or silently exposing local `127.0.0.1` developer instances to external relays.

## Decision Drivers

- **Zero kernel coupling**: `crates/kernel`, `crates/storage`, `crates/oracle`, and `crates/host` must remain completely unaware of NAT traversal or QUIC relays.
- **Single-track protocol stack**: All existing HTTP RPC, streaming `Range` blob transfer, and three WebSocket planes (`WS /v1/data`, `/v1/signal`, `/v1/extension`) must execute identically without duplicating handlers, codecs, or auth/rate-limit middleware.
- **Zero-touch user experience after opt-in**: Once an operator explicitly enables `[server.iroh]`, `om pair create`, Homie pairing dialogs, and multi-endpoint Happy-Eyeballs failover (`EndpointPool`) must work identically to `https://` without asking users to choose transports at pairing time.
- **Strict key separation & KERI attestation**: Transport TLS keys must not reuse the raw KERI `signing.key` material, yet clients must verify `iroh://` endpoints cryptographically under the pinned `MachineId` so malicious relays cannot spoof or MITM a server.
- **Backward compatibility (`v0.1.0+`)**: Existing `PAIRING_TICKET_VERSION = 1` binary tickets, `config.toml` schemas, and pure HTTPS/HTTP clients must remain strictly compatible, with zero runtime cost when no `iroh://` endpoints are used.
- **Self-hostable regional relays**: Operators in regions with high latency or throttling to upstream public relays (such as mainland China) must be able to point `[server.iroh]` at their own `iroh-relay` with one configuration key.

## Considered Options

1. **Feature-gated `iroh 1.7` (`tls-ring`) QUIC transport in `crates/gateway` carrying HTTP/1.1 + WebSocket upgrades over bidirectional QUIC streams, with dedicated `0600 identity/iroh.key` attested by KERI `SignedIdentityProfile`** (Chosen)
2. **Adopt `rust-libp2p` (AutoNAT + DCUtR + Circuit Relay v2)**
3. **Require external overlay networking (Tailscale / Cloudflare Tunnel) with no built-in NAT traversal**
4. **Design a bespoke binary RPC/streaming protocol exclusively for Iroh QUIC streams**

## Decision Outcome

Chosen option: **Option 1 — Feature-gated `iroh 1.7` QUIC transport carrying HTTP/1.1 + WS upgrades over bidirectional streams**.

- **Pure contracts (`crates/proto::transport`)**: Hoist zero-dependency `IROH_SCHEME`, `IROH_ALPN` (`b"o-machine/1"`), `IrohEndpointUri`, `IrohRelayMode`, `EndpointTransport`, and `ConnectionTransport` (`DirectHttps`, `DirectHttp`, `IrohDirect`, `IrohRelayed`). Encode `iroh://` endpoints inside `PairingTicket` v1 using the existing `SCHEME_TAG_RAW` tag so v0.1.x binary decoding stays backward-compatible.
- **Single-track server (`crates/gateway::server::iroh`)**: `GatewayServer::serve_iroh` accepts QUIC connections on `IROH_ALPN`, wraps each bidirectional stream into `IrohBiStream` (`AsyncRead + AsyncWrite`), derives a deterministic per-`EndpointId` RFC 4193 IPv6 ULA (`fd6f:6d69::/32`) for unforgeable per-peer rate limiting (ignoring `X-Forwarded-For`), and feeds every stream directly into the existing `axum::Router` via `hyper` HTTP/1.1 `.with_upgrades()`. Zero server handlers or middleware are duplicated.
- **Single-track client (`crates/gateway::client::{transport,iroh}`)**: Introduce a private `ClientTransport` choke point unifying `reqwest` (`http(s)://`) and lazy `IrohClientDialer` (`OnceCell<iroh::Endpoint>` + pooled per-`EndpointId` QUIC connections) for HTTP and WebSocket upgrades, exposing `OMachineClient::active_transport() -> Option<ConnectionTransport>` and a separate `ResilientDataConnection::transport()` sample for the live Data socket.
- **Dedicated `0600` transport key & KERI attestation (`apps/server`)**: Persist a separate 32-byte Ed25519 transport key at `<data-dir>/identity/iroh.key` strictly when `[server.iroh] enabled = true`. Keep `publish_discovery = false` by default so node IDs and relays are never leaked to public DHT/Pkarr; sync the canonical `iroh://<endpoint_id>[?relay=...]` directly into KERI-signed `SignedIdentityProfile.endpoints` on startup so all paired clients and `pair.create` tickets inherit it automatically.
- **Homie WebView attachments (`apps/homie`)**: Route blob attachment URLs through a Tauri v2 async custom URI scheme (`om-blob`) strictly when the active endpoint uses `iroh://` (preserving direct `https://` presigned URLs unchanged for HTTPS servers).

## Pros and Cons of the Options

### Option 1: Feature-gated `iroh 1.7` carrying HTTP/1.1 + WS upgrades over QUIC bi-streams

- **Good**: Pure Rust (`tls-ring`, no OpenSSL/C toolchain overhead), frozen 1.x wire/API stability, ~90% automatic UDP hole-punching with QUIC multipath and stateless encrypted `iroh-relay` fallback.
- **Good**: Reuses 100% of `axum::Router`, auth, per-peer rate limiting, RFC 9110 `Range` blob streaming, and WebSocket framing without two parallel protocol stacks.
- **Good**: Lazy `OnceCell` client dialer incurs zero sockets, zero relay traffic, and zero latency on pure HTTPS/HTTP setups.
- **Bad**: Adds ~3–5 MiB to binaries that enable `iroh-client` / `iroh-server`; pure browser SPAs cannot dial raw QUIC directly (only native Rust clients `oms`, `om`, `Homie`, and extensions can).

### Option 2: `rust-libp2p`

- **Good**: Multi-language ecosystem and full Kademlia DHT / Gossipsub primitives.
- **Bad**: Heavy configuration surface (manual wiring of AutoNAT, Identify, DCUtR, Circuit Relay v2), larger dependency tree, and unnecessary DHT/pubsub complexity for O-Machine's hub-and-client model.

### Option 3: External VPN / Tunnel only (Tailscale / Cloudflare Tunnel)

- **Good**: Zero additional Rust dependencies in O-Machine.
- **Bad**: Forces every non-technical user to install, authenticate, and maintain a separate third-party networking product on every computer and phone before pairing with a local `oms`.

### Option 4: Bespoke binary protocol on Iroh QUIC streams

- **Good**: Avoids HTTP/1.1 header framing inside QUIC streams.
- **Bad**: Forces maintaining two separate auth, rate-limiting, blob-streaming, WebSocket-framing, and client API stacks — high drift and maintenance risk with negligible real-world performance gain.

## Links

- Implementation specification: [0043-iroh-nat-traversal-transport.md](../specs/0043-iroh-nat-traversal-transport.md)
- Symmetric extension authorization & pairing foundation: [0017](0017-symmetric-extension-authorization-and-external-sidecars.md)
- Iroh 1.x Rust crate documentation: https://docs.rs/iroh/1.7.0
- Iroh stateless relay server documentation: https://crates.io/crates/iroh-relay
