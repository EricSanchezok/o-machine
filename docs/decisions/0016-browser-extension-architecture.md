# 0016 — Standalone `extensions/browser` Sidecar, `PinchTab` HTTP Backend Behind `BrowserBackend`, Zero-Plaintext Credential Injection, and Deferred Media Plane

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's personal AI agents require reliable, authenticated, multi-Bot web browsing (research, SaaS workflows, form filling, document downloads/uploads, and previewing local dev servers) while preserving a clean upgrade path toward future real-time human viewing (Live View), direct user browser control, and local Chrome attachment.

Four architectural tensions govern how browser automation should land in O-Machine:

1. **Blast-radius and prompt-injection isolation**: Running Chromium inside `oms` (`apps/server`) violates O-Machine's minimal microkernel invariant and risks OOMing the core daemon. Running untrusted web browsing inside `extensions/workspace` (`oms-workspace`) collapses the security boundary between hostile web content (indirect prompt injection) and arbitrary shell/filesystem access, allowing prompt-injected pages to exfiltrate workspace files or profile cookies.
2. **Avoid reinventing a full CDP engine without creating brittle CLI glue**: Writing a production Chrome DevTools Protocol (CDP) automation engine from scratch (accessibility-tree pruning, deterministic `@ref` invalidation, stale-DOM retry, stealth patching, indirect prompt-injection scanning, handoff tab locking, and compositor screencasting) carries thousands of lines of maintenance burden. Conversely, shelling out to CLI-first agent browsers (`agent-browser`, `playwright-cli`) from Rust forces fragile argument formatting, stdout/stderr parsing, temp-file screenshot cleanup, and scattered per-session daemon socket management, while mounting `@playwright/mcp` directly through `extensions/mcp` suffers from single-session concurrency collisions and ~25-tool schema bloat.
3. **Persistent authentication without leaking credentials to LLMs**: Users should not re-authenticate repeatedly on routine sites, yet placing plaintext passwords or TOTP secrets into LLM prompts or `EventStore` exposes credentials to indirect prompt injection and log leakage. Meanwhile, browser engines such as `PinchTab` only handle HTTP Basic Auth natively rather than domain-bound web form credential vaults.
4. **Live View media transport shares scope with future voice and CUA**: Real-time bidirectional browser streaming (Live View + direct human mouse/keyboard takeover) faces the exact same network-topology choice (dedicated external media plane such as LiveKit/WebRTC vs a gateway binary stream relay) as full-duplex voice (`apps/voice`) and remote desktop CUA (`extensions/device`). Introducing ad-hoc reverse-proxy bypasses (e.g. Caddy `/browser-view` routes) breaks single-entrypoint deployment and NAT traversal, while introducing a gateway relay solely for browsers risks premature coupling before the unified media plane is designed.

## Decision Drivers

- **Zero core crate churn in Phase 1**: Keep `crates/proto`, `crates/kernel`, `crates/oracle`, `crates/gateway`, `apps/server`, and `apps/cli` completely unchanged on the `5 Upcalls × 9 Syscalls` contract ([0008](0008-extension-plane-and-hot-plug-architecture.md)); generalized multimodal tool-result encoding across all `crates/oracle` protocols and file types remains a separate cross-cutting design.
- **Physical isolation & defense in depth**: Isolate browser execution in its own unprivileged Docker Sidecar (`oms-browser`), separate from `oms` and `oms-workspace`, with dual-layer SSRF/private-IP blocking, indirect prompt-injection (IDPI) scanning and content-boundary wrapping, and zero plaintext secret exposure to LLMs.
- **Minimal, single-responsibility tool surface & single-track Rust SDK**: Mirror [0009](0009-workspace-extension-architecture.md) by shipping a pure-Rust `extensions/browser` crate (`om-ext-browser`, `unsafe_code = "forbid"`) built strictly on `crates/sdk`, exposing 6 single-responsibility Bot tools (`open`, `snapshot`, `act`, `download`, `inspect`, `handoff`) with direct `/v1/blobs` bridging and KV-cache-preserving `BeforeInfer` (`Zone 3A`) live tab awareness.
- **Clean HTTP backend reuse with zero vendor lock-in**: Reuse a pinned, permissive-licensed HTTP browser control server (`PinchTab`, MIT) behind an internal `BrowserBackend` trait (~60 LOC) so all O-Machine contracts, `BotId` lifecycle management, `BlobStore` bridging, SSRF policy, and credential vaulting remain 100% repository-owned.
- **Honest memory-vs-isolation boundaries under multi-Bot concurrency**: Stage 0 live benchmarking of `PinchTab v0.15.2` confirmed that each dedicated Chrome instance consumes ~300–900 MB RSS depending on OS/workload, whereas `pinchtab server` idles at ~30 MB RSS and cleans up cleanly to 1 process on stop. Public ephemeral research therefore shares a tab-owned anonymous pool by default, while strict cookie isolation (`isolated: true`) and named persistent profiles (`work`, `personal`) run in dedicated auto-hibernating Chromium instances (and credential injection via `fill_secret` is strictly forbidden inside the shared unisolated pool).
- **Verified future readiness for Live View & direct user takeover**: Defer real-time media transport cleanly to the future unified media plane (`apps/voice` / CUA / desktop workbench) while verifying empirically that the chosen backend already provides live compositor streaming (`WS /screencast`), protocol-level `handoff`/`resume` tab locking (`409 tab_paused_handoff`), coordinate mouse input (`mouse-move`/`down`/`up`/`wheel`), and CJK IME-safe text insertion (`keyboard-inserttext`).

## Considered Options

1. **Standalone `extensions/browser` (`om-ext-browser`) Sidecar wrapping pinned `PinchTab` (MIT) behind an internal `BrowserBackend` trait, 6-tool Bot surface + `BeforeInfer` (`Zone 3A`) tab awareness, hybrid ephemeral-pool + isolated/persistent profile instances, single-master-key zero-plaintext `fill_secret` credential vault, and deferred real-time media transport** (Chosen)
2. **Custom pure-Rust CDP engine implemented from scratch inside `extensions/browser`**
3. **Rust CLI wrapper around `vercel-labs/agent-browser` (or running `agent-browser` CLI inside a second `oms-workspace` container via `exec`)**
4. **Direct `@playwright/mcp` integration via `extensions/mcp` combined with reverse-proxy `/browser-view` routing in `deploy/Caddyfile`**

## Decision Outcome

Chosen option: **Option 1** — implement `extensions/browser` (`om-ext-browser`: `oms-ext-browser` + `om-browser` + `extension.toml`) as a standalone pure-Rust `ExtensionPlane` sidecar (`deploy/Dockerfile.browser` + `deploy/docker-compose.browser.yml`), supervising a single pinned `pinchtab server` process behind an internal `BrowserBackend` trait and deferring real-time media-plane transport until `apps/voice` and desktop workbench surfaces unify it.

1. **Three-Container Physical Topology**: Cloud deployments separate `oms` (microkernel/secrets/DB), `oms-workspace` (shell/code execution), and `oms-browser` (Chromium + CJK fonts + `oms-ext-browser` + isolated `/var/lib/om-browser` volume). Artifacts cross boundaries strictly via content-addressed `BlobId`s (`/v1/blobs`); `oms-browser` has zero access to `oms` secrets or `/workspace` files.
2. **Thin Pure-Rust Facade Over Pinned `PinchTab` (`BrowserBackend` Trait)**: `oms-ext-browser` manages one loopback-bound `pinchtab server` child process via `process-wrap` (`KillOnDrop`) and communicates exclusively over typed `reqwest` HTTP/JSON + raw binary responses (`GET /tabs/{id}/screenshot?raw=true`, inline base64 `POST /tabs/{id}/upload`, `POST /macro`, `GET /tabs/{id}/snapshot?diff=true`). All PinchTab-specific HTTP wiring stays isolated in `backend/pinchtab.rs`, allowing future swap or addition of CDP, `agent-browser`, or remote browser backends without touching tools, policies, or session logic.
3. **Minimal 6-Tool Bot Surface + KV-Cache-Safe `BeforeInfer` Awareness**: Expose six orthogonal, full-word tools (`open`, `snapshot`, `act`, `download`, `inspect`, `handoff`) under `AgentExposure::Bot` (group `"browser"`). Static `Zone B0C` instructions carry only profile/credential metadata to preserve prefix KV-caching, while a `fail_open` `BeforeInfer` hook injects a compact live `[Browser Tabs]` summary into `Zone 3A` only for Bots that currently own active tabs. `Signal::BotStatusChanged { status: Closed }` deterministically reaps owned tabs and isolated instances.
4. **Honest Hybrid Session Scheduling**: Unauthenticated transient browsing shares one warm anonymous Chrome instance partitioned by per-Bot tab ownership (`profile: None, isolated: false`), explicitly documented as tab-isolated rather than cookie-isolated. Strict cookie/storage isolation uses `isolated: true` ephemeral instances or named persistent profiles (`work`, `personal`) that launch lazily (~1s cold start) and hibernate automatically when idle with no active turns or paused handoffs.
5. **Three-Layer Authentication & Single-Master-Key `fill_secret` Vault**: Combine (a) persistent named profiles + encrypted `POST /state/save` & `/state/load` snapshots, (b) an operator-managed AEAD `credentials.vault` inside `BrowserLayout` (both vault encryption and PinchTab's `PINCHTAB_STATE_KEY` derived via HKDF-SHA256 from one root master key) where models invoke `act(op="fill_secret")` with fail-closed live-origin enforcement right before injection, in-process RFC 6238 TOTP generation, and prohibition inside the shared unisolated pool, and (c) `handoff` tab pause + future direct human takeover or local Chrome `attach` (`POST /instances/attach`) for passkeys/QR/high-risk challenges.
6. **Deferred Media Plane With Verified Backend Readiness**: Phase 1 ships with zero `crates/kernel`, `crates/gateway`, or `deploy/Caddyfile` changes. Stage 0 evaluation verified `PinchTab v0.15.2` already delivers binary JPEG frames over `WS /screencast`, `409 tab_paused_handoff` action locking, coordinate mouse events, and CJK `keyboard-inserttext`, preserving a clean seam for future LiveKit/WebRTC or gateway stream-relay integration.

### Positive Consequences

- **Zero microkernel or gateway bloat**: Phase 1 ships strictly in `extensions/browser` and `deploy/` with zero `5 × 9` contract changes and zero reverse-proxy hacks.
- **Minimal, clean, maintainable Rust codebase**: Reusing PinchTab's documented HTTP API eliminates thousands of lines of custom CDP/AXTree/stealth/IDPI code as well as brittle CLI subprocess parsing and temp-file cleanup.
- **Strong security posture by default**: Combines physical container separation, dual-layer SSRF/private-IP guards, PinchTab's built-in IDPI content scanning and `<untrusted_web_content>` wrapping, strict `fill_secret` origin/isolation enforcement, and single-root-key HKDF derivation.
- **Seamless future evolution**: Built-in `screencast`, `handoff`/`resume`, coordinate mouse/CJK IME input, and `POST /instances/attach` prepare both Desktop Workbench live takeover and local Mac/Windows Chrome attachment without rewriting the extension.

### Negative Consequences

- **Container bundles an external Go binary (~26 MB) alongside Chromium**: `deploy/Dockerfile.browser` pins and SHA-256-verifies a released `pinchtab` binary in addition to compiling `oms-ext-browser` and installing Chromium + CJK fonts.
- **Chromium-only default backend**: `PinchTab` targets Chromium/Chrome exclusively (no Firefox/WebKit); workloads requiring Firefox-level anti-bot engines (e.g. Camoufox) would require adding a second `BrowserBackend` implementation later.
- **Live visual viewing and automatic Bot wake-up after human takeover wait for Phase 2**: In Phase 1, `handoff` pauses tabs and captures preview screenshots, while interactive live streaming awaits the unified media plane and sidecar `ExtensionPermissions` expansion (`signal.emit` / `bot.talk`).

## Pros and Cons of the Options

### Option 1: Standalone `extensions/browser` Sidecar + Pinned `PinchTab` Behind `BrowserBackend` + Zero-Plaintext `fill_secret` + Deferred Media Plane

- Good, because it preserves O-Machine's single-track Rust SDK and 3-container blast-radius isolation, keeps extension glue minimal via typed HTTP REST calls, delivers verified IDPI/SSRF/handoff/screencast/CJK-IME capabilities immediately, and avoids premature media-plane coupling.
- Bad, because it introduces a pinned external Go binary dependency (`pinchtab`) in the browser sidecar image and defers real-time live viewing until the unified media plane lands.

### Option 2: Custom Pure-Rust CDP Engine Written From Scratch

- Good, because it removes all external binary dependencies and offers direct single-Chromium multi-`BrowserContext` memory tuning (~30 MB per context).
- Bad, because reimplementing AXTree extraction, ref invalidation, diffing, atomic macros, upload/download guards, IDPI scanning, stealth patching, and compositor screencasting from scratch duplicates mature open-source work and creates a large ongoing maintenance burden.

### Option 3: Wrap `vercel-labs/agent-browser` CLI / `.sock` Daemon (or Run It Inside `oms-workspace` via `exec`)

- Good, because `agent-browser` (Apache-2.0) is a fast-moving Rust binary with strong native features (snapshot diffs, `--auto-connect`, encrypted state, content boundaries, and auth vault), and running it in `oms-workspace` requires zero new Rust code.
- Bad, because `agent-browser` is architected as a CLI rather than an HTTP API server—wrapping it from Rust requires either brittle subprocess flag/stdout/temp-file glue or coupling to an undocumented per-session `.sock`/`.pid` daemon layout, while exposing it via `oms-workspace` `exec` grants untrusted browsing Bots full shell access that can read profile cookies or bypass domain flags.

### Option 4: Direct `@playwright/mcp` via `extensions/mcp` + Caddyfile `/browser-view` Bypass

- Good, because `@playwright/mcp` connects to `extensions/mcp` with zero new Rust code and Caddy routing requires no gateway changes for single-host Docker Compose.
- Bad, because `@playwright/mcp` is architected around a single shared browser session per connection (colliding under multi-Bot concurrency), injects 22–26 tool schemas (~13k–17k tokens) into Bot context, lacks `BlobStore` download/screenshot integration, and hard-coded Caddy routes break single-entrypoint UX and fail completely for NAT-behind remote browser nodes.

## Links

- Owning spec: [0017-browser-extension.md](../specs/0017-browser-extension.md)
- Architecture overview: [Architecture](../architecture.md)
- Related ADRs: [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md), [0009 — Standalone `extensions/workspace` execution extension, Cloud Linux Sidecar first, and non-blocking limits](0009-workspace-extension-architecture.md), [0011 — Unified `Signal` bus (`Observe` → `Signal`), tri-channel blast-radius isolation, and asynchronous inter-extension Pub/Sub](0011-unified-signal-bus-and-inter-extension-pubsub.md), [0012 — Declarative extension configuration (`[config]` / `[[config.fields]]`), isolated `ext.vault` storage, and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md)
- Upstream `PinchTab` repository (MIT) & Stage 0 benchmarked release (`v0.15.2`): https://github.com/pinchtab/pinchtab and https://github.com/pinchtab/pinchtab/releases/tag/v0.15.2
- Upstream `vercel-labs/agent-browser` (Apache-2.0, evaluated alternative): https://github.com/vercel-labs/agent-browser
- Upstream Microsoft `@playwright/mcp` (Apache-2.0, evaluated alternative): https://github.com/microsoft/playwright-mcp
- RFC 6238 — TOTP (Time-Based One-Time Password Algorithm): https://datatracker.ietf.org/doc/html/rfc6238
