# Client-Ready Core Surface: Self-Introspection, Stateless Presigned Blob Tickets, Timeline Context/Compact/Surface/Channels, Event Lookup/Search, Host Doctor, and Single-Track CLI

Artifact-Version: 1
Status: Implemented

## Intent

Bring O-Machine's core Control Plane, Blob Plane, `OMachineClient` SDK, and `om` CLI to full **Client-First** parity with its first-party extensions so Web, Desktop, Mobile, IDE, and multi-language SDK clients can render complete UIs without workarounds or hardcoded RPC lists — while keeping the microkernel strictly semantic-free, single-track, and zero-migration:

1. **Identity & Control Reflection**:
   - `token.whoami`: allow any authenticated Control Plane token (including restricted extension and device tokens) to inspect its own redacted identity, permission mask, expiration, and `machine_id`.
   - Unified `control.list`: expose the complete declarative catalog of kernel built-in services, host services (`oracle`, `host`), and live extension services with `ControlActionSpec` and JSON `input_schema` (filterable by `scope` and `namespace`), while keeping `status.control_services` scoped to live mounted runtime services so status polling remains lean.
2. **Browser-Native Media Streaming (`blob.presign`)**:
   - Issue short-lived (`1..=300s`, default `60s`), stateless Ed25519-signed `?ticket=` URLs bound strictly to `(blob_id, token_id, expires_at_ms, disposition)` using `Gateway`'s KERI `SigningKeySecret`, verified on `GET`/`HEAD /v1/blobs/{id}` against **live `TokenStore` revocation** so `token.revoke` terminates active downloads immediately while enabling native `<img>`, `<video>` (`Range 206`), `<audio>`, and `<a download>` streaming.
3. **Timeline Context, Manual Compaction, Static Surface & Channel Directory**:
   - `timeline.context`: read-only context occupancy (`estimated_tokens`, `max_context_tokens`, `usage_pct`, `uncompacted_events`, `compacted_through_id`, optional `compacted_summary`, active `model`/`reasoning_effort`) for `foreground` and `bot:<id>`.
   - `timeline.compact`: synchronous Turn-boundary compaction for `foreground` (reusing `ForegroundCompactor` + `foreground_tape_lock`) and idle `bot:<id>` (reusing `BotPool` + `compact_bot_now`) with optional `keep_recent` and `instructions`.
   - `timeline.surface`: read-only static `TurnSurface` snapshot (capabilities, skills, hooks, static slots, routes, and static prompt byte/token estimates) for `foreground` and `bot:<id>`.
   - `timeline.channels`: merged directory of all persisted `Timeline::Channel` ledgers (indexed via existing `idx_events_stream_id`, zero SQLite DDL migration) and currently online `active_sources`.
4. **Targeted Tape Lookup & Filtering**:
   - `event.get`: exact event lookup by `event_id` with optional symmetric `around` context window (reusing existing `EventStore::range`).
   - `event.search`: filtered timeline scan by keyword, event kinds, timestamp window, and `before_id` cursor across `InMemoryEventStore` and `SqliteEventStore` (zero DDL migration).
5. **Remote Host Diagnostics & Single-Track CLI Symmetry**:
   - Hoist `DoctorStatus` / `DoctorCheck` / `DoctorReport` into `crates/proto`, reserve `HOST_CONTROL_NAMESPACE = "host"`, and mount operator-only `host.doctor` in `apps/server` executing `execute_doctor` on `spawn_blocking`.
   - Align `om` CLI 1:1 with core Control Plane namespaces (`om token whoami`, `om control { list, inspect, call }`, `om blob { upload, presign }`, `om events { list, get, search }`, `om timeline { context, compact, surface, channels }`, `om host doctor`, `om state`, `om trace list`, `om hook list`, plus `om chat` `/context`, `/compact`, `/surface`), deleting the misplaced duplicate `om ext call`.

Non-goals:
- Adding human-in-the-loop approval state machines into `crates/kernel` (handled outside the kernel via existing `HookPoint::BeforeCapability` with `FailClosed` + `allow_heartbeat: true` + `ExtensionClientFrame::HookProgress` + `SignalBus` + `ControlNamespace`).
- Adding SQLite DDL migrations or semantic/vector full-text search into `EventStore` (semantic search remains in `extensions/memory`).
- Allowing presigned `?ticket=` URLs on `POST /v1/blobs` uploads or non-blob endpoints.

## Contract

1. **Pure Protocol Contracts (`crates/proto`)**:
   - `RESERVED_CONTROL_NAMESPACES` adds `"host"` (`HOST_CONTROL_NAMESPACE = "host"`); `RESERVED_CLI_COMMANDS` adds `"timeline"`, `"host"`, `"state"`, `"trace"`, `"hook"`.
   - Canonical DTOs in `proto::control`: `TokenWhoami`, `ControlListScope`, `ControlListRequest`, `BlobDisposition`, `BlobPresignRequest`, `BlobPresignReceipt`, `TimelineContextSnapshot`, `TimelineCompactRequest`, `TimelineCompactReceipt`, `SurfaceCapabilitySummary`, `SurfaceSlotSummary`, `TimelineSurfaceSnapshot`, `ChannelLedgerSummary`, `EventGetRequest`, `EventGetResponse`, `EventSearchRequest`, `EventSearchPage`, `DoctorStatus`, `DoctorCheck`, `DoctorReport`.
2. **Authorization & Security Invariants (`crates/kernel`, `crates/gateway`)**:
   - `token.whoami` is public read-only to any authenticated Control Plane token (`is_public_readonly_control_op`), returning strictly redacted metadata (never secret/digest).
   - `blob.presign` requires `authorize_blob` (extensions need `SyscallScope::Storage`), validates blob existence via `blobs.head`, clamps/validates `ttl_secs` in `1..=300` (default `60`), and signs `(blob_id, token_id, expires_at_ms, disposition)` with domain-separated Ed25519 (`"o-machine:blob-presign-v1\0"`).
   - `GET`/`HEAD /v1/blobs/{id}?ticket=...` verifies signature, `blob_id` match, ticket expiry, and live `TokenStore` liveness/authorization of `token_id`, yielding a live `BlobAccessGrant` capped at `min(token.expires_at, ticket.expires_at_ms)`, with `Referrer-Policy: no-referrer`, percent-encoded UTF-8 `x-blob-name` (basename-sanitized, <=255 bytes), and optional RFC 5987 `Content-Disposition: attachment` (`filename*=UTF-8''...`).
   - `timeline.context`, `timeline.surface`, `timeline.channels`, `event.get`, and `event.search` enforce the same `TimelineRead` / own-Bot `BotControl` isolation as `event.list`.
   - `timeline.compact` enforces `TimelineSubmit` (plus Foreground upcall re-entrancy guard + `foreground_tape_lock`) on `foreground` and `BotControl` on own `bot:<id>`, returning `Conflict` if the target Bot is currently `Running`.
   - `host.doctor` requires operator `Actor::Control` (rejecting `Actor::Extension`).
3. **Storage & Zero-Migration Parity (`crates/storage`)**:
   - `EventStore::search` and `EventStore::list_channels` execute with identical semantics across `InMemoryEventStore` and `SqliteEventStore` over existing schema `0001_initial.sql` (`idx_events_stream_id`).
4. **SDK & Single-Track CLI (`crates/gateway`, `crates/sdk`, `apps/cli`)**:
   - Typed methods on `OMachineClient`: `tokens().whoami()`, `runtime().controls_filtered(...)`, `blobs().presign(...)`, `timeline().{context, compact, surface, channels, event_get, event_search}`, `host().doctor()`.
   - Single-track CLI: `om control { list, inspect, call }` replaces deleted `om ext call`; `om events` exposes `{ list, get, search }`; new 1:1 namespaces `om timeline`, `om host`, `om state`, `om trace`, `om hook`; interactive `om chat` adds `/context`, `/compact [instructions]`, `/surface`.

## Plan

1. Record [ADR 0026](../decisions/0026-client-ready-core-surface-and-stateless-blob-tickets.md) and Spec `0026` (`Approved`).
2. Add canonical DTOs and reserved namespaces/commands in `crates/proto`.
3. Implement kernel seams (`EventStore::{search, list_channels}`, `ForegroundCompactor`/`BotPool` context & compact, `Gateway` Ed25519 blob tickets, built-in Control catalog, and Control Plane handlers) in `crates/kernel`.
4. Implement `InMemoryEventStore` and `SqliteEventStore` `search` and `list_channels` in `crates/storage`.
5. Wire `?ticket=` blob auth and typed client sub-APIs in `crates/gateway` and `crates/sdk`.
6. Mount `HostControlService` (`host.doctor`) in `apps/server` and upgrade `apps/cli` (deleting `om ext call`).
7. Add unit & integration tests across all layers, update repository docs, promote Spec `0026` to `Implemented`, run full verification matrix, push `main`, and verify CI green.

## Verification

- `node scripts/run-gates.mjs`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo test --doc --workspace --all-features`
- Dedicated tests for `token.whoami`, `control.list` reflection, `blob.presign` (streaming `Range 206` + `ETag 304` + expiry + live revocation + mismatch rejection), `timeline.{context, compact, surface, channels}`, `event.{get, search}`, `host.doctor`, and all new/updated `om` CLI subcommands and chat slash commands.

## Evidence

- Decision record: [ADR 0026](../decisions/0026-client-ready-core-surface-and-stateless-blob-tickets.md)
- Pure protocol contracts & reserved namespaces/commands: [crates/proto/src/permissions.rs](../../crates/proto/src/permissions.rs), [crates/proto/src/control.rs](../../crates/proto/src/control.rs), [crates/proto/src/lib.rs](../../crates/proto/src/lib.rs), [crates/proto/tests/unit/wire.rs](../../crates/proto/tests/unit/wire.rs)
- Kernel seams, acyclic `runtime <- bot <- foreground <- gateway <- kernel` alignment, Ed25519 presigned tickets, built-in Control catalog, and RPC handlers: [crates/kernel/src/lib.rs](../../crates/kernel/src/lib.rs), [crates/kernel/src/store.rs](../../crates/kernel/src/store.rs), [crates/kernel/src/identity.rs](../../crates/kernel/src/identity.rs), [crates/kernel/src/hook/registry.rs](../../crates/kernel/src/hook/registry.rs), [crates/kernel/src/runtime/align.rs](../../crates/kernel/src/runtime/align.rs), [crates/kernel/src/runtime/surface.rs](../../crates/kernel/src/runtime/surface.rs), [crates/kernel/src/foreground/mod.rs](../../crates/kernel/src/foreground/mod.rs), [crates/kernel/src/foreground/compactor.rs](../../crates/kernel/src/foreground/compactor.rs), [crates/kernel/src/foreground/context.rs](../../crates/kernel/src/foreground/context.rs), [crates/kernel/src/foreground/coordinator.rs](../../crates/kernel/src/foreground/coordinator.rs), [crates/kernel/src/foreground/worker.rs](../../crates/kernel/src/foreground/worker.rs), [crates/kernel/src/foreground/prompt.rs](../../crates/kernel/src/foreground/prompt.rs), [crates/kernel/src/bot/compactor.rs](../../crates/kernel/src/bot/compactor.rs), [crates/kernel/src/bot/pool.rs](../../crates/kernel/src/bot/pool.rs), [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/kernel/src/gateway/auth.rs](../../crates/kernel/src/gateway/auth.rs), [crates/kernel/src/gateway/data.rs](../../crates/kernel/src/gateway/data.rs), [crates/kernel/src/gateway/control/catalog.rs](../../crates/kernel/src/gateway/control/catalog.rs), [crates/kernel/src/gateway/control/authorize.rs](../../crates/kernel/src/gateway/control/authorize.rs), [crates/kernel/src/gateway/control/auth.rs](../../crates/kernel/src/gateway/control/auth.rs), [crates/kernel/src/gateway/control/runtime.rs](../../crates/kernel/src/gateway/control/runtime.rs), [crates/kernel/src/gateway/control/timeline.rs](../../crates/kernel/src/gateway/control/timeline.rs), [crates/kernel/tests/integration/client_surface.rs](../../crates/kernel/tests/integration/client_surface.rs)
- Zero-migration `EventStore::{search, list_channels}` backends & conformance suite: [crates/storage/src/in_memory/event.rs](../../crates/storage/src/in_memory/event.rs), [crates/storage/src/sqlite/event.rs](../../crates/storage/src/sqlite/event.rs), [crates/storage/tests/integration/conformance/event_store.rs](../../crates/storage/tests/integration/conformance/event_store.rs)
- Stateless `?ticket=` HTTP blob downloads & typed client/SDK APIs: [crates/gateway/src/server/blobs.rs](../../crates/gateway/src/server/blobs.rs), [crates/gateway/src/client/api/blobs.rs](../../crates/gateway/src/client/api/blobs.rs), [crates/gateway/src/client/api/host.rs](../../crates/gateway/src/client/api/host.rs), [crates/gateway/src/client/api/runtime.rs](../../crates/gateway/src/client/api/runtime.rs), [crates/gateway/src/client/api/telemetry.rs](../../crates/gateway/src/client/api/telemetry.rs), [crates/gateway/src/client/api/timeline.rs](../../crates/gateway/src/client/api/timeline.rs), [crates/gateway/src/client/api/tokens.rs](../../crates/gateway/src/client/api/tokens.rs), [crates/sdk/src/lib.rs](../../crates/sdk/src/lib.rs), [crates/gateway/tests/integration/control_and_blobs.rs](../../crates/gateway/tests/integration/control_and_blobs.rs)
- Server `HostControlService` (`host.doctor`) & single-track `om` CLI parity: [apps/server/src/host_control.rs](../../apps/server/src/host_control.rs), [apps/server/src/cli/ops.rs](../../apps/server/src/cli/ops.rs), [apps/server/src/runtime.rs](../../apps/server/src/runtime.rs), [apps/server/tests/integration/ops.rs](../../apps/server/tests/integration/ops.rs), [apps/cli/src/cli/mod.rs](../../apps/cli/src/cli/mod.rs), [apps/cli/src/cli/control.rs](../../apps/cli/src/cli/control.rs), [apps/cli/src/cli/token.rs](../../apps/cli/src/cli/token.rs), [apps/cli/src/cli/blob.rs](../../apps/cli/src/cli/blob.rs), [apps/cli/src/cli/events.rs](../../apps/cli/src/cli/events.rs), [apps/cli/src/cli/timeline.rs](../../apps/cli/src/cli/timeline.rs), [apps/cli/src/cli/host.rs](../../apps/cli/src/cli/host.rs), [apps/cli/src/cli/state.rs](../../apps/cli/src/cli/state.rs), [apps/cli/src/cli/trace.rs](../../apps/cli/src/cli/trace.rs), [apps/cli/src/cli/hook.rs](../../apps/cli/src/cli/hook.rs), [apps/cli/src/cli/chat/commands.rs](../../apps/cli/src/cli/chat/commands.rs), [apps/cli/src/cli/chat/mod.rs](../../apps/cli/src/cli/chat/mod.rs), [apps/cli/src/cli/ui/mod.rs](../../apps/cli/src/cli/ui/mod.rs), [apps/cli/src/cli/ui/identity.rs](../../apps/cli/src/cli/ui/identity.rs), [apps/cli/src/cli/ui/runtime.rs](../../apps/cli/src/cli/ui/runtime.rs), [apps/cli/src/cli/ui/timeline.rs](../../apps/cli/src/cli/ui/timeline.rs), [apps/cli/src/cli/ui/diagnostics.rs](../../apps/cli/src/cli/ui/diagnostics.rs), [apps/cli/tests/unit/env_and_cli.rs](../../apps/cli/tests/unit/env_and_cli.rs), [apps/cli/tests/unit/stream_and_commands.rs](../../apps/cli/tests/unit/stream_and_commands.rs), [apps/cli/tests/integration/cli_end_to_end.rs](../../apps/cli/tests/integration/cli_end_to_end.rs)
