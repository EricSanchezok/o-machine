# 0024 — Standalone `extensions/realtime` Control Broker Over Official Pure-Rust `livekit-api`, Dual-Sync Floor Control, and Zero-Media Microkernel Boundary

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's existing planes cover discrete human-agent dialogue (`WS /v1/data`), low-frequency RPC and signals (`HTTP` + `WS /v1/signal`, capped at `64 KiB` and rate-limited), and immutable static multimodal blobs (`/v1/blobs`). Future real-time workloads — full-duplex voice/audiovisual dialogue (`apps/voice`), browser Live View and human takeover (`extensions/browser`), remote desktop CUA (`extensions/device`), and multi-camera robotics teleoperation (`extensions/robot` / `omn`) — share one physical transport requirement that TCP WebSockets cannot satisfy cleanly: sub-second, packet-loss-tolerant UDP audio/video fan-out, NAT/firewall traversal, low-latency dual-mode DataChannels, and multi-party room membership.

Designing a general-purpose real-time plane for both first-party extensions and third-party developers presents four coupled architectural decisions:

1. **Where real-time media bytes live**: Embedding a WebRTC SFU, TURN server, or C++ `libwebrtc` media stack into `oms` (`apps/server`) or into the control broker extension bloats binaries (`100–200 MB+`), breaks musl/ARM64 cross-compilation, risks FFI/memory leaks, and couples text-only deployments to media infrastructure.
2. **Reuse upstream open-source server SDK vs. hand-rolled HTTP glue**: Distinguishing LiveKit's C++-backed client media crate (`livekit`) from its official pure-Rust server SDK (`livekit-api`, Apache-2.0, zero `libwebrtc`, zero OpenSSL under `rustls-tls-webpki-roots`) avoids reinventing Protobuf Twirp framing, LiveKit Cloud multi-region failover, shared HTTP connection pooling, `RemoveParticipantOptions { revoke_token_ts }`, playout delay tuning, `SendData`, and `AgentDispatchService`, while isolating LiveKit types behind an internal `RealtimeProvider` trait.
3. **Consistency across SFU, O-Machine `StateStore`, `SignalBus`, and late-joining third-party participants**: Relying on LiveKit lazy room creation (`auto_create: true`) or webhooks alone produces zombie rooms and out-of-order presence corruption. Conversely, broadcasting Floor Control changes solely on O-Machine `SignalBus` leaves late-joining WebRTC clients and external `livekit-agents` workers blind to the current lease holder and `lease_epoch`.
4. **Security and developer ergonomics**: Self-hosted TURN relays carry documented SSRF risks (`CVE-2020-26262`, `CVE-2026-27624`, `CVE-2026-73212`) if colocated without network-layer egress blocks. Meanwhile, multi-window paired clients sharing one `SourceId` collide on LiveKit's unique-`identity` rule (`DUPLICATE_IDENTITY`), device token revocations ([0018](0018-passive-event-append-and-token-revocation-signals.md)) must evict live rooms without disrupting zero-downtime key rotations, and downstream extensions need idempotent `resource_key` binding, server-side `send_data` injection, and native `AgentDispatch` without sharing raw LiveKit API secrets.

## Decision Drivers

- **Zero microkernel changes**: Build entirely atop O-Machine's existing `ExtensionPlane` (`5 Upcalls × 9 Syscalls`, [0008](0008-extension-plane-and-hot-plug-architecture.md)), symmetric extension authorization ([0017](0017-symmetric-extension-authorization-and-external-sidecars.md)), declarative hot-reload `[config]` + `ext.vault` ([0012](0012-declarative-extension-configuration-and-lifecycle.md)), `SignalBus` ([0011](0011-unified-signal-bus-and-inter-extension-pubsub.md)), and `Signal::TokenRevoked` ([0018](0018-passive-event-append-and-token-revocation-signals.md)), with zero bytes of audio/video passing through `oms`.
- **Maximize mature open-source reuse without vendor lock-in**: Reuse LiveKit's battle-tested SFU (self-hosted single-node `livekit-server` or LiveKit Cloud through one identical credential contract) and official pure-Rust `livekit-api` (`v0.12.1`) behind an internal `RealtimeProvider` trait so future transports (Cloudflare Realtime, Media over QUIC / WebTransport) fit without breaking `realtime.*` callers.
- **Minimal, zero-bloat LLM surface**: Keep `om-ext-realtime` strictly on `upcalls = ["control", "signal"]` with zero LLM tool injection so `Foreground` and `Bot` prompts remain unpolluted; higher-level consumer extensions compose `realtime.*` via `control_call`.
- **Complete, developer-friendly contract for internal and external ecosystems**: Provide idempotent `resource_key` room binding, multi-window composite identities with in-place token refresh, granular `allowed_sources` and `kind = "agent"`, mutual-exclusion CAS Floor Control synced to both `SignalBus` and LiveKit Room Metadata, server-side `send_data` injection for non-WebRTC extensions, track muting, `AgentDispatch`, lightweight `client`-feature Rust SDK bindings, and `om realtime {doctor, demo, watch}` operational tooling.
- **Defense-in-depth hardening by default**: Enforce explicit `CreateRoom` (`auto_create: false`), explicit non-`None` `VideoGrants`, full `ParticipantPermission` updates, atomic `revoke_token_ts` eviction on `Signal::TokenRevoked`, `machine_id`-scoped periodic `ListRooms` reconciliation, and isolated self-hosted network templates.

## Considered Options

1. **Standalone pure-Rust `extensions/realtime` (`om-ext-realtime`) control broker wrapping official zero-`libwebrtc` `livekit-api` behind `RealtimeProvider`, exposing 5-group / 18-action `realtime.*` Control RPCs, CAS Floor Control synced to `SignalBus` and LiveKit Room Metadata, `SignalTopic::Auth` eviction with `revoke_token_ts`, and dual-mode Self-Hosted / LiveKit Cloud deployment** (Chosen)
2. **Hand-rolled pure-Rust LiveKit HS256 JWT + ProtoJSON HTTP Twirp client inside `extensions/realtime` without `livekit-api`**
3. **Embedding `livekit` (`libwebrtc` C++ bindings) or an in-process Rust WebRTC SFU (`str0m` / `webrtc-rs`) directly inside `oms` or `extensions/realtime`**
4. **Adding a bespoke WebSocket binary media relay inside `crates/gateway` without an external WebRTC SFU**

## Decision Outcome

Chosen option: **Option 1** — deliver `extensions/realtime` (`om-ext-realtime`: `oms-ext-realtime` + `om-realtime` + `extension.toml`) as a pure-Rust, zero-`libwebrtc` `ExtensionPlane` control broker backed by official `livekit-api` (`v0.12.1`, `rustls-tls-webpki-roots`) behind `trait RealtimeProvider` (keeping all LiveKit-specific types private inside `provider/livekit.rs`), paired with an optional self-hosted `deploy/docker-compose.livekit.yml` preset that is 100% isomorphic with LiveKit Cloud.

1. **Zero-Media Control Broker & Official Pure-Rust SDK**: `oms-ext-realtime` never touches RTP/SRTP/SCTP media frames and carries zero C++ or OpenSSL dependencies. Wrapping `livekit-api`'s `LiveKitApi` (`RoomClient` + `AgentDispatchClient`) and `livekit-token` (`AccessToken`) behind `RealtimeProvider` inherits Binary Protobuf Twirp transport, LiveKit Cloud region failover, shared HTTP pooling, playout-delay room creation, and `RemoveParticipantOptions { revoke_token_ts }`, while guarding upstream quirks (always supplying explicit `Some(bool)` `VideoGrants` fields, explicit `rustls` `ring` provider configuration, `NOT_FOUND` idempotency on teardown, and clock-skew detection in `test_config` / `doctor`).
2. **Authoritative Lifecycle, `resource_key` Idempotency & Multi-Window Identities**: Rooms are always created explicitly via `CreateRoom` (requiring `room.auto_create: false` in self-hosted presets) tagged with `machine_id`, `session_id`, and bounded `empty_timeout` / `departure_timeout` / `session_max_secs`. Optional `resource_key` + `if_exists: "reuse" | "error"` uses `StateStore` CAS indexes to prevent concurrent duplicate rooms for the same tab, desktop, or robot. Every `session.join` mints a composite identity `<owner_source_id>#<join_id>` so multiple tabs on one paired device never trigger `DUPLICATE_IDENTITY` kicks, while `session.refresh_token` re-mints in place after sleep and `source_id -> active_joins` indexing enables whole-device eviction.
3. **Dual-Sync CAS Floor Control & LiveKit Native Primitives**: `realtime.floor.{acquire, renew, release}` advances a monotonic `lease_epoch` via `StateStore` CAS, issues a complete `ParticipantPermission` via `UpdateParticipant`, broadcasts `realtime.floor.changed` on `SignalBus`, and mirrors the low-frequency `om` namespace (`session_id`, `machine_id`, `kind`, `floor`, `app_meta`) into LiveKit `Room Metadata` alongside `om.*` `Participant Attributes` so late-joining clients and external WebRTC workers see authoritative floor state immediately. Exposing `session.send_data`, `track.mute`, `session.update`, `session.get(include_live)`, `kind = "agent"`, `allowed_sources`, and `dispatch.{create, list, delete}` lets non-WebRTC extensions and external `livekit-agents` workers compose cleanly through one O-Machine credential boundary.
4. **Millisecond-Level Auth Eviction & Reconciliation**: Subscribing to `SignalTopic::Auth` (requiring only `UpcallKind::Signal`, zero transcript access) lets `om-ext-realtime` ignore graceful `Rotated` / `Expired` revocations when `has_other_active_tokens` is `true`, while immediately revoking Floor Control leases and calling `remove_participant_with_options(..., revoke_token_ts = floor(now_ms / 1000) + 1)` (Unix seconds, enforced natively at handshake on LiveKit Cloud) across all `<source_id>#*` joins on emergency `Revoked` or final token loss. Because self-hosted OSS `livekit-server` (`v1.13.11`) parses `revoke_token_ts` without maintaining a token denylist, `om-ext-realtime` layers `revoked_joins` tombstones (valid through `MAX_TOKEN_TTL_SECS`) that refuse `session.refresh_token` immediately and accelerate `SessionReconciler` to a `2s` fast-guard sweep to automatically re-evict any rogue cached-JWT reconnect attempts until expiration or room closure. Startup and periodic `ListRooms` reconciliation scoped to `machine_id` guarantees zero zombie rooms even across crashes or restarts without depending on public webhooks.
5. **Operator & Third-Party Ergonomics**: `om-realtime` ships `doctor` (config, auth, and host-to-SFU clock-skew diagnostics), `demo` (instant test room + LiveKit Meet / Connection Test verification with zero frontend code), and `watch` / `inspect` (merged `StateStore` + live SFU tracks). The crate's `client` feature exports `RealtimeControlClient` and standard `om.ctrl.reliable` (`<= 15 KiB`) / `om.rt.lossy` (`<= 1300 B`) DataChannel envelopes without pulling in `livekit-api`.

### Positive Consequences

- **Zero core kernel or gateway footprint**: Ships completely in `extensions/realtime` and `deploy/`, leaving text-only installations unaffected and preserving O-Machine's pure microkernel boundary.
- **Full leverage of LiveKit engineering**: Binary Protobuf, multi-region failover, `revoke_token_ts`, `playout_delay`, `SendData`, `MutePublishedTrack`, and `AgentDispatch` work out of the box without custom protocol maintenance.
- **Complete, single-auth platform for third-party builders**: External voice, browser, desktop, and robotics extensions plug into one uniform `realtime.*` RPC, Signal, Room Metadata, and DataChannel contract without distributing raw LiveKit API secrets.
- **Pre-emptively closes 56 documented industry pitfalls**: Eliminates multi-window kicks, partial permission wipes, late-joiner floor split-brain, zombie rooms, stale-token reconnects, and cross-compile bloat before writing production code.

### Negative Consequences

- **Additional optional infrastructure component**: Operators enabling real-time streams must either configure a LiveKit Cloud project or deploy the self-hosted `livekit-server` container with UDP media ports and TURN egress isolation.
- **Upstream `livekit-api` crate dependency on the `host` feature**: `oms-ext-realtime` tracks `livekit-api` / `livekit-protocol` releases (mitigated by keeping all LiveKit types strictly private inside `provider/livekit.rs` and excluding them from the `client` feature).
- **Heavy Egress recording and RTMP/WHIP Ingress orchestration deferred**: Self-hosted Egress/Ingress require Redis and additional media containers, so Phase 1 omits `realtime.egress.*` and `realtime.ingress.*` while retaining `LiveKitApi` readiness for future addition without refactoring.

## Pros and Cons of the Options

### Option 1: Standalone Pure-Rust `extensions/realtime` Wrapping Official `livekit-api` Behind `RealtimeProvider`

- Good, because it keeps `oms` media-free, avoids C++ `libwebrtc` cross-compilation and binary bloat, leverages LiveKit's battle-tested SFU and official Rust Server SDK (Binary Protobuf, Cloud failover, `revoke_token_ts`, `AgentDispatch`, `SendData`), stays provider-agnostic at the public `realtime.*` boundary, and ships complete ergonomics for both operators and external developers.
- Bad, because it adds an external SFU dependency for users who opt into real-time streaming and requires disciplined network-layer TURN SSRF hardening in self-hosted Compose deployments.

### Option 2: Hand-Rolled Pure-Rust LiveKit JWT & ProtoJSON Twirp Client

- Good, because it minimizes external crate count by reusing `reqwest`, `hmac`, `sha2`, and `base64`.
- Bad, because it duplicates upstream open-source work, exposes the broker to ProtoJSON quirks (`int64`-as-string decoding, mandatory `{}` empty bodies), loses LiveKit Cloud region failover and generated Protobuf schema evolution, and increases maintenance burden whenever LiveKit adds fields like `revoke_token_ts` or `AgentDispatch`.

### Option 3: Embedding `livekit` (`libwebrtc`) or a Custom Rust SFU (`str0m` / `webrtc-rs`) in `oms` or `extensions/realtime`

- Good, because it could reduce container count to a single binary.
- Bad, because `libwebrtc` breaks musl/ARM64 cross-compilation, balloons binaries by `100–200 MB+`, and introduces FFI/`Arc` leak risks, while building a production-grade SFU (GCC bandwidth estimation, Simulcast/Dynacast, ICE/TURN-TLS, SVC) atop `str0m` or `webrtc-rs` reinvents years of specialized WebRTC infrastructure.

### Option 4: Bespoke WebSocket Binary Media Relay in `crates/gateway`

- Good, because it traverses single-port HTTPS (`443`) without opening UDP ports.
- Bad, because TCP head-of-line blocking, lack of jitter buffering, lack of native client AEC/Simulcast/Dynacast, and media fan-out load inside `oms` degrade full-duplex voice, high-FPS Live View, and robotics teleoperation while coupling media traffic into the microkernel process.

## Links

- Governing Spec: [0024-realtime-extension.md](../specs/0024-realtime-extension.md)
- Deep Pitfall Survey & Architecture Blueprint: [docs/research/realtime/README.md](../research/realtime/README.md) and [07-architecture-blueprint.md](../research/realtime/07-architecture-blueprint.md)
- Related ADRs: [0008](0008-extension-plane-and-hot-plug-architecture.md), [0011](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0012](0012-declarative-extension-configuration-and-lifecycle.md), [0016](0016-browser-extension-architecture.md), [0017](0017-symmetric-extension-authorization-and-external-sidecars.md), [0018](0018-passive-event-append-and-token-revocation-signals.md)
- External Upstream References:
  - LiveKit Rust Server SDK (`livekit-api v0.12.1`, `livekit-token v0.6.1`, `livekit-protocol v0.11.0`, Apache-2.0): https://github.com/livekit/rust-sdks
  - LiveKit SFU Server (Apache-2.0): https://github.com/livekit/livekit
  - TURN SSRF Advisories (`CVE-2020-26262`, `CVE-2026-27624`, `CVE-2026-73212`): https://nvd.nist.gov/vuln/detail/CVE-2026-27624
