# First-Party Hot-Pluggable MCP Adapter Extension (`extensions/mcp`, `oms` `ExtensionHost`, `om ext` / `om-mcp`)

Artifact-Version: 1
Status: Implemented

## Intent

Ship O-Machine's first-party Model Context Protocol (MCP) adapter (`extensions/mcp`, package `mcp`) as a standalone, hot-pluggable out-of-process extension (`extension.toml` + `oms-ext-mcp` + `om-mcp`) running over O-Machine's unified `ExtensionPlane` (`WS /v1/extension`) and `4 Upcalls × 5 Syscalls` contract ([ADR 0008](../decisions/0008-extension-plane-and-hot-plug-architecture.md)), with zero compile-time coupling to `apps/server` (`oms`) or `apps/cli` (`om`):

- Unified `stdio` child-process and Streamable HTTP (single-track, no deprecated `HTTP+SSE`) transports powered by `rmcp 3.12` and `process-wrap 11` under `unsafe_code = "forbid"`.
- Full headless OAuth 2.1 support (reactive `401/403` discovery, Pre-registered -> CIMD -> DCR client registration, PKCE `S256` + CSRF `state` + RFC 9207 `iss` verification, single-flight refresh rotation, `invalid_grant` purge, and `om mcp auth` loopback / `--manual` CLI relay via `om-mcp`).
- Zero-restart runtime hot-install/reload/remove supervised by `oms` `ExtensionHost`, backed by isolated `StateStore` (`ext:mcp:server:*`) definitions and `oms`'s host `0600` `FsSecretStore` (`<data-dir>/secrets/mcp.json`) via `secret.*` Syscalls — never inheriting host `secrets.env`.

Non-goals: deprecated MCP `2024-11-05` `HTTP+SSE` transport, compile-time inclusion in `oms`/`om`, dual-source `config.toml` MCP lists, or server-initiated `sampling`/`roots`/`elicitation` approval flows.

## Contract

1. **Declarative least-privilege manifest (`extensions/mcp/extension.toml`)**:
   - Declares `id = "mcp"`, `protocol = "om-ext/0-alpha"`, `runtime.command = "bin/oms-ext-mcp"`, `runtime.cli_command = "bin/om-mcp"`, `pass_env = []`.
   - Requests strictly minimal permissions: Upcalls `capability = true`, `control = true`, `control_namespaces = ["mcp"]` (`hook = false`, `observe = false`), Syscalls `storage = true`, `secrets = true` (`timeline = false`, `prompt = false`, `inference = false`).
2. **Zero-`kernel` decoupled `extensions/mcp` crate**:
   - Always-on `contract`: pure `serde` DTOs (`MCP_STATE_PREFIX = "ext:mcp:server:"`), validation, and batch import parser (`mcpServers` JSON with automatic inline secret separation into `McpSecretUpdate`, plus native JSON/TOML `servers`).
   - `feature = "client"` (`om-mcp` binary): `McpControlClient` extension trait on `gateway::OMachineClient` plus standalone `om-mcp` CLI (`list | inspect | add | import | remove | enable | disable | reconnect | auth | logout | pin-accept`) automatically dispatched by `om mcp ...` with resolved `OMACHINE_*` environment injection.
   - `feature = "host"` (`oms-ext-mcp` binary): `McpHostPort` (`GatewayMcpHostPort` backed by `OMachineClient` + `ExtensionSender`, `InMemoryMcpHostPort` for fast unit tests), `McpManager` implementing `gateway::ExtensionHandler` (`Capability` Upcall + `Control` `"mcp.*"` Upcall), `McpSecretVault` + `McpHostCredentialStore` (host `SecretStore` keys `"server:<name>"` and `"oauth:<name>"`, single-flight refresh mutex, `invalid_grant` purge), `PendingAuthRegistry`, `McpClientHandler` (default-deny `sampling`/`roots`/`elicitation`), `McpToolRuntime` (`notifications/progress` -> `CapabilityProgress`, `CancelToken` -> `notifications/cancelled`, `Image`/`Audio`/`EmbeddedResource(Blob)` -> `POST /v1/blobs` `Part::Blob`), cross-provider JSON Schema normalizer, TOFU SHA-256 manifest pinning (`warn`/`strict`/`off`), hardened `stdio` (`env_clear()` + safe allowlist + `PYTHONUNBUFFERED=1` + process-group cleanup + async bounded `stderr` ring drain), and `MountedGroupRegistry` publishing atomic `CapabilitiesSync` frames (namespaced uniformly as `ext_mcp_<server>__<tool>`).
3. **Minimal host & CLI decoupling (`apps/server`, `apps/cli`)**:
   - `apps/server` (`oms`) has zero `mcp`/`rmcp` dependency; `ExtensionHost` supervises installed extensions under `0700 <data-dir>/extensions/<id>/`, mints per-run 256-bit in-memory least-privilege tokens revoked immediately on exit, persists extension secrets inside `0600 <data-dir>/secrets/<id>.json` (`FsSecretStore`), and deterministically wipes bundle + `ext:<id>:*` state/slots + secrets on `ext.remove`.
   - `apps/cli` (`om`) has zero `mcp`/`rmcp`/`sqlite`/`axum` dependency; provides `om ext { list | inspect | install | remove | enable | disable | reload | call }` (permission audit + `[y/N]` confirmation unless `--yes`, installing companion `om-<id>` into `<cli-dir>/extensions/`) and `om <name>` external subcommand dispatch.

## Plan

1. Replace `/v1/capability` in-place with unified `ExtensionPlane` (`/v1/extension`), 3 symmetric remote bridges, `Observe` streaming, 5-Syscall client wrappers, and `ExtensionClient` SDK (`crates/proto`, `crates/kernel`, `crates/gateway`).
2. Add `ExtensionManifest` (`proto`), hardened `.tar.gz` bundle helpers (`host`), `0600` `FsSecretStore` (`storage`), `oms` `ExtensionHost` (`apps/server`), and `om ext` / `om-<name>` external dispatch (`apps/cli`).
3. Refactor `extensions/mcp` onto `McpHostPort` + `ExtensionHandler` with `oms-ext-mcp` and `om-mcp` binaries, and completely remove `mcp` dependencies and legacy code from `apps/server` and `apps/cli`.
4. Verify full feature matrices, dependency tree purity, live hot-plug E2E workflow, and repository governance gates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p mcp --no-default-features --features client --all-targets -- -D warnings`
- `cargo clippy -p mcp --no-default-features --features host --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p o-machine-server --edges normal | grep -E "mcp|rmcp"` (empty)
- `cargo tree -p o-machine-cli --edges normal | grep -E "mcp|rmcp|sqlite|axum"` (empty)
- `cargo tree -p mcp --depth 1 --edges normal | grep "kernel"` (empty)
- `node scripts/run-gates.mjs`
- `cargo build --bin oms --bin om --bin oms-ext-mcp --bin om-mcp` + live 12-step hot-plug E2E verification

## Evidence

- Extension manifest, host archive helpers, and `0600` `FsSecretStore`: [crates/proto/src/extension.rs](../../crates/proto/src/extension.rs), [crates/host/src/extension.rs](../../crates/host/src/extension.rs), [crates/storage/src/fs/secret.rs](../../crates/storage/src/fs/secret.rs)
- Unified Extension Plane (`WS /v1/extension`), `ExtensionClient` SDK, and `ext.*` client: [crates/kernel/src/gateway/extension.rs](../../crates/kernel/src/gateway/extension.rs), [crates/gateway/src/server/extension.rs](../../crates/gateway/src/server/extension.rs), [crates/gateway/src/client/sdk.rs](../../crates/gateway/src/client/sdk.rs), [crates/gateway/src/client/ext.rs](../../crates/gateway/src/client/ext.rs)
- Host `ExtensionHost` & CLI `om ext` / `om-<name>` dispatch: [apps/server/src/extensions/mod.rs](../../apps/server/src/extensions/mod.rs), [apps/server/src/extensions/supervisor.rs](../../apps/server/src/extensions/supervisor.rs), [apps/server/tests/integration/extension_host.rs](../../apps/server/tests/integration/extension_host.rs), [apps/cli/src/cli/ext.rs](../../apps/cli/src/cli/ext.rs), [apps/cli/src/cli/external.rs](../../apps/cli/src/cli/external.rs), [apps/cli/tests/integration/ext_cli.rs](../../apps/cli/tests/integration/ext_cli.rs)
- Standalone hot-pluggable `extensions/mcp` (`oms-ext-mcp` + `om-mcp`) & E2E suites: [extensions/mcp/extension.toml](../../extensions/mcp/extension.toml), [extensions/mcp/Cargo.toml](../../extensions/mcp/Cargo.toml), [extensions/mcp/src/lib.rs](../../extensions/mcp/src/lib.rs), [extensions/mcp/src/env.rs](../../extensions/mcp/src/env.rs), [extensions/mcp/src/host_port.rs](../../extensions/mcp/src/host_port.rs), [extensions/mcp/src/contract.rs](../../extensions/mcp/src/contract.rs), [extensions/mcp/src/client.rs](../../extensions/mcp/src/client.rs), [extensions/mcp/src/cli/mod.rs](../../extensions/mcp/src/cli/mod.rs), [extensions/mcp/src/bin/oms_ext_mcp.rs](../../extensions/mcp/src/bin/oms_ext_mcp.rs), [extensions/mcp/src/bin/om_mcp.rs](../../extensions/mcp/src/bin/om_mcp.rs), [extensions/mcp/src/vault.rs](../../extensions/mcp/src/vault.rs), [extensions/mcp/src/oauth.rs](../../extensions/mcp/src/oauth.rs), [extensions/mcp/src/bridge.rs](../../extensions/mcp/src/bridge.rs), [extensions/mcp/src/supervisor.rs](../../extensions/mcp/src/supervisor.rs), [extensions/mcp/src/manager.rs](../../extensions/mcp/src/manager.rs), [extensions/mcp/tests/unit.rs](../../extensions/mcp/tests/unit.rs), [extensions/mcp/tests/e2e.rs](../../extensions/mcp/tests/e2e.rs), [extensions/mcp/tests/stdio_e2e.rs](../../extensions/mcp/tests/stdio_e2e.rs)
- Hygiene gate extension: [scripts/verify-rust-hygiene.mjs](../../scripts/verify-rust-hygiene.mjs)
