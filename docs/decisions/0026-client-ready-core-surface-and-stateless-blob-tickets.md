# 0026 — Client-Ready Core Surface: Stateless KERI-Signed Blob Tickets, Unified Core `control.list` Reflection, and Exposing Existing Kernel Primitives Without Microkernel Bloat

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's first-party extensions (`workspace`, `mcp`, `scheduler`, `memory`, `browser`, `realtime`, `embodied`) evolved a rich **Client-First** Control Plane with full `ControlActionSpec` JSON Schemas and 1:1 companion CLIs, while the core microkernel (`crates/kernel`, `crates/gateway`, `apps/server`, `apps/cli`) still reflected an earlier syscall-first surface. Building rich Web, Desktop, Mobile, IDE, and multi-language SDK clients surfaced four concrete structural gaps:

1. **Identity & Control Reflection Blindness**: Non-admin device and extension tokens could not inspect their own `source_id`, permissions, or expiry (`token.whoami`), and `control.list` advertised `ext.*`, `oracle.*`, and extensions while omitting the kernel's own 55+ built-in Control Plane RPCs and parameter schemas.
2. **Browser Media Streaming Friction**: `GET /v1/blobs/{id}` already supported `ETag 304` and RFC 9110 `Range 206` streaming, but strictly required `Authorization: Bearer` headers — preventing native browser `<img>`, `<video>`, `<audio>`, and `<a download>` elements from streaming directly without buffering entire blobs into client memory.
3. **Unexposed Existing Kernel Primitives**: The kernel already owned `ForegroundCompactor::{load, compact_now}`, `bot::compactor::compact_bot_now`, `TurnSurface::{for_foreground, for_bot}`, `EventStore::range`, and `apps/server`'s `DoctorReport`, yet none were reachable over the Control Plane, nor were filtered event lookup/search or persisted channel discovery.
4. **CLI Duplication & Microkernel Boundary Risk**: `om ext call` lived under `om ext` instead of `om control`, `om` lacked direct subcommands for several existing core RPCs, and multi-extension approval UX risked pulling domain approval state machines into `crates/kernel` even though `HookPoint::BeforeCapability` (`FailClosed` + `allow_heartbeat: true` + `HookProgress`) already solves pre-execution human approval cleanly out of process.

## Decision Drivers

- **Zero microkernel bloat & zero SQLite DDL migrations**: Expose existing internal kernel/server primitives directly without adding domain approval engines or schema migrations (`idx_events_stream_id` already indexes all three timelines).
- **Zero-trust revocation parity on browser media URLs**: Any query-authenticated blob URL must stay short-lived, bind strictly to one `BlobId`, work across stateless multi-replica servers, and terminate immediately when its issuing bearer token is revoked.
- **Lean `status` polling vs rich `control.list` reflection**: Clients polling `status` should not receive tens of kilobytes of static JSON Schemas, while clients calling `control.list` should discover every callable Control Plane namespace uniformly.
- **Single-track pre-1.0 cleanliness**: Consolidate `om control call` and delete `om ext call`; keep all new kernel RPCs inside existing reserved namespaces (`token.*`, `control.*`, `blob.*`, `timeline.*`, `event.*`) plus host-owned `host.*` in `apps/server`.

## Considered Options

1. **Stateless Ed25519-signed `?ticket=` blob URLs with live `TokenStore` revocation checks + unified `control.list` reflection (keeping `status` lean) + exposing existing primitives on existing namespaces + keeping approvals in `BeforeCapability` hooks** (Chosen)
2. **Stateful in-memory blob ticket table (or passing raw `?token=<bearer>` on URLs) + dumping all built-in schemas into `status` + adding a built-in kernel `approval.*` state machine**
3. **Pushing client-facing context, search, and media presigning into a separate BFF/proxy extension outside `crates/kernel` and `crates/gateway`**

## Decision Outcome

Chosen option: **Option 1** — expose the minimal orthogonal Client-Ready Core Surface directly across existing planes with zero DDL migrations and zero new external dependencies:

- **Stateless `blob.presign` + Live Revocation Check**: `Gateway` signs compact `(blob_id, token_id, expires_at_ms, disposition)` tickets (`1..=300s` TTL) using its installed KERI `SigningKeySecret` (domain-prefixed `"o-machine:blob-presign-v1\0"`, ephemeral fallback key for identity-less tests). `GET`/`HEAD /v1/blobs/{id}?ticket=...` verifies both the Ed25519 signature/expiry and a live `TokenStore::lookup_active_by_id` check, constructing the same `BlobAccessGrant` used by `Authorization: Bearer` streams (`Referrer-Policy: no-referrer`, optional sanitized `Content-Disposition: attachment`).
- **Unified `control.list` vs Lean `status`**: A declarative kernel built-in catalog (`crates/kernel/src/gateway/control/catalog.rs`) feeds `control.list` (`scope: all | kernel | extensions`, optional `namespace` filter), while `status.control_services` remains scoped to mounted runtime services (`host` + `extensions` + `ext`).
- **Existing Primitives Wired on Existing Namespaces**: `token.whoami`, `timeline.{context, compact, surface, channels}`, `event.{get, search}`, and `apps/server`'s operator-only `host.doctor` (hoisting canonical `DoctorStatus`/`DoctorCheck`/`DoctorReport` into `crates/proto`).
- **No Kernel Approval State Machine**: Pre-execution human approval stays strictly out-of-kernel using existing `HookPoint::BeforeCapability` (`FailClosed` + `allow_heartbeat: true` + `ExtensionClientFrame::HookProgress`) + `SignalBus` + `ControlNamespace`.
- **Single-Track CLI Consolidation**: Move generic RPC invocation to `om control call` (deleting `om ext call`), upgrade `om events` to `{ list, get, search }`, add `om timeline`, `om host`, `om state`, `om trace`, `om hook`, `om token whoami`, `om blob { upload, presign }`, and interactive `om chat` `/context`, `/compact`, `/surface`.

### Positive Consequences

- Web, Desktop, Mobile, IDE, and multi-language SDK clients get self-discovery, identity introspection, zero-copy browser media streaming (`Range 206`), context occupancy/manual `/compact`, event lookup/search, channel inbox enumeration, and remote diagnostics with zero SQLite migrations.
- Multi-replica stateless cloud deployments share presigned ticket verification automatically via `OMACHINE_SIGNING_KEY`, and `token.revoke` kills active presigned streams immediately.
- Preserves microkernel purity by keeping approval policies out of `crates/kernel`.

### Negative Consequences

- Pre-1.0 breaking CLI changes (`om ext call` removed in favor of `om control call`, `om events` switched to subcommands) and `control.list` default output expanding to include kernel built-ins require atomic updates across CLI tests, kernel tests, and docs.
- `EventStore::search` performs bounded per-timeline scans over `events` rather than full-text FTS indexing (intentional: semantic/FTS retrieval belongs in `extensions/memory`).

## Pros and Cons of the Options

### Option 1: Stateless KERI Tickets + Unified `control.list` + Direct Primitive Exposure

- Good, because it reuses battle-tested internal kernel primitives directly, requires zero DB migrations and zero new crates, works across stateless replicas, and enforces instant token revocation on media streams.
- Bad, because adding kernel services to `control.list` and consolidating `om ext call` / `om events` require atomic pre-1.0 test updates.

### Option 2: Stateful Ticket Table / Raw `?token=` + Kernel Approval Engine

- Good, because stateful ticket tables are trivial for single-node demos.
- Bad, because raw `?token=` leaks long-lived bearer credentials into browser history/proxy logs; in-memory ticket tables break multi-replica cloud deployments; dumping full schemas into `status` bloats every health poll; and a kernel approval engine duplicates `HookPoint::BeforeCapability` (`allow_heartbeat`) while locking policy into the microkernel.

### Option 3: External BFF Proxy Extension

- Good, because it avoids touching `crates/kernel`.
- Bad, because an external extension cannot securely inspect another token's `TokenPolicy` (`token.whoami`), cannot acquire `foreground_tape_lock` for safe `timeline.compact`, cannot read `TurnSurface` directly, and cannot validate `?ticket=` natively on `GatewayServer`'s `/v1/blobs/{id}` endpoint.

## Links

- Governing Spec: [0026 — Client-Ready Core Surface](../specs/0026-client-ready-core-surface.md)
- Related ADR: [0004 — Microkernel v1 baseline](0004-microkernel-v1-baseline.md)
- Related ADR: [0017 — Symmetric least-privilege extension authorization across supervised, sidecar, token, and pairing paths](0017-symmetric-extension-authorization-and-external-sidecars.md)
- Related ADR: [0018 — Orthogonal `event.append` with Turn-boundary locking and first-class `Signal::TokenRevoked`](0018-passive-event-append-and-token-revocation-signals.md)
- Related ADR: [0021 — Pure-kernel primitives: `Bot.labels`, kernel-owned single-track `ext.*`, `ReasoningEffort`, and normalized `Event.idempotency_key`](0021-core-primitives-labels-ext-directory-and-reasoning.md)
- Related ADR: [0022 — Link-time capability symbol resolution and surface-driven system prompt assembly](0022-dynamic-capability-linking-and-surface-driven-prompts.md)
