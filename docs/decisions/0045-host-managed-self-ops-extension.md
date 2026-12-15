# 0045 — Host-Managed Self-Administration Extension (`extensions/ops`)

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine provides comprehensive remote administration over its Control Plane via `om` and companion `om-<ext>` CLIs, along with structured operational skills (`skills/omachine-{shared,ops}`). However, once a user installs and pairs `oms`, O-Machine's own agents still had no built-in way to self-configure — users who do not want to operate a terminal CLI manually could not ask their assistant in chat to install `memory` / `mcp` / `todo`, register an LLM provider or update the 4-slot model routing, add an MCP server, or run `host.doctor` diagnostics.

Solving this cleanly touches several strict boundaries simultaneously:
- The microkernel (`crates/proto`, `crates/kernel`, `crates/sdk`) must stay free of operational CLI wrappers or approval-workflow bloat.
- Coding workspaces (`extensions/workspace`) execute arbitrary user/agent code and must never hold privileged `oms` administration tokens.
- External coding-agent skills in `skills/omachine-{ops,shared}` already serve as the single source of truth for `om` operations (see [0041](0041-external-agent-skills-and-cli-self-update.md)); duplicating operational prompts would cause immediate drift.
- Self-administration must work out of the box on a fresh `oms` boot without manual token issuance, while never granting the agent authority to mint or revoke the human owner's `PlaneAccess::FULL` tokens or read/write arbitrary host files.

## Decision Drivers

- **Zero microkernel or CLI bloat**: Reuse the existing `WS /v1/extension` Extension Plane, `TokenPolicy::control_only`, `SkillRegistry` conditional `InterfaceRequirement`s, and `om` stateless env-var execution (`OMACHINE_ENDPOINT` + `OMACHINE_TOKEN`) with zero production changes to `crates/proto`, `crates/kernel`, `crates/sdk`, or `apps/cli`.
- **Shortest clean execution chain**: Avoid bespoke in-kernel approval/proposal state machines or duplicated per-RPC tool wrappers when `om` + `om-<ext>` already cover every Control Plane domain with `--json` output and live `--help` discovery.
- **Strict blast-radius & credential boundaries**: Keep administrative credentials out of `extensions/workspace`, enforce fail-closed host-filesystem I/O blocking in `ext_ops_control__om`, keep Foreground cleanly separated (`AgentExposure::Bot`), and bind administration strictly to ephemeral in-memory `PlaneAccess::CONTROL_ONLY` tokens.
- **Zero-ceremony first boot without breaking pairing**: Enable `[self_ops]` by default (`enabled = true`), co-locate `oms`, `om`, and `oms-ext-ops` in core bundles and `o-machine-server` containers, and mint ephemeral tokens strictly after `AutoIfNoTokens` startup pairing evaluation.

## Considered Options

1. **First-party host-managed extension `extensions/ops/` (`oms-ext-ops`) supervised by `apps/server` `[self_ops]`** — ship `oms-ext-ops` as a normal Extension Plane daemon co-located with `oms` and `om`, exposing a single Bot-only `ext_ops_control__om` tool (`ops@1.0`) and compile-time embedded `omachine-ops` / `omachine-shared` remote skills; `apps/server` supervises it with ephemeral in-memory dual tokens (`ext:ops` + `ops:self` `CONTROL_ONLY`) and fails closed on host-file I/O.
2. **Inject `om` and a `CONTROL_ONLY` token into `extensions/workspace`** — mount the admin CLI and credentials inside general coding workspaces whenever a workspace is attached.
3. **Add a hidden `om _serve-ops` daemon subcommand inside `apps/cli`** — embed the Extension Plane server directly inside the `om` binary instead of creating `extensions/ops/`.
4. **Build bespoke kernel tools and an in-kernel proposal/approval workflow** — expose dedicated `oracle_*`, `ext_*`, and `mcp_*` microkernel built-in tools guarded by a multi-turn human-approval state machine inside `crates/kernel`.

## Decision Outcome

Chosen option: **Option 1 — First-party host-managed extension `extensions/ops/` (`oms-ext-ops`) supervised by `apps/server` `[self_ops]`**.

Key shipped architecture and invariants:
- **Standard Extension Plane architecture (`extensions/ops/`)**: `om-ext-ops` (`oms-ext-ops`, `extension.toml` v2 `omachine/ops`, `provides = ["ops@1.0"]`, `upcalls = ["capability", "skill"]`, `syscalls = ["storage"]`) connects over `WS /v1/extension`, mounts one Bot-only capability group `ext_ops_control` with one tool `ext_ops_control__om` (`CapabilityEffect::Immediate`, `InterruptPolicy::Cancel`), and mounts compile-time embedded `omachine-ops` and `omachine-shared` remote skills requiring `ops@1.0` (verified byte-for-byte against `skills/` in unit tests).
- **Host supervision & ephemeral dual-token isolation (`apps/server/src/self_ops.rs`)**: Controlled by `[self_ops]` (`enabled = true` default, optional `ops_bin`/`om_bin`), `OMACHINE_SELF_OPS*` env vars, and `oms serve --self-ops / --no-self-ops`. Sibling auto-discovery inspects only the directory containing the running `oms` executable (degrading with `DoctorStatus::Warn` if absent, never picking up arbitrary `$PATH` binaries). Startup reserves `ExtensionId("ops")`, runs `maybe_mint_startup_pairing` first so first-boot QR pairing is unaffected, and only then spawns `oms-ext-ops` with ephemeral memory tokens (`TokenPolicy::extension(ext:ops)` + `TokenPolicy::control_only(ops:self)`), revoking and zeroizing both on exit, restart, or daemon shutdown.
- **Fail-closed host-filesystem guardrail & clean subprocess execution (`extensions/ops/src/{guard,runner}.rs`)**: Every `ext_ops_control__om` invocation validates `args` fail-closed (blocking interactive/client-only/streaming subcommands, targeting/auth override flags, and host-filesystem read/write commands or `--file`/`--output`/`--attach`/`--*-file` flags; secrets flow solely via `stdin` + `--*-stdin`), launches `om` without a shell inside a `KillOnDrop` process group with cleared environment, injects isolated `OMACHINE_CLI_DIR=<data-dir>/self-ops` plus `<extensions_dir>/<id>/bundle/bin` on `PATH` for first-call companion CLI discovery, scrubs exact control-token substrings, and returns a compact Agent-Native header + `16 KiB` head+tail body.
- **Co-located core distribution**: `deploy/Dockerfile.oms`, `.github/workflows/release.yml` (`o-machine-core` archives and `o-machine-server` images), and `deploy/install.sh --bin oms|all` package `oms`, `om`, and `oms-ext-ops` together, while `ops` stays out of the remote extension registry (`--expected-extensions 8` unchanged).

## Pros and Cons of the Options

### Option 1: First-party host-managed `extensions/ops/` supervised by `apps/server`

- Good, because `crates/proto`, `crates/kernel`, `crates/sdk`, and `apps/cli` production code require zero modifications.
- Good, because `extensions/workspace` remains strictly isolated from administrative tokens, and self-configuration works even when no workspace extension is installed.
- Good, because `om` and every dynamically installed `om-<ext>` companion CLI become immediately usable by authorized Bots while `skills/omachine-{ops,shared}` stays the single source of truth.
- Good, because `oms-ext-ops` also supports standalone sidecar execution (`oms-ext-ops serve --endpoint ... --token-file ... --control-token-file ...`) using the exact same binary.
- Bad, because core server distributions (`o-machine-core`, `o-machine-server` OCI image, `install.sh --bin oms`) now ship three co-located binaries (`oms`, `om`, `oms-ext-ops`) instead of one or two.

### Option 2: Inject `om` and a `CONTROL_ONLY` token into `extensions/workspace`

- Good, because it avoids adding a new extension crate.
- Bad, because it forces `oms` to depend on a coding workspace for basic self-administration and leaks a Control Plane token into an arbitrary code-execution sandbox where untrusted build scripts or agent commands can exfiltrate it.

### Option 3: Embed `om _serve-ops` inside `apps/cli`

- Good, because it avoids shipping a third core binary.
- Bad, because it violates `apps/cli`'s minimal client boundary (pulling `sdk::ext` daemon runtime and extension lifecycle into `om`), feels patchy, and breaks architectural symmetry with every other `extensions/<id>/` package.

### Option 4: Bespoke kernel tools and an in-kernel approval state machine

- Good, because every administrative action could have custom typed tool schemas and built-in confirmation dialogs.
- Bad, because it bloats `crates/kernel` with dozens of domain-specific wrappers that drift every time a Control Plane RPC or extension evolves, and adds heavy multi-turn workflow complexity the operator explicitly does not want for a single-owner personal agent.

## Links

- Implementation specification: [0039 — Host-Managed Self-Administration Extension](../specs/0039-host-managed-self-ops-extension.md)
- Extension Plane architecture: [0008 — Unified ExtensionPlane](0008-extension-plane-and-hot-plug-architecture.md)
- Symmetric extension authorization: [0017 — Symmetric least-privilege extension authorization](0017-symmetric-extension-authorization-and-external-sidecars.md)
- Link-time symbols & Agent-Native surfaces: [0022 — Dynamic capability linking](0022-dynamic-capability-linking-and-surface-driven-prompts.md), [0023 — Agent-Native tool surface](0023-agent-native-tool-surface-and-output-projections.md)
- Extension ecosystem v2 contracts: [0028 — Extension Ecosystem Foundation](0028-extension-ecosystem-foundation.md)
- Algebraic capability effects: [0030 — Concurrent Foreground Trajectory Execution](0030-concurrent-foreground-trajectory-execution.md)
- Conditional skills: [0036 — Match skill prerequisites against mounted operations](0036-conditional-skills.md)
- Single-source operational skills: [0041 — External AI Coding-Agent Skills Distribution](0041-external-agent-skills-and-cli-self-update.md)
