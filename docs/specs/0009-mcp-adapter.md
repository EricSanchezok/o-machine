# First-Party Hot-Pluggable MCP Adapter Extension (`extensions/mcp`, `oms` `ExtensionHost`, `om ext` / `om-mcp`)

Artifact-Version: 1
Status: Implemented

## Intent

Ship O-Machine's first-party Model Context Protocol (MCP) adapter (`extensions/mcp`, package `om-ext-mcp`) as a standalone, hot-pluggable out-of-process extension (`extension.toml` + `oms-ext-mcp` + `om-mcp`) built on the unified official SDK (`crates/sdk`) and running over O-Machine's unified `ExtensionPlane` (`WS /v1/extension`) and `5 Upcalls × 9 Syscalls` contract ([ADR 0008](../decisions/0008-extension-plane-and-hot-plug-architecture.md)), with zero direct or transitive compile-time coupling to `apps/server` (`oms`), `apps/cli` (`om`), or `crates/kernel`:

- Unified `stdio` child-process and Streamable HTTP (single-track, no deprecated `HTTP+SSE`) transports powered by `rmcp 3.12` and `process-wrap 11` under `unsafe_code = "forbid"`.
- Full headless OAuth 2.1 support (reactive `401/403` discovery, Pre-registered -> CIMD -> DCR client registration, PKCE `S256` + CSRF `state` + RFC 9207 `iss` verification, single-flight refresh rotation, `invalid_grant` purge, and `om mcp auth` loopback / `--manual` CLI relay via `om-mcp`).
- Zero-restart runtime hot-install/reload/remove supervised by `oms` `ExtensionHost`, backed by isolated `StateStore` (`ext:mcp:server:*`) definitions and `oms`'s host `0600` AEAD-encrypted `FsSecretStore` (`<data-dir>/secrets/mcp.vault`) via `secret.*` Syscalls — never inheriting host `secrets.env`.

Non-goals: deprecated MCP `2024-11-05` `HTTP+SSE` transport, compile-time inclusion in `oms`/`om`, dual-source `config.toml` MCP lists, or server-initiated `sampling`/`roots`/`elicitation` approval flows.

## Contract

1. **Declarative least-privilege manifest (`extensions/mcp/extension.toml`)**:
   - Declares `id = "mcp"`, `protocol = "om-ext/0-alpha"`, `runtime.command = "bin/oms-ext-mcp"`, `runtime.cli_command = "bin/om-mcp"`, `pass_env = []`.
   - Requests strictly minimal declarative permission sets: `upcalls = ["capability", "skill", "control"]`, `control_provide = ["mcp"]`, `syscalls = ["storage", "secrets"]`.
2. **Zero-`kernel` decoupled `extensions/mcp` (`om-ext-mcp`) crate on `crates/sdk`**:
   - Always-on `contract`: pure `serde` DTOs (`MCP_STATE_PREFIX = "server:"`, transparently scoped by the server to `ext:mcp:server:*`), validation, and batch import parser (`mcpServers` JSON with automatic inline secret separation into `McpSecretUpdate`, plus native JSON/TOML `servers`).
   - `feature = "client"` (`om-mcp` binary on `sdk[ext-cli]` + `host[tui]`): `McpControlClient` extension trait on `sdk::OMachineClient` plus standalone `om-mcp` CLI (`list | inspect | add [--no-skills] [--allow-skill] [--deny-skill] | import | remove | enable | disable | reconnect | auth | logout | pin-accept`) automatically dispatched by `om mcp ...` with resolved `OMACHINE_*` environment injection.
   - `feature = "host"` (`oms-ext-mcp` binary on `sdk[ext-daemon]` + `host[process]`): `GatewayMcpHostPort` (backed by `OMachineClient` domain APIs with cursor-paginated `state().scan_all`, `blobs().{head,upload}`, and `ExtensionSender::{sync_capabilities,sync_skills}`, implementing the narrow 3-method `SecretVaultStore` trait for `McpSecretVault`, zero test doubles in `src/`), `McpManager` implementing `sdk::ExtensionHandler` (`Capability` + `Skill` + `Control` `"mcp.*"` Upcalls), `McpSecretVault` + `McpHostCredentialStore` (host `SecretStore` keys `"server:<name>"` and `"oauth:<name>"`, single-flight refresh mutex, `invalid_grant` purge), `PendingAuthRegistry`, `McpClientHandler` (default-deny `sampling`/`roots`/`elicitation`, forwarding `notifications/{tools,resources}/list_changed`), `McpToolRuntime` (`notifications/progress` -> `CapabilityProgress`, `CancelToken` -> `notifications/cancelled`, `Image`/`Audio`/`EmbeddedResource(Blob)` -> `POST /v1/blobs` `Part::Blob`), `skills.rs` SEP-2640 (`io.modelcontextprotocol/skills`) discovery & proof-of-possession materializer (`skills/list` + bounded 8-way `resources/read`, SHA-256 & byte-length verification, host-side `SKILL.md` YAML frontmatter consistency check against spoofing, per-server verified cache avoiding CAS exfiltration, skipping `SkillResources::Dynamic` with explicit `om mcp inspect` diagnostics, `executable: false`), cross-provider JSON Schema normalizer, unified TOFU SHA-256 anti-rug-pull manifest pinning (`warn`/`strict`/`off` covering both tools and SEP-2640 skills prior to any `resources/read`), hardened `stdio` (`env_clear()` + safe allowlist + `PYTHONUNBUFFERED=1` + process-group cleanup + shared `host::process::spawn_bounded_pipe_drain` & `compute_jittered_backoff`), `MountedGroupRegistry` (`CapabilitiesSync`, namespaced as `ext_mcp_<server>__<tool>`), and `MountedSkillRegistry` (`SkillsSync`, clean `agentskills.io` names with deterministic cross-server deduplication and reconnect self-healing).
3. **Minimal host & CLI decoupling (`apps/server`, `apps/cli`)**:
   - `apps/server` (`oms`) has zero `mcp`/`rmcp` dependency; `ExtensionHost` supervises installed extensions under `0700 <data-dir>/extensions/<id>/`, verifies `expected_manifest_sha256` and rejects cross-extension `control_provide` and `signal_emit` conflicts at install time, mints per-run 256-bit in-memory least-privilege tokens (`Zeroizing<String>`) revoked immediately on exit, strips sensitive credentials & dynamic linker vars at capture time in `ExtensionHostEnv`, persists extension secrets inside AEAD-encrypted `0600 <data-dir>/secrets/<id>.vault` (`FsSecretStore`), and deterministically wipes bundle + `ext:<id>:*` state/slots + secrets on `ext.remove` even when a secret file is corrupt.
   - `apps/cli` (`om`) has zero `kernel`/`mcp`/`rmcp`/`sqlite`/`axum` dependency; provides `om ext { list | inspect | install | remove | enable | disable | reload | call }` (declarative permission audit + `[y/N]` confirmation unless `--yes` bound to `expected_manifest_sha256`, installing companion `om-<id>` into `<cli-dir>/extensions/`) and `om <name>` external subcommand dispatch.

## Plan

1. Replace `/v1/capability` in-place with unified `ExtensionPlane` (`/v1/extension`), 3 symmetric remote bridges, `Signal` streaming, 5-Syscall client wrappers, and `ExtensionClient` SDK (`crates/proto`, `crates/kernel`, `crates/gateway`).
2. Add `ExtensionManifest` (`proto`), hardened `.tar.gz` bundle helpers (`host`), `0600` `FsSecretStore` (`storage`), `oms` `ExtensionHost` (`apps/server`), and `om ext` / `om-<name>` external dispatch (`apps/cli`).
3. Refactor `extensions/mcp` onto `GatewayMcpHostPort` + `ExtensionHandler` with `oms-ext-mcp` and `om-mcp` binaries, and completely remove `mcp` dependencies and legacy code from `apps/server` and `apps/cli`.
4. Verify full feature matrices, dependency tree purity, live hot-plug E2E workflow, and repository governance gates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p om-ext-mcp --no-default-features --features client --all-targets -- -D warnings`
- `cargo clippy -p om-ext-mcp --no-default-features --features host --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p o-machine-server --edges normal | grep -E "mcp|rmcp"` (empty)
- `cargo tree -p o-machine-cli --edges normal | grep -E "kernel|mcp|rmcp|sqlite|axum"` (empty)
- `cargo tree -p om-ext-mcp --edges normal | grep "kernel"` (empty)
- `cargo tree -p gateway --no-default-features --features client --edges normal | grep "kernel"` (empty)
- `node scripts/run-gates.mjs`
- `cargo build --bin oms --bin om --bin oms-ext-mcp --bin om-mcp` + live 12-step hot-plug E2E verification

## Evidence

- Extension manifest, host archive/process helpers, unified `crates/sdk`, and encrypted `0600` `FsSecretStore`: [crates/proto/src/extension/mod.rs](../../crates/proto/src/extension/mod.rs), [crates/host/src/extension.rs](../../crates/host/src/extension.rs), [crates/host/src/process.rs](../../crates/host/src/process.rs), [crates/sdk/src/lib.rs](../../crates/sdk/src/lib.rs), [crates/sdk/src/ext/mod.rs](../../crates/sdk/src/ext/mod.rs), [crates/sdk/src/ext/signal.rs](../../crates/sdk/src/ext/signal.rs), [crates/sdk/src/daemon.rs](../../crates/sdk/src/daemon.rs), [crates/sdk/src/cli.rs](../../crates/sdk/src/cli.rs), [crates/storage/src/fs/secret.rs](../../crates/storage/src/fs/secret.rs)
- Unified Extension Plane (`WS /v1/extension`) and `ext.*` client API: [crates/kernel/src/gateway/extension/mod.rs](../../crates/kernel/src/gateway/extension/mod.rs), [crates/gateway/src/server/extension.rs](../../crates/gateway/src/server/extension.rs), [crates/gateway/src/client/api/extensions.rs](../../crates/gateway/src/client/api/extensions.rs)
- Host `ExtensionHost` & CLI `om ext` / `om-<name>` dispatch: [apps/server/src/extensions/mod.rs](../../apps/server/src/extensions/mod.rs), [apps/server/src/extensions/registry.rs](../../apps/server/src/extensions/registry.rs), [apps/server/src/extensions/supervisor.rs](../../apps/server/src/extensions/supervisor.rs), [apps/server/tests/integration/extension_host.rs](../../apps/server/tests/integration/extension_host.rs), [apps/cli/src/cli/ext.rs](../../apps/cli/src/cli/ext.rs), [apps/cli/src/cli/external.rs](../../apps/cli/src/cli/external.rs), [apps/cli/tests/integration/ext_cli.rs](../../apps/cli/tests/integration/ext_cli.rs)
- Standalone hot-pluggable `extensions/mcp` (`om-ext-mcp`: `oms-ext-mcp` + `om-mcp`) & modular E2E suites: [extensions/mcp/extension.toml](../../extensions/mcp/extension.toml), [extensions/mcp/Cargo.toml](../../extensions/mcp/Cargo.toml), [extensions/mcp/src/lib.rs](../../extensions/mcp/src/lib.rs), [extensions/mcp/src/env.rs](../../extensions/mcp/src/env.rs), [extensions/mcp/src/host_port.rs](../../extensions/mcp/src/host_port.rs), [extensions/mcp/src/contract.rs](../../extensions/mcp/src/contract.rs), [extensions/mcp/src/client.rs](../../extensions/mcp/src/client.rs), [extensions/mcp/src/cli/mod.rs](../../extensions/mcp/src/cli/mod.rs), [extensions/mcp/src/bin/oms_ext_mcp.rs](../../extensions/mcp/src/bin/oms_ext_mcp.rs), [extensions/mcp/src/bin/om_mcp.rs](../../extensions/mcp/src/bin/om_mcp.rs), [extensions/mcp/src/vault.rs](../../extensions/mcp/src/vault.rs), [extensions/mcp/src/oauth.rs](../../extensions/mcp/src/oauth.rs), [extensions/mcp/src/bridge.rs](../../extensions/mcp/src/bridge.rs), [extensions/mcp/src/skills.rs](../../extensions/mcp/src/skills.rs), [extensions/mcp/src/supervisor.rs](../../extensions/mcp/src/supervisor.rs), [extensions/mcp/src/manager.rs](../../extensions/mcp/src/manager.rs), [extensions/mcp/tests/unit/main.rs](../../extensions/mcp/tests/unit/main.rs), [extensions/mcp/tests/integration/main.rs](../../extensions/mcp/tests/integration/main.rs), [extensions/mcp/tests/stdio_e2e.rs](../../extensions/mcp/tests/stdio_e2e.rs)
- Hygiene gate extension: [scripts/verify-rust-hygiene.mjs](../../scripts/verify-rust-hygiene.mjs)
