# First-Party Hot-Pluggable Realtime Session Broker Extension (`extensions/realtime`)

Artifact-Version: 1
Status: Approved

## Intent

Deliver O-Machine's first-party, general-purpose real-time session and media control broker (`extensions/realtime`, Cargo package `om-ext-realtime`: `oms-ext-realtime` + `om-realtime` + `extension.toml`) atop the existing `ExtensionPlane` ([ADR 0008](../decisions/0008-extension-plane-and-hot-plug-architecture.md)), symmetric extension authorization ([ADR 0017](../decisions/0017-symmetric-extension-authorization-and-external-sidecars.md)), declarative hot-reload configuration ([ADR 0012](../decisions/0012-declarative-extension-configuration-and-lifecycle.md)), `SignalBus` ([ADR 0011](../decisions/0011-unified-signal-bus-and-inter-extension-pubsub.md)), and `Signal::TokenRevoked` ([ADR 0018](../decisions/0018-passive-event-append-and-token-revocation-signals.md)). See [ADR 0021](../decisions/0021-realtime-extension-architecture.md) for the architectural rationale and [docs/research/realtime/README.md](../research/realtime/README.md) for the 56-item pre-design pitfall survey.

Phase 1 introduces **zero changes** to `crates/proto`, `crates/kernel`, `crates/oracle`, `crates/gateway`, `apps/server`, or `apps/cli`.

Non-goals for Phase 1:
- Implementing domain-specific real-time consumers (`apps/voice`, `extensions/browser` Phase 2 Live View, `extensions/device` CUA, or `extensions/robot` teleoperation) — this spec focuses exclusively on delivering a rock-solid, reusable, developer-ready `realtime` infrastructure extension.
- Injecting low-level room-management tools into LLM prompts (`Foreground` or `Bot`) — `om-ext-realtime` stays a pure control and signal infrastructure bus.
- Bundling heavy server-side Egress recording or RTMP/WHIP Ingress orchestration (which require Redis and auxiliary containers in self-hosted mode) — deferred to Phase 2 while preserving `LiveKitApi` extensibility.
- Embedding any WebRTC media transport (`libwebrtc`, `livekit` client crate, or custom SFU) inside `oms` or `oms-ext-realtime`.

## Contract

### 1. Crate Structure, Official `livekit-api` Backend & Zero-Media Boundary (`unsafe_code = "forbid"`)

- **Strict layering & feature split**: `om-ext-realtime` depends strictly on `sdk`, `host`, `proto`, and safe Rust crates (`reqwest`, `tokio`, `tokio-util`, `serde`, `serde_json`, `thiserror`, `tracing`, `url`, `ulid`/`rand`, plus `livekit-api = { version = "0.12", default-features = false, features = ["services", "access-token", "webhooks", "rustls-tls-webpki-roots"] }` and `livekit-protocol` strictly under `host`, and `clap`/`comfy-table`/`owo-colors` strictly under `client`). Zero `kernel`, `gateway`, `axum`, `libwebrtc`, or OpenSSL production dependencies; `[lib] test = false`; zero inline `#[cfg(test)]` modules in `src/`.
- **Canonical module layout**: `contract.rs` (pure DTOs, JSON Schemas, and DataChannel envelopes), `config.rs` (`RealtimeRuntimeConfig`), `env.rs` (sole owner of `OMACHINE_REALTIME_*`), `provider/{mod.rs, livekit.rs}` (`pub(crate) trait RealtimeProvider` hiding all LiveKit-specific types), `state.rs` (`StateStore` CAS session store using transparent unprefixed logical keys `session:*`, `resource:*`, `source:*` auto-scoped server-side to `ext:realtime:*`), `floor.rs` (CAS Floor Control state machine + lease reaper), `reconciler.rs` (startup/periodic `ListRooms` reconciler + hard duration/owner-leave enforcer), `revocation.rs` (`SignalTopic::Auth` eviction funnel + bounded retry queue), `handler.rs` (`RealtimeManager` + atomic `LiveExtensionConfig` swap/drain), `client.rs` (lightweight typed `RealtimeControlClient`), `cli/{mod.rs, ui.rs}`, and `bin/{oms_ext_realtime.rs, om_realtime.rs}`.
- **Upstream `livekit-api` safeguards**: Construct `LiveKitApi::with_api_key_and_client` with an explicit `rustls` `ring` `reqwest::Client` (`3s` connect timeout, configurable request timeout defaulting to `8s`) and wire `ctx.cancel()` into `tokio::select!` across every provider call. Always populate every `VideoGrants` boolean (`can_subscribe`, `can_publish`, `can_publish_data`, `can_update_own_metadata`) explicitly with `Some(bool)` (never leaving `None` to inherit permissive defaults). Treat Twirp `ServerErrorCode::NOT_FOUND` as idempotent success on `delete_room` and `remove_participant`. Guard `mute_published_track` inputs against empty identifiers and wrap calls inside `ExtensionClient`'s panic boundary.

### 2. Least-Privilege Manifest & Declarative Hot-Reload Configuration (`extension.toml`)

- **Permissions**: `upcalls = ["control", "signal"]`, `control_provide = ["realtime"]`, `signal_emit = ["realtime"]`, `syscalls = ["storage"]`. `oms-ext-realtime` subscribes exclusively to `SignalTopic::Auth` (requiring no `timeline_read` and accessing zero conversation transcripts).
- **Declarative `[config]`** (`schema_version = 1`, `reload = "hot"`, `test_action = "realtime.test_config"`):
  - `provider` (`enum`: `["livekit"]`, default `"livekit"`)
  - `server_url` (`string`, required; public `wss://` or `ws://` URL advertised to clients in `JoinOffer`)
  - `api_url` (`string`, optional; internal HTTP/HTTPS RoomService override such as `http://127.0.0.1:7880` so local `oms-ext-realtime` avoids public reverse-proxy hops)
  - `api_key` (`string`, required)
  - `api_secret` (`type = "string"`, `secret = true`, required; encrypted in `oms` isolated AEAD `ext.vault`, never echoed in config reads, RPC outputs, or logs)
  - `token_ttl_secs` (`integer`, default `120`, range `30..600`)
  - `default_empty_timeout_secs` (`integer`, default `60`, range `10..3600`)
  - `default_departure_timeout_secs` (`integer`, default `15`, range `5..600`)
  - `default_session_max_secs` (`integer`, default `3600`, range `60..86400`)
  - `default_floor_lease_secs` (`integer`, default `120`, range `10..3600`)
  - `reconcile_interval_secs` (`integer`, default `30`, range `10..600`)
- **Hot-reload & drain semantics**: `on_config_changed` validates and builds a new `Arc<dyn RealtimeProvider>` tagged with `config_revision`. New sessions immediately use the active provider; if `server_url` / `api_url` / `api_key` changes, existing sessions on the prior cluster transition to `SessionStatus::Draining` and retain a reference to the prior provider handle for clean teardown rather than failing with `401` against mismatched credentials.

### 3. Complete 5-Group / 18-Action `realtime.*` Control Plane RPC Surface

Every action registers descriptive metadata and JSON Schema on `control.list`, derives caller identity strictly from `ctx.actor()` (`Actor::Control` or `Actor::Extension`), and enforces owner-or-operator authorization on mutating operations.

1. **Diagnostics (2)**:
   - `realtime.status`: Returns active `provider`, `config_revision`, `configured`, counts of active/draining sessions and tracked joins, `last_reconcile_at_ms`, and last reconcile error summary.
   - `realtime.test_config`: Probes SFU connectivity and credentials via `list_rooms`, compares the HTTP `Date` response header against local UTC time to report `clock_skew_ms` (warning when `|clock_skew_ms| > 5000`), and verifies `server_url` syntax.
2. **Session Lifecycle (7)**:
   - `realtime.session.open({ kind, title?, resource_key?, if_exists?: "reuse" | "error", tracks?, metadata?, initial_floor?: "agent_owned" | "released", empty_timeout_secs?, departure_timeout_secs?, max_duration_secs?, max_participants?, min_playout_delay_ms?, max_playout_delay_ms?, close_when_owner_leaves?, agents?, join?: bool, allowed_sources?, attributes? })`: Atomically binds optional `resource_key` within the caller's namespace via `StateStore` CAS (`if_exists = "reuse"` returns the active session plus a fresh `JoinOffer` when `join != false`, preventing concurrent duplicate rooms). Calls `CreateRoom` explicitly with `om` Room Metadata (`machine_id`, `session_id`, `kind`, `resource_key`, `floor`, `app_meta`), persists `SessionRecord` (`Active`), emits `realtime.session.opened`, and optionally returns the opener's `JoinOffer`.
   - `realtime.session.join({ session_id, role: "viewer" | "controller" | "publisher" | "participant" | "agent", display_name?, allowed_sources?, ttl_secs?, attributes?, hidden? })`: Validates session is `Active` and role permissions, mints unique composite `participant_identity = "<owner_source_id>#<join_id>"` (preventing multi-window `DUPLICATE_IDENTITY` kicks), sets explicit `VideoGrants` (forcing `kind = "agent"` + `agent = true` for `role = "agent"` so workers never block `departure_timeout`; forcing `can_publish = Some(false)` and `can_publish_data = Some(false)` for `viewer`), stamps reserved `om.*` participant attributes (`om.source_id`, `om.role`, `om.actor_kind`, `om.session_id`), persists the join in `StateStore` (`session` + `source_id` index), and returns transport-agnostic `JoinOffer { transport: "livekit", url, room, session_id, participant_identity, token, expires_at_ms, role, floor, data_channels }`.
   - `realtime.session.refresh_token({ session_id, participant_identity, ttl_secs? })`: Verifies the caller owns `participant_identity` and the join is still active, then re-mints a short-lived JWT for the exact same identity (preserving multi-window identity continuity across mobile sleep without spawning orphan joins).
   - `realtime.session.list({ kind?, owner?, resource_key?, status? })`: Lists sessions filtered by domain dimensions.
   - `realtime.session.get({ session_id, include_live?: bool })`: Returns the stored `SessionRecord` (including `FloorLease` and tracked joins); when `include_live = true`, queries SFU `list_participants` and merges live online participant states, published tracks (`sid`, `source`, `mime_type`, `muted`, `width`, `height`, `simulcast`), and live attributes.
   - `realtime.session.update({ session_id, title?, tracks?, metadata? })`: Updates low-frequency session metadata in `StateStore` via CAS and mirrors the updated `om` block to LiveKit `update_room_metadata`.
   - `realtime.session.close({ session_id, reason? })`: Owner or operator deletes the SFU room (`NOT_FOUND` treated as success), marks `SessionStatus::Closed`, clears `resource_key` and `source_id` index entries, and emits `realtime.session.closed`.
3. **Room Moderation & Non-WebRTC Injection (3)**:
   - `realtime.session.send_data({ session_id, kind: "reliable" | "lossy", topic, payload, destination_identities? })`: Enforces strict payload caps (`<= 15_360` bytes for `reliable`, `<= 1_300` bytes for `lossy`) and forwards via `RoomClient::send_data`, allowing control-plane extensions and background Bots without WebRTC stacks to push HUD cards, alerts, or control frames into live rooms.
   - `realtime.track.mute({ session_id, participant_identity, track_sid, muted })`: Mutes or unmutes a published track via `RoomClient::mute_published_track` without disconnecting the participant.
   - `realtime.participant.kick({ session_id, participant_identity?, source_id?, reason? })`: Owner or operator evicts either one `participant_identity` or all joins of a `source_id`, revokes any Floor Control lease held by evicted joins, calls `remove_participant_with_options(..., revoke_token_ts = now_ms)`, updates `StateStore`, and emits `realtime.participant.evicted`.
4. **Mutual-Exclusion Floor Control (3)**:
   - `realtime.floor.acquire({ session_id, participant_identity, lease_secs?, force? })`: Verifies caller ownership (or operator `force: true`), performs CAS transition (`AgentOwned | Released -> HumanOwned` or `Released -> AgentOwned`) incrementing monotonic `lease_epoch: u64`, calls `update_participant` with a **complete** `ParticipantPermission` (granting `can_publish_data: true` to the new holder and revoking it from any prior holder), mirrors the new `floor` object into LiveKit `update_room_metadata` for late-joiners, and emits `realtime.floor.changed`.
   - `realtime.floor.renew({ session_id, lease_epoch, lease_secs? })`: Extends `expires_at_ms` without incrementing `lease_epoch` when called by the active holder matching `lease_epoch`.
   - `realtime.floor.release({ session_id, lease_epoch? })`: Releases control back to `AgentOwned` (when session has an owning producer) or `Released`, increments `lease_epoch`, revokes human `can_publish_data` via complete `UpdateParticipant`, mirrors updated `floor` to `Room Metadata`, and emits `realtime.floor.changed`. A background lease reaper applies the identical release flow automatically when `expires_at_ms` passes.
5. **Open-Source Agent Dispatch (3)**:
   - `realtime.dispatch.create({ session_id, agent_name, metadata? })`: Invokes `AgentDispatchClient::create_dispatch` targeting the session's room so external `livekit-agents` workers join on demand without sharing LiveKit API secrets.
   - `realtime.dispatch.list({ session_id })`: Lists active agent dispatches for the session room.
   - `realtime.dispatch.delete({ session_id, dispatch_id })`: Deletes an active agent dispatch.

### 4. Signals, Room Metadata, DataChannel Envelopes, Auth Eviction & Reconciliation

- **4 Custom Signals** (`signal_emit = ["realtime"]`, registered with JSON Schemas on `signal.list`): `realtime.session.opened`, `realtime.session.closed`, `realtime.floor.changed`, and `realtime.participant.evicted`.
- **Standardized LiveKit Metadata & DataChannel Contracts** (exported in `om-ext-realtime` `client` feature):
  - Room Metadata top-level `"om"` object: `{ schema: 1, machine_id, session_id, kind, resource_key?, floor: { state, lease_epoch, holder_source_id?, holder_participant_identity?, expires_at_ms? }, app_meta? }`.
  - Reserved Participant Attributes: `om.source_id`, `om.role`, `om.actor_kind`, `om.session_id`.
  - Dual DataChannel topics: `om.ctrl.reliable` (`ordered: true`, `<= 15 KiB`, `ReliableEnvelope { lease_epoch?, seq, ts_ms, kind, payload }`) and `om.rt.lossy` (`ordered: false, maxRetransmits: 0`, `<= 1300 B`, `LossyEnvelope { lease_epoch?, seq, ts_ms, kind, payload }`).
- **`SignalTopic::Auth` (`Signal::TokenRevoked`) Eviction**: Ignore revocations where `reason` is `Rotated` or `Expired` and `has_other_active_tokens == true` (zero-downtime key rotation). For `Revoked` or `has_other_active_tokens == false`, immediately release any Floor leases held by `source_id`, invoke `remove_participant_with_options(..., revoke_token_ts = now_ms)` across every active `<source_id>#*` join (with bounded exponential backoff on transient SFU transport errors), clean state indexes, and emit `realtime.participant.evicted`.
- **Startup & Periodic `ListRooms` Reconciler**: On registration and every `reconcile_interval_secs`, query `list_rooms` and reconcile only rooms whose `om.machine_id` matches the local O-Machine identity: delete rooms absent from `StateStore` or past `max_duration_secs`, mark `StateStore` sessions whose SFU room vanished as `Closed`, and close sessions with `close_when_owner_leaves = true` once the owner's producer join has departed the SFU.

### 5. Companion CLI (`om-realtime`) & Self-Hosted Deployment Preset

- **Companion CLI (`om-realtime`)**: Provides `status`, `doctor` (runs `test_config`, prints clock-skew diagnostics and self-hosted firewall/TURN checklist), `demo` (opens a short-lived test session and prints join credentials plus official LiveKit Meet / Connection Test URLs for 30-second zero-frontend verification), `watch` / `inspect <session_id>` (merged `StateStore` + `include_live` SFU participants/tracks/floor countdown), `session {open, join, list, get, update, close, send-data}`, `floor {acquire, renew, release}`, `participant kick`, `track mute`, and `dispatch {create, list, delete}`.
- **Self-Hosted LiveKit Preset (`deploy/`)**: Adds `deploy/docker-compose.livekit.yml` and `deploy/livekit.yaml.example` running official `livekit/livekit-server` with `network_mode: host`, `room.auto_create: false`, `rtc.use_external_ip: true`, UDP port range (`50000-60000`) with sysctl `net.core.rmem_max` guidance, zero Redis in single-node mode, explicit TURN SSRF network-egress hardening notes (blocking `169.254.169.254` and internal `oms` subnets), and optional Caddy L4 SNI reference.

## Plan

1. Obtain human approval for this spec (promoting it to `0022-realtime-extension.md` with `Status: Approved`) and confirm [ADR 0021](../decisions/0021-realtime-extension-architecture.md).
2. Scaffold `extensions/realtime` (`om-ext-realtime`) pure-Rust domain core (`contract.rs`, `env.rs`, `provider/mod.rs`, `state.rs`, `floor.rs`, `reconciler.rs`, `revocation.rs`) and verify all CAS, Floor Control, `resource_key` idempotency, multi-window identity, `TokenRevoked` routing, and reconciler invariants via `tests/unit/` against an in-memory mock `RealtimeProvider`.
3. Implement `provider/livekit.rs` (wrapping official `livekit-api 0.12.1` with explicit `rustls` `ring` client, full `VideoGrants`, `revoke_token_ts`, `Room Metadata` sync, and `AgentDispatchClient`), `handler.rs`, `client.rs`, `cli/{mod.rs, ui.rs}`, `bin/{oms_ext_realtime.rs, om_realtime.rs}`, and `extension.toml`, verified by `tests/integration/` against a loopback `GatewayServer` and mock/live LiveKit endpoints.
4. Add `deploy/docker-compose.livekit.yml` and `deploy/livekit.yaml.example`, wire workspace packaging/release CI, synchronize `docs/architecture.md`, `docs/roadmap.md`, `docs/development.md`, and `deploy/README.md`, run full lint/test/gate verification, and mark ADR 0021 `Accepted` and Spec 0022 `Implemented`.

## Verification

- `node scripts/run-gates.mjs`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p om-ext-realtime --no-default-features --features host --all-targets -- -D warnings`
- `cargo clippy -p om-ext-realtime --no-default-features --features client --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p om-ext-realtime --edges normal | grep -E "kernel|axum|libwebrtc|openssl"` (empty)
- `cargo tree -p om-ext-realtime --no-default-features --features client --edges normal | grep -E "livekit-api|livekit-protocol"` (empty)
- Acceptance scenarios: (1) concurrent `session.open` calls with the same `resource_key` and `if_exists = "reuse"` converge on one room via CAS without creating duplicates; (2) two windows from the same `SourceId` join one session with distinct `<source_id>#<join_id>` identities, refresh tokens in place without adding joins, and receive explicit `can_publish = false, can_publish_data = false` when `role = "viewer"`; (3) `floor.acquire` / `renew` / `release` and TTL expiry atomically increment `lease_epoch`, pass complete `ParticipantPermission` structs to `update_participant`, mirror `floor` into LiveKit `Room Metadata` for late-joiners, and emit `realtime.floor.changed`; (4) `Signal::TokenRevoked { reason: Rotated, has_other_active_tokens: true }` preserves active sessions, whereas `reason: Revoked` immediately releases Floor leases and calls `remove_participant_with_options` with `revoke_token_ts` across all `<source_id>#*` joins; (5) `session.send_data` enforces `15 KiB` / `1300 B` limits, `track.mute` mutes without kicking, `session.get(include_live = true)` merges live SFU tracks, and `dispatch.{create, list, delete}` round-trip cleanly; (6) startup/periodic `ListRooms` reconciliation cleans only rooms tagged with local `machine_id`, closes expired or orphaned sessions, and ignores `NOT_FOUND` idempotently; (7) `ConfigChanged` swaps providers atomically while draining prior-cluster rooms using the prior provider handle; (8) `om realtime doctor` detects clock skew `> 5s` and `om realtime demo` produces valid join offers verified against a live local `livekit-server` instance (`OMACHINE_REALTIME_LIVE_TEST=1`).

## Evidence

Pending until implementation.
