# First-Party Hot-Pluggable Workspace Execution Extension (`extensions/workspace`)

Artifact-Version: 1
Status: Implemented

## Intent

Provide O-Machine's first-party workspace code-execution and binary asset-bridging extension (`extensions/workspace`, package `om-ext-workspace`) over the unified ADR 0008 `ExtensionPlane` (`/v1/extension`) and `crates/sdk`, optimized primarily for **unprivileged Cloud Linux Sidecar containers** while establishing clean, honest multi-platform module boundaries (`platform/unix/{mod,linux,macos}.rs`, `platform/windows/mod.rs`).

Non-goals for this milestone:
- Embedding shell execution directly inside `oms` (`apps/server`) — `oms` remains a pure microkernel.
- Hand-rolling `unsafe` Windows Restricted Token / NTFS ACL sandboxes or complex macOS Seatbelt SBPL compilers (both platforms keep clean trait/module seams with honest `SandboxReport` visibility).
- Imposing arbitrary low ceilings on process concurrency, lifetimes, `yield_ms`, `wait_ms`, or client-side blob sizes (`0` / `None` defaults to unlimited, aligned with `eee84f9`).

## Contract

1. **Minimal 4-tool Capability surface (`CapabilityExposure::Bot`, default group `"ws"`)**:
   - `exec(cmd, cwd?, yield_ms?, background?, interactive?)`: Executes a command confined to the mounted workdir under unforgeable `owner: Actor` (`ctx.actor()`). Exits return immediately (`state: ProcessState::Exited`, never waiting out `yield_ms`); commands still running past `yield_ms` (default `20_000` ms) or launched with `background: true` transition seamlessly into the managed `ProcessManager` returning `{ state: "running", proc_id, elapsed_ms, silent_for_ms, output, spool_path }`. Default `stdin` is `Stdio::null()` unless `interactive: true` or `background: true`. Sync waits emit periodic `CapabilityProgress` heartbeats and kill the entire process group on `CapabilityCancel`.
   - `proc(id?, input?, eof?, wait_ms?, kill?)`: Unified process inspector/controller. Omitting `id` lists active and recently exited processes (each carrying `owner: Actor`); supplying `id` returns incremental output past an internal per-process read cursor (`wait_ms` returns immediately when unread output is buffered, otherwise waits cleanly for new output or exit), writes `input` (plus optional `eof`), or gracefully terminates the entire process tree (`SIGTERM` → grace → `SIGKILL`) when `kill: true`.
   - `pull_blob(blob_id, path, overwrite?)`: Pre-checks metadata via `OMachineClient::blobs().head()`, downloads raw binary bytes via `/v1/blobs` honoring `CancelToken`, and atomically writes inside the mounted workdir via `cap-std`.
   - `push_blob(path, mime?, name?, attach?)`: Opens only regular files inside the mounted workdir via `cap-std` (rejecting `..`, absolute paths, symlink escapes, FIFOs/devices, and Windows reserved names), detects MIME via `infer` + text-extension fallback, uploads via `/v1/blobs` honoring `CancelToken`, and attaches `Part::Blob` for images when `attach != false`.
2. **Control Plane namespace (`workspace.*`), Bot lifecycle reaping & companion CLI (`om-workspace`)**:
   - Exposes `workspace.status`, `workspace.procs` (filterable by `group` and `bot_id`), and `workspace.kill` (by `proc_id`, `bot_id`, or `all`, returning only actively running processes terminated) over `ExtensionHandler::invoke_control`, paired with a thin `om-workspace` binary (`client` feature).
   - Subscribes to `ObserveTopic::Bots` (`--reap-on-bot-close`, default `true`) so background processes survive normal task completion (`BotStatus::Idle`) and are automatically reaped when their owning `Bot` is permanently archived via `close` (`BotStatus::Closed`).
3. **Cloud Linux Sidecar hardening & resilience invariants (`unsafe_code = "forbid"`)**:
   - **Zero `unsafe`**: Process-tree isolation uses `process-wrap 11` (`ProcessGroup::leader()` / `JobObject` / `KillOnDrop`). Linux child hardening uses a hidden self-reexec subcommand (`oms-ext-workspace _exec-child`) applying safe `/proc/self/oom_score_adj = +1000`, safe `landlock 0.4` filesystem confinement (distinguishing directory `AccessFs::from_all`/`from_read` from non-directory file `AccessFs::from_file` so `/dev/null` never triggers `EINVAL`, with `CompatLevel::HardRequirement` startup probing against `ABI::V1`), and safe `CommandExt::exec`. Never applies `RLIMIT_AS`.
   - **O(1) RAM, stream isolation & pipe-deadlock safety**: `OutputSpool` caps per-process memory via bounded Head/Tail/incremental buffers, pairs each pipe reader with a lock-free stream-local `CrFolder` (with `50` ms idle flushing so newline-free interactive prompts like `>>> ` surface promptly while `\r` progress bars collapse), strips ANSI via `strip-ansi-escapes`, spills full logs to a private temp spool directory (never polluting `workdir`), and keeps draining pipes after spool caps. On main child exit, pipe readers drain only within `pipe_drain_grace_ms` (`100` ms default) so grandchildren inheriting stdout/stderr FDs never hang `exec`.
   - **Sanitized child env & generous defaults**: Clears ambient env before rebuilding from `SAFE_CHILD_BASELINE_ENV_KEYS` + operator `pass_env` (stripping `OMACHINE_*` and `is_forbidden_pass_env_key`) plus non-interactive defaults (`CI=true`, `GIT_TERMINAL_PROMPT=0`, `PAGER=cat`, `PIP_NO_INPUT=1`, `DEBIAN_FRONTEND=noninteractive`, `TERM=dumb`). `WorkspaceLimits` defaults `max_concurrent_procs = 0`, `max_yield_ms = 0`, `max_wait_ms = 0`, `max_blob_transfer_bytes = 0`, and `max_proc_lifetime_secs = None`.
   - **Multi-mount & dual launch**: One `oms-ext-workspace` process mounts 1 or N named workdirs (`--mount <group>=<dir>` or `--workdir <dir>`) and supports both standalone Cloud Sidecar flags/`OMACHINE_WORKSPACE_*` env and `oms ExtensionHost` (`OMACHINE_EXT_*`, `extension.toml`). Transient disconnects preserve background processes across automatic reconnect.
4. **Layering & hygiene**: `om-ext-workspace` depends strictly on `sdk`/`host`/`proto` with zero direct `gateway` or `kernel` production dependencies, `[lib] test = false`, `src/env.rs` owning all `std::env` access with `pub const ENV_SPECS`, and zero inline tests in `src/`.

## Plan

1. Record Spec 0010 and ADR 0009 in the isolated worktree branch from latest `main`.
2. Add `cap-std`, `landlock`, `strip-ansi-escapes`, and `infer` to root `Cargo.toml` and build `extensions/workspace` foundational modules (`contract`, `env`, `path`, `spool`, `platform/{mod,unix/{mod,linux,macos},windows}`) with comprehensive unit tests.
3. Build `proc_manager`, `blob_bridge`, `handler`, `client`, `cli`, `oms-ext-workspace`, `om-workspace`, and `extension.toml` with full real-subprocess + real loopback `GatewayServer` integration suites.
4. Add Cloud Linux Sidecar reference templates under `deploy/workspace-sidecar/`, synchronize repository docs, run full verification gates, and mark Spec 0010 Implemented with durable evidence links.

## Verification

- `node scripts/run-gates.mjs`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p om-ext-workspace --no-default-features --features host --all-targets -- -D warnings`
- `cargo clippy -p om-ext-workspace --no-default-features --features client --all-targets -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p om-ext-workspace --edges normal | grep -E "kernel|axum"` (empty)
- `cargo tree -p o-machine-server --edges normal | grep "workspace"` (empty)

## Evidence

- Extension manifest, crate configuration, contracts, and env registry: [extensions/workspace/extension.toml](../../extensions/workspace/extension.toml), [extensions/workspace/Cargo.toml](../../extensions/workspace/Cargo.toml), [extensions/workspace/src/lib.rs](../../extensions/workspace/src/lib.rs), [extensions/workspace/src/contract.rs](../../extensions/workspace/src/contract.rs), [extensions/workspace/src/env.rs](../../extensions/workspace/src/env.rs)
- Capability-based path confinement (`cap-std`), bounded `OutputSpool`, and multi-platform launcher (`process-wrap` + zero-`unsafe` Linux Landlock/`oom_score_adj` `_exec-child` + macOS/Windows seams): [extensions/workspace/src/path.rs](../../extensions/workspace/src/path.rs), [extensions/workspace/src/spool.rs](../../extensions/workspace/src/spool.rs), [extensions/workspace/src/platform/mod.rs](../../extensions/workspace/src/platform/mod.rs), [extensions/workspace/src/platform/unix/mod.rs](../../extensions/workspace/src/platform/unix/mod.rs), [extensions/workspace/src/platform/unix/linux.rs](../../extensions/workspace/src/platform/unix/linux.rs), [extensions/workspace/src/platform/unix/macos.rs](../../extensions/workspace/src/platform/unix/macos.rs), [extensions/workspace/src/platform/windows/mod.rs](../../extensions/workspace/src/platform/windows/mod.rs)
- `ProcessManager`, `BlobBridge` (`infer` MIME detection + atomic `/v1/blobs` transfer), `ExtensionHandler`, `workspace.*` client, and binaries (`oms-ext-workspace` + `om-workspace`): [extensions/workspace/src/proc_manager.rs](../../extensions/workspace/src/proc_manager.rs), [extensions/workspace/src/blob_bridge.rs](../../extensions/workspace/src/blob_bridge.rs), [extensions/workspace/src/handler.rs](../../extensions/workspace/src/handler.rs), [extensions/workspace/src/client.rs](../../extensions/workspace/src/client.rs), [extensions/workspace/src/cli/mod.rs](../../extensions/workspace/src/cli/mod.rs), [extensions/workspace/src/bin/oms_ext_workspace.rs](../../extensions/workspace/src/bin/oms_ext_workspace.rs), [extensions/workspace/src/bin/om_workspace.rs](../../extensions/workspace/src/bin/om_workspace.rs)
- Unit and real-subprocess / loopback `GatewayServer` integration suites: [extensions/workspace/tests/unit/main.rs](../../extensions/workspace/tests/unit/main.rs), [extensions/workspace/tests/integration/main.rs](../../extensions/workspace/tests/integration/main.rs)
- Cloud Linux Sidecar reference templates: [deploy/workspace-sidecar/Dockerfile](../../deploy/workspace-sidecar/Dockerfile), [deploy/workspace-sidecar/docker-compose.example.yml](../../deploy/workspace-sidecar/docker-compose.example.yml), [deploy/workspace-sidecar/README.md](../../deploy/workspace-sidecar/README.md)
