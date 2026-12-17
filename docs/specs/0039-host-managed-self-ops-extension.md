# Host-Managed Self-Administration Extension (`extensions/ops`)

Artifact-Version: 1
Status: Implemented

## Intent

Enable O-Machine to configure and administer itself through normal conversation — installing or configuring extensions, adding or testing LLM providers and 4-slot routes, registering MCP servers, inspecting traces/doctor diagnostics, and managing skills — out of the box after booting `oms`, with zero manual token ceremony, zero changes to `crates/proto`, `crates/kernel`, `crates/sdk`, or `apps/cli` (`om`), and strict isolation from coding workspaces and host filesystems.

## Contract

1. **First-Party Extension `extensions/ops/` (`om-ext-ops` / `oms-ext-ops`)**:
   - Declares `extension.toml` (`schema_version = 2`, `package = "omachine/ops"`, `provides = ["ops@1.0"]`, `upcalls = ["capability", "skill"]`, `syscalls = ["storage"]`) and connects to `oms` over the standard `WS /v1/extension` Extension Plane (`sdk::daemon::run_extension_daemon`).
   - Registers one Bot-only capability group `ext_ops_control` (`group = "control"`, `exposure = AgentExposure::Bot`, `interface = "ops@1.0"`) exposing a single tool `ext_ops_control__om` (`args: string[]`, optional `stdin: string`, optional `timeout_secs: 1..=300` defaulting to `60`, `CapabilityEffect::Immediate`, `InterruptPolicy::Cancel`).
   - Mounts compile-time embedded `omachine-ops` and `omachine-shared` remote skills (byte-for-byte synced from top-level `skills/` and gated by `InterfaceRequirement::new("ops@1.0")` + `read_skill` guidance) via `UpcallKind::Skill` + `SyscallScope::Storage` blob uploads.
   - Foreground never executes `ext_ops_control__om` directly; instead it sees the delegatable `ext_ops_control` group claim and operational skills in static `Zone 0` and delegates administration work to an authorized specialist Bot.
2. **Fail-Closed Subprocess Guardrail & Environment Isolation (`OmRunner` + `guard`)**:
   - Invokes `om` directly via `tokio::process::Command` wrapped in an OS process group (`ProcessGroup::leader()` / `JobObject` + `KillOnDrop`) with zero shell interpolation.
   - Blocks interactive/client-only/streaming commands and flags (`chat`, `ask`, `pair`, `machine`/`machines`, `update`, `agent-skills`, `bot watch`, `signal watch`, `mcp auth`, `embodied events`, `embodied watch`, `-f` / `--follow` including short-flag clusters), targeting/auth override flags (`--endpoint`, `--token`, `--machine`, `-m`, `--cli-dir`, `--allow-insecure-http`), and host-filesystem I/O commands/flags (`blob upload/download`, `skill install`, `mcp import`, `ext lock sync`, local `ext install` paths, non-HTTP(S) `--registry` values including local paths and `file://`, `--file`, `--output`, `--out`, `-o`, `--attach`, `-a` including short-flag clusters, `--*-file`), while permitting verified `--manifest-sha256` and `--signature` value flags on `ext install`. Secrets flow exclusively via `stdin` paired with `--api-key-stdin` / `--secret-stdin` / `--value-stdin`.
   - Clears inherited environment variables (`env_clear()`), passes only curated non-secret proxy/TLS/locale vars plus `OMACHINE_ENDPOINT`, `OMACHINE_TOKEN`, `OMACHINE_CLI_DIR`, `OMACHINE_NO_UPDATE_CHECK=1`, `NO_COLOR=1`, and constructs a deterministic `PATH` containing the `om` binary directory plus every `<extensions_dir>/<id>/bundle/bin` directory so pre-installed `om-<id>` companion CLIs execute on first call.
   - Projects results as a compact header (`exit_code`, `elapsed_ms`, optional `truncated_bytes`) plus raw unescaped `stdout`/`stderr` bounded to `16 KiB` UTF-8 head+tail and scrubbed of exact control-token occurrences.
3. **Host Supervision & Dual-Token Least Privilege (`apps/server` `[self_ops]`)**:
   - Adds `[self_ops]` (`enabled = true`, optional `ops_bin`, optional `om_bin`), `OMACHINE_SELF_OPS*` env overrides, and `oms serve --self-ops / --no-self-ops`.
   - Auto-discovers sibling `oms-ext-ops` and `om` strictly next to the running `oms` executable (never searching `$PATH`); degrades cleanly with `DoctorStatus::Warn` when siblings are absent, fails fast on invalid explicit paths, and reserves `ExtensionId("ops")` against collisions with external or locally installed extensions.
   - Mints two ephemeral in-memory tokens strictly **after** `maybe_mint_startup_pairing` so first-boot `AutoIfNoTokens` pairing is preserved: `TokenPolicy::extension(ext:ops)` (`Capability`, `Skill`, `Storage`) and `TokenPolicy::control_only(ops:self)` (which can administer Control Plane resources while `kernel::gateway::auth` forbids minting or revoking `FULL` human operator tokens). Both tokens are zeroized and revoked on child exit, respawn, and `ServerDaemon::shutdown`.
   - Isolates CLI cache state under `<data-dir>/self-ops/` (`0700`, rejected from workspace overlap) and reports live status in `host.doctor` (`self_ops` check).
4. **Co-Located Packaging & Distribution**:
   - Ships `oms`, `om`, and `oms-ext-ops` together in `deploy/Dockerfile.oms`, `.github/workflows/release.yml` (`o-machine-core` archives and `o-machine-server` OCI containers), and `deploy/install.sh --bin oms|all` without adding `ops` to the remote extension registry.

## Plan

1. Implement `extensions/ops/` (`om-ext-ops` library + `oms-ext-ops` binary + `extension.toml`) and comprehensive unit tests (`guard`, `skills_and_handler`, `runner`).
2. Add `[self_ops]` schema/env/layout/CLI flags, `SelfOpsSupervisor`, runtime wiring, and `host.doctor` integration in `apps/server/`.
3. Add end-to-end integration tests (`extensions/ops/tests/integration/main.rs` and `apps/cli/tests/integration/self_ops_cli.rs`) verifying Bot execution, `AgentExposure::Bot` isolation, `CONTROL_ONLY` enforcement, `AutoIfNoTokens` preservation, graceful sibling-missing degradation, and real `om` binary invocation.
4. Synchronize `deploy/Dockerfile.oms`, `.github/workflows/release.yml`, `deploy/install.sh`, `docs/architecture.md`, and ADR 0045.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`
- `node scripts/release-version.mjs self-check`
- `actionlint .github/workflows/release.yml` and `shellcheck deploy/install.sh`

## Evidence

- Guardrail, skill-parity, and isolated subprocess runner unit tests: [guard.rs](../../extensions/ops/tests/unit/guard.rs), [skills_and_handler.rs](../../extensions/ops/tests/unit/skills_and_handler.rs), [runner.rs](../../extensions/ops/tests/unit/runner.rs)
- Host-managed `oms` + `oms-ext-ops` E2E integration tests (enabled, disabled, missing-sibling degradation, `AgentExposure::Bot`, `CONTROL_ONLY` privilege boundary, reserved `ops` collision guard): [main.rs](../../extensions/ops/tests/integration/main.rs)
- Real `om` binary verification under stateless `PlaneAccess::CONTROL_ONLY`: [self_ops_cli.rs](../../apps/cli/tests/integration/self_ops_cli.rs)
- Server `[self_ops]` config/env/CLI/layout unit tests: [config.rs](../../apps/server/tests/unit/config.rs)
- Architectural decision rationale: [ADR 0045](../decisions/0045-host-managed-self-ops-extension.md)
