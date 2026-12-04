# 0007 — First-Party MCP Adapter (`rmcp 3.12`), Single-Track Dynamic Config, and `ControlNamespace` Seam

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's headless daemon (`oms`) needs a production-ready Model Context Protocol (MCP) adapter to mount third-party local (`stdio`) and remote (`Streamable HTTP`) tool ecosystems dynamically as `CapabilityGroup`s without restarting the kernel, leaking secrets, or bloating `crates/kernel` and `apps/cli`.

Real-world MCP deployments carry steep protocol, security, and operational hazards: headless OAuth 2.1 (PKCE, CIMD, DCR, SSRF-safe metadata discovery, refresh token rotation, `invalid_grant`), orphan child process trees under `unsafe_code = "forbid"`, `stderr` pipe deadlocks, cross-provider JSON Schema incompatibilities (notably Gemini), KV-cache invalidation from flapping servers, and rug-pull tool definition drift. Additionally, `oms` enforces an operator-owned read-only `config.toml` contract and a unified three-plane Gateway, creating an architectural choice for how extensions expose hot-reloadable management RPCs and store server definitions and secrets.

## Decision Drivers

- **Single-track architecture**: Avoid dual-source config reconciliation (`config.toml` vs `StateStore`) and deprecated protocol shims (`HTTP+SSE`).
- **Microkernel purity & zero `Arc` cycles**: Keep `crates/kernel` free of MCP/HTTP/OAuth dependencies and guarantee acyclic runtime ownership across `Gateway`, `CapabilityRegistry`, and extensions.
- **Pragmatic reuse of official SDKs**: Avoid hand-rolling MCP JSON-RPC framing, Streamable HTTP session recovery, OAuth 2.1 discovery/SSRF protection, or cross-platform process groups when mature Rust crates align 1:1 with workspace dependencies.
- **Defense in depth**: Isolate credentials in `0600` host vault files separate from SQLite backups and `workspace/`, clear ambient `stdio` child env, default-deny server-initiated requests, and keep `apps/cli` (`om`) free of heavy runtime dependencies.
- **Smooth operator UX**: Support zero-restart hot-reload, headless OAuth via `om mcp auth` loopback/manual relay, and default `warn` manifest pinning (overridable to `strict`/`off`).

## Considered Options

1. **`extensions/mcp` (`rmcp 3.12` + `process-wrap 11`) split into `client` / `host` features, Streamable HTTP single-track, dynamic `StateStore` + `0700/0600` host vault, default `warn` pinning, mounted on a symmetric `Gateway::register_control_namespace` seam** (Chosen)
2. **Hand-rolled MCP JSON-RPC + OAuth 2.1 client inside `extensions/mcp`**
3. **Ad-hoc `/v1/mcp/*` HTTP routes in `apps/server` or raw `state.set` polling from `om`**
4. **Layered MCP definitions in `config.toml` + `StateStore` overrides, plus legacy `HTTP+SSE` fallback**

## Decision Outcome

Chosen option: **Option 1** — adopt official `rmcp 3.12` + `process-wrap 11` behind `extensions/mcp`'s `host` feature (with a lightweight `client` feature for `om`), standardize exclusively on `stdio` and Streamable HTTP, store non-secret server definitions strictly in `StateStore` (`mcp:server:*`) and secrets/OAuth tokens strictly in `0700/0600 <data-dir>/mcp/{secrets,oauth}/`, default anti-rug-pull pinning to `warn`, and mount `mcp.*` RPCs via a thin reserved-safe `ControlNamespace` seam on `kernel::gateway::Gateway`.

### Positive Consequences

- **1:1 dependency alignment**: `rmcp 3.12.1` shares the workspace's `reqwest 0.13`, `base64 0.23`, `sha2 0.11`, `rand 0.10`, `zeroize 1.9`, and `thiserror 2`, while providing `process-wrap 11`, SSRF-filtered OAuth discovery, `CredentialRefreshGuard`, `on_refresh_token_rejected`, and HTTP `404` session re-initialization out of the box.
- **Zero config brain-split**: All MCP lifecycle actions (`om mcp add/import/remove/enable/disable/auth/pin-accept`) flow through one authoritative `StateStore` + `McpManager` reconciliation loop without mutating `config.toml`.
- **Reusable microkernel seam**: `ControlNamespace` mirrors `CapabilityRegistry::register_group` cleanly — centralizing auth (`planes.control`), reserving built-in kernel namespaces, and serving future `extensions/{scheduler,channels,memory}` without duplicating HTTP transport plumbing.
- **Lean CLI binary**: `o-machine-cli` depends only on `mcp` (`features = ["client"]`) and pulls zero `rmcp`, `axum`, `process-wrap`, or `sqlite` crates.

### Negative Consequences

- Operators who manage infrastructure declaratively in Git apply MCP manifests via `om mcp import <file>` rather than editing `config.toml` directly.
- Legacy MCP servers that speak only the deprecated `2024-11-05` `HTTP+SSE` transport are intentionally unsupported until upgraded or bridged to Streamable HTTP.

## Pros and Cons of the Options

### Option 1: Official `rmcp 3.12` + Single-Track Dynamic `StateStore` + `0600` Vault + `ControlNamespace`

- Good, because it eliminates thousands of lines of error-prone OAuth/SSE/JSON-RPC boilerplate while preserving full control over schema normalization, KV-cache anti-flapping, `Heartbeat`/`CancelToken` bridging, and `BlobStore` offloading.
- Good, because `ControlNamespace` preserves O-Machine's single authenticated Control Plane and works identically in HTTP and in-process tests.
- Bad, because it introduces a dependency on `rmcp` and `oauth2` inside `apps/server` (strictly isolated from `crates/kernel` and `apps/cli`).

### Option 2: Hand-Rolled MCP + OAuth 2.1 Client

- Good, because it minimizes external dependencies.
- Bad, because re-implementing RFC 9728, RFC 8414, CIMD, DCR, SSRF-safe DNS/redirect filtering, PKCE, and Streamable HTTP session recovery invites subtle security bugs and maintenance drift.

### Option 3: Ad-hoc `/v1/mcp/*` HTTP Routes or `state.set` Polling

- Good, because `crates/kernel` needs zero edits.
- Bad, because ad-hoc HTTP routes fragment the three-plane abstraction and duplicate auth/failover logic, while `state.set` polling cannot support ephemeral server-side PKCE `code_verifier` custody (`mcp.auth.begin/complete`), live status inspection, or synchronous validation.

### Option 4: Dual-Source `config.toml` + `StateStore` & Legacy `HTTP+SSE`

- Good, because it supports editing `config.toml` directly and older pre-2025 servers.
- Bad, because merging static read-only `config.toml` definitions with dynamic runtime mutations creates shadowing/delete ambiguities, and carrying deprecated `HTTP+SSE` adds dual transport code paths.

## Links

- Spec: [0009 — First-Party MCP Adapter](../specs/0009-mcp-adapter.md)
- MCP Specification (`2025-11-25` / Authorization & Streamable HTTP): https://modelcontextprotocol.io/specification/2025-11-25
- Official Rust MCP SDK (`rmcp` 3.12): https://github.com/modelcontextprotocol/rust-sdk
- Exponential Backoff and Jitter (AWS Architecture Blog): https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
