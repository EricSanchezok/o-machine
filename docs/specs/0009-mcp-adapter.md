# First-Party MCP Adapter & Control Plane Namespace Seam (`crates/kernel`, `extensions/mcp`, `apps/server`, `apps/cli`)

Artifact-Version: 1
Status: Implemented

## Intent

Ship O-Machine's first-party Model Context Protocol (MCP) adapter (`extensions/mcp`, package `mcp`) alongside a clean, reserved-safe Control Plane extension seam (`ControlNamespace`) on `kernel::gateway::Gateway`, delivering:

- Unified `stdio` child-process and Streamable HTTP (single-track, no deprecated `HTTP+SSE`) transports powered by `rmcp 3.12` and `process-wrap 11` under `unsafe_code = "forbid"`.
- Full headless OAuth 2.1 support (reactive `401/403` discovery, Pre-registered -> CIMD -> DCR client registration, PKCE `S256` + CSRF `state` + RFC 9207 `iss` verification, single-flight refresh rotation, `invalid_grant` purge, and `om mcp auth` loopback / `--manual` CLI relay).
- Zero-restart runtime hot-reload backed by single-track `StateStore` (`mcp:server:*`) definitions and an isolated `0700 <data-dir>/mcp/` host vault (`0600` inline secrets and OAuth tokens), preserving KV-cache stability across transient disconnects.

Non-goals: deprecated MCP `2024-11-05` `HTTP+SSE` transport, dual-source `config.toml` MCP lists, or server-initiated `sampling`/`roots`/`elicitation` approval flows.

## Contract

1. **Microkernel Control Plane seam (`crates/kernel/src/gateway/`)**:
   - `ControlNamespace` exposes one async method (`handle(&self, action: &str, payload: Value) -> Result<Value>`).
   - `Gateway::register_control_namespace` / `unregister_control_namespace` enforce lowercase ASCII `[a-z0-9_-]` (`1..=30`), forbid shadowing built-in kernel namespaces (`status`, `config`, `slot`, `model`, `capability`, `metrics`, `usage`, `trace`, `blob`, `state`, `bot`, `event`, `token`, `identity`, `pair`), keep auth (`planes.control`) and error envelopes centralized in `Gateway::handle_control`, and preserve zero runtime `Arc` cycles.
   - `OMachineClient::control_ok` (`crates/gateway/src/client/control.rs`) is public so typed extension clients reuse endpoint failover and structured error decoding.
2. **Feature-split `extensions/mcp` crate**:
   - Always-on `contract`: pure `serde` DTOs, validation, and batch import parser (`mcpServers` JSON with automatic inline secret separation into `McpSecretUpdate`, plus native JSON/TOML `servers`).
   - `feature = "client"`: `McpControlClient` extension trait on `gateway::OMachineClient` with zero `rmcp`, `axum`, `process-wrap`, or `sqlite` dependencies (used by `om`).
   - `feature = "host"`: `McpManager` (`ControlNamespace` for `mcp.{list,get,put,delete,set_enabled,reconnect,pin_accept,auth.begin,auth.complete,auth.revoke}`), `McpSecretVault` + `McpFileCredentialStore` (`0600` atomic files, single-flight refresh mutex, `invalid_grant` purge), `PendingAuthRegistry`, `McpClientHandler` (default-deny `sampling`/`roots`/`elicitation`), `McpToolCapability` (`notifications/progress` -> `Heartbeat`, `CancelToken` -> `notifications/cancelled`, `Image`/`Audio`/`EmbeddedResource(Blob)` -> `BlobStore` `Part::Blob`), cross-provider JSON Schema normalizer (`$defs`/`$ref` bounded inline, Gemini-strict keyword stripping, deterministic `<= 32`-char tool-name sanitization), TOFU SHA-256 manifest pinning (default `warn`, overridable to `strict`/`off`), hardened `stdio` (`env_clear()` + safe allowlist + `PYTHONUNBUFFERED=1` + process-group cleanup + async bounded `stderr` ring drain), and anti-flapping jittered reconnect supervision.
3. **Server & CLI integration (`apps/server`, `apps/cli`)**:
   - `ServerLayout::mcp_dir()` creates `0700 <data-dir>/mcp/` and rejects `workspace.dir` overlap.
   - `apps/server/src/env.rs::build_mcp_env_snapshot` injects allowlisted baseline env and `0600 secrets.env > Process Env` placeholder lookup (zero `std::env` in `extensions/mcp`, enforced by `scripts/verify-rust-hygiene.mjs`).
   - `ServerDaemon` recovers persisted MCP servers non-blockingly at startup and shuts them down cleanly before `kernel.shutdown()` and `storage.shutdown()`.
   - `om mcp { list | inspect | add | import | remove | enable | disable | reconnect | auth | logout | pin-accept }` provides full remote management and local `127.0.0.1` loopback / `--manual` OAuth relay.

## Plan

1. Add `ControlNamespace` to `crates/kernel/src/gateway/` and promote `OMachineClient::control_ok`.
2. Add `extensions/mcp` to workspace and extend `scripts/verify-rust-hygiene.mjs` to cover `extensions/`.
3. Implement `contract`, `client`, `schema`, `vault`, `oauth`, `bridge`, `supervisor`, and `manager` plus unit, Streamable HTTP + OAuth 2.1, and `stdio` E2E tests.
4. Wire `McpManager` into `ServerDaemon` (`apps/server`) and `om mcp` commands into `apps/cli`.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p mcp --no-default-features -- -D warnings`
- `cargo clippy -p mcp --no-default-features --features client -- -D warnings`
- `cargo clippy -p mcp --no-default-features --features host -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p o-machine-cli -e normal | grep -iE "sqlite|rmcp|axum"` (empty)
- `node scripts/run-gates.mjs`
- `cargo build --bin oms --bin om`

## Evidence

- Microkernel `ControlNamespace` seam & tests: [crates/kernel/src/gateway/control.rs](../../crates/kernel/src/gateway/control.rs), [crates/kernel/src/gateway/mod.rs](../../crates/kernel/src/gateway/mod.rs), [crates/kernel/tests/integration/gateway.rs](../../crates/kernel/tests/integration/gateway.rs)
- Gateway shared typed RPC helper: [crates/gateway/src/client/control.rs](../../crates/gateway/src/client/control.rs)
- `extensions/mcp` implementation & unit/HTTP+OAuth/`stdio` E2E suites: [extensions/mcp/Cargo.toml](../../extensions/mcp/Cargo.toml), [extensions/mcp/src/lib.rs](../../extensions/mcp/src/lib.rs), [extensions/mcp/src/contract.rs](../../extensions/mcp/src/contract.rs), [extensions/mcp/src/client.rs](../../extensions/mcp/src/client.rs), [extensions/mcp/src/schema.rs](../../extensions/mcp/src/schema.rs), [extensions/mcp/src/vault.rs](../../extensions/mcp/src/vault.rs), [extensions/mcp/src/oauth.rs](../../extensions/mcp/src/oauth.rs), [extensions/mcp/src/bridge.rs](../../extensions/mcp/src/bridge.rs), [extensions/mcp/src/supervisor.rs](../../extensions/mcp/src/supervisor.rs), [extensions/mcp/src/manager.rs](../../extensions/mcp/src/manager.rs), [extensions/mcp/tests/unit.rs](../../extensions/mcp/tests/unit.rs), [extensions/mcp/tests/e2e.rs](../../extensions/mcp/tests/e2e.rs), [extensions/mcp/tests/stdio_e2e.rs](../../extensions/mcp/tests/stdio_e2e.rs)
- Server & CLI integration: [apps/server/src/layout.rs](../../apps/server/src/layout.rs), [apps/server/src/env.rs](../../apps/server/src/env.rs), [apps/server/src/runtime.rs](../../apps/server/src/runtime.rs), [apps/cli/src/cli/mcp.rs](../../apps/cli/src/cli/mcp.rs), [apps/cli/src/cli/ui/runtime.rs](../../apps/cli/src/cli/ui/runtime.rs), [apps/cli/tests/integration/cli_end_to_end.rs](../../apps/cli/tests/integration/cli_end_to_end.rs)
- Hygiene gate extension: [scripts/verify-rust-hygiene.mjs](../../scripts/verify-rust-hygiene.mjs)
