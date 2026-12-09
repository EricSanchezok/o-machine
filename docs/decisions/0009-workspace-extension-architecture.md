# 0009 — Standalone `extensions/workspace` Execution Extension, Cloud Linux Sidecar First, and Non-Blocking Limits

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine's pure microkernel (`oms`) deliberately owns sensitive identity keys (`identity/`), provider secrets (`secrets.env`), SQLite event/bot state (`data/`), and extension credentials (`secrets/`). Executing arbitrary agent-generated shell commands or scripts directly inside the `oms` process or container image creates acute blast-radius, OOM, image-bloat, and nested-container failures (notably, `bwrap` and `systemd-run --user` fail inside default unprivileged Docker containers).

At the same time, agent workflows need two tightly coupled workspace capabilities anchored to the same working directory: (1) reliable shell/code execution with clean foreground-to-background handoff (`exec` / `proc`), and (2) binary asset transfer between `oms`'s `BlobStore` and local workspace files (`pull_blob` / `push_blob`). Meanwhile, OS-native desktop sandboxes—especially Windows Restricted Tokens + NTFS ACL mutation—carry thousands of lines of fragile `unsafe` FFI code that violate `unsafe_code = "forbid"` and break common developer toolchains.

## Decision Drivers

- **Single-track `ExtensionPlane` architecture**: Keep `oms` completely free of direct user-code execution; run workspace execution strictly as an out-of-process `ExtensionPlane` extension (`extensions/workspace`, package `om-ext-workspace`) built exclusively on `crates/sdk`.
- **Minimal, Bitter-Lesson tool surface**: Avoid IDE-style tool sprawl (`list_files`, `grep`, separate `proc_*` tools) in favor of 4 orthogonal tools (`exec`, `proc`, `pull_blob`, `push_blob`) paired with kernel built-in `read_blob`.
- **Cloud Linux Sidecar production quality without Docker nesting hacks**: Compose outer container cgroups v2 isolation with inner 100% safe Rust defenses (`process-wrap 11`, `cap-std 4`, `landlock 0.4`, self-reexec `oom_score_adj=+1000`, `strip-ansi-escapes 0.2`, `infer 0.22`) that work inside default unprivileged Docker containers.
- **Honest multi-platform seams without premature heroics**: Lay out `platform/unix/{mod,linux,macos}.rs` and `platform/windows/mod.rs` cleanly, but defer macOS Seatbelt policy compilers and avoid `unsafe` Windows ACL sandboxes, reporting effective isolation transparently via `SandboxReport`.
- **Zero artificial stumbling blocks**: Follow commit `eee84f9`'s principle—default concurrency, lifetime, `yield_ms`, `wait_ms`, and client-side blob limits to unlimited (`0` / `None`), keeping only bounded-memory/WS-frame OOM guards.

## Considered Options

1. **Standalone `extensions/workspace` (`om-ext-workspace`) over `ExtensionPlane` (`crates/sdk`), 4-tool surface (`exec`, `proc`, `pull_blob`, `push_blob`), Cloud Linux Sidecar optimized via `process-wrap` + `cap-std` + `landlock` + self-reexec `oom_score_adj`, honest macOS/Windows platform seams, and `0`/`None` default ceilings** (Chosen)
2. **In-process workspace executor compiled into `oms` (`apps/server`) using `bwrap` + `systemd-run`**
3. **Docker-in-Docker / `bollard` container backend inside `oms` mounting `/var/run/docker.sock`**
4. **Full 10-tool IDE file+shell catalog (`read_file`, `write_file`, `edit_file`, `grep`, `list_files`, `exec`, `proc_*`) plus custom `unsafe` Win32 ACL / macOS SBPL sandboxes**

## Decision Outcome

Chosen option: **Option 1** — implement `extensions/workspace` (`om-ext-workspace`: `oms-ext-workspace` + `om-workspace` + `extension.toml`) exclusively on top of `crates/sdk`, exposing 4 orthogonal tools (`exec`, `proc`, `pull_blob`, `push_blob`) per mounted workspace plus `workspace.{status,procs,kill}` Control Plane RPCs. Optimize Cloud Linux Sidecars first using mature safe Rust crates (`process-wrap 11`, `cap-std 4`, `landlock 0.4`, `strip-ansi-escapes 0.2`, `infer 0.22`) and a zero-`unsafe` self-reexec helper (`_exec-child`), while keeping clean, honest `platform/` seams for macOS and Windows and defaulting operational quotas to unlimited (`0` / `None`).

### Evolution note (Spec 0010 — multi-workspace & dynamic hot-mount)

Building directly on Option 1 and [ADR 0021](0021-core-primitives-labels-ext-directory-and-reasoning.md) / [ADR 0023](0023-agent-native-tool-surface-and-output-projections.md), `extensions/workspace` evolved from static per-mount groups (`--mount <group>=<dir>`) to a single fixed `"ws"` `CapabilityGroup` per node routed via `Bot.labels` (`workspace.node` + `workspace.id`), multi-directory `WorkspaceDirs` (`root` + `extra_dirs` enforced symmetrically by `cap-std` and Linux Landlock), a single node-wide `ProcessManager` with strict caller-owner `proc` isolation, a `BeforeInfer` `<workspace_context>` hook, cloud-authoritative `StateStore` persistence, `13` `<id>.*` Control Plane RPCs (adding `workspace.{list,upsert,remove}`), and `4` `SignalSpec`s (adding `<ns>.workspaces.changed`). All core drivers of Option 1 (out-of-process `ExtensionPlane`, minimal tool surface, zero `unsafe`, Cloud Linux Sidecar hardening, and unlimited operational defaults) remain unchanged.

### Evolution note (macOS native Seatbelt confinement via `/usr/bin/sandbox-exec` `-D`)

Filling the reserved `platform/unix/macos.rs` seam with zero `unsafe` code, zero new crates (avoiding third-party `serde_json/preserve_order` feature unification across the workspace), and zero changes to Linux Landlock behavior, macOS hosts now enforce `SandboxLevel::MacosSeatbelt` (`SandboxReport.seatbelt_active`) via Apple's hardcoded `/usr/bin/sandbox-exec -p <policy> -D<KEY>=<VALUE>` launcher. Following the production-proven OpenAI Codex and Anthropic Claude Code macOS boundary model: dynamic host paths are bound exclusively via `-D` `(param "...")` arguments (eliminating SBPL injection by construction), `/usr/bin/sandbox-exec` performs an in-place `execve` preserving PID and `ProcessGroup::leader()` without requiring `self_exe` (enabling embedded desktop apps out of the box), writes are strictly allowlisted (`workspace_root`, `extra_dirs`, isolated `$HOME`, per-command `$TMPDIR`, `/tmp`, per-user Darwin temp/cache directories, and `/dev` character devices), system/toolchain reads and exec stay open for zero developer false positives, and red-line host credentials, macOS Keychains (files + all 5 legacy/modern Mach IPC daemons), browser/private stores, and exact O-Machine daemon secret subpaths are denied at the kernel layer with Shadow-Guard protection, ancestor `file-write-unlink` move guards, and a cached `OnceLock` nested-sandbox startup probe.

### Positive Consequences

- **Physical blast-radius isolation**: Running `oms-ext-workspace` inside one or more unprivileged Docker Sidecar containers keeps `oms` minimal, prevents secret/DB exposure, isolates OOMs per container, and supports heterogeneous environments (e.g., offline Python, Playwright, GPU) on one `oms` with zero code changes.
- **Zero `unsafe` & zero container-nesting traps**: `cap-std`, `process-wrap`, `landlock`, and safe `CommandExt::exec` comply strictly with `unsafe_code = "forbid"` and run inside default unprivileged Docker containers without `--privileged`, `docker.sock`, `bwrap`, or `systemd`.
- **Clean multi-app reuse**: Because `om-ext-workspace` is a standard `crates/sdk` library + binary, future desktop apps (e.g., workbench) or standalone host daemons can embed or connect it over the exact same `ExtensionPlane` contract.
- **No premature quota friction**: Generous/unlimited defaults (`max_concurrent_procs = 0`, `max_proc_lifetime_secs = None`, `max_yield_ms = 0`) never block legitimate long builds, parallel test suites, or large artifact transfers.

### Negative Consequences

- Single-host operators deploying without Docker run a second process (`oms-ext-workspace`, or install the bundle into `oms ExtensionHost`) rather than getting embedded execution inside bare `oms`.
- macOS and Windows hosts start with process-group / JobObject isolation plus `cap-std` blob-path confinement (`SandboxLevel::ProcessGroupOnly` / `JobObjectOnly`) rather than OS-native kernel filesystem sandboxes until dedicated safe crates or container/WSL2 workflows are layered on.

## Pros and Cons of the Options

### Option 1: Standalone `extensions/workspace` (`om-ext-workspace`), 4 Tools, Cloud Linux Sidecar First

- Good, because it aligns 1:1 with [0008](0008-extension-plane-and-hot-plug-architecture.md), reuses `crates/sdk`, eliminates DinD/`docker.sock`/`bwrap` Docker failures, and keeps tool schemas minimal and token-efficient.
- Bad, because OS-level kernel filesystem sandboxing on macOS/Windows is deferred behind explicit `platform/` seams rather than shipped on day one.

### Option 2: In-Process `oms` Executor with `bwrap` + `systemd-run`

- Good, because a single bare-metal `oms` binary needs no second process.
- Bad, because `bwrap` fails under Docker's default seccomp/AppArmor/masked `/proc`, `systemd-run --user` does not exist inside standard containers, and coupling shell execution into `oms` bloats the server image and widens secret/OOM blast radius.

### Option 3: `bollard` / Docker-in-Docker Backend inside `oms`

- Good, because Docker provides strong cgroup/image isolation on bare-metal hosts.
- Bad, because running `oms` itself inside Docker makes DinD require `--privileged` and makes mounting `/var/run/docker.sock` host-root-equivalent with brittle host-vs-container path mapping.

### Option 4: Full 10-Tool IDE Catalog + Custom `unsafe` Win32 ACL / SBPL Sandboxes

- Good, because structured file tools aid IDE diff UIs and local per-tool approval popups.
- Bad, because O-Machine is headless, redundant file/search schemas waste tokens compared to shell + `read_blob`, and hand-rolling `unsafe` Win32 Restricted Token / NTFS ACL code violates `unsafe_code = "forbid"` and introduces high maintenance risk.

## Links

- Spec: [0010 — First-Party Hot-Pluggable Workspace Execution Extension](../specs/0010-workspace-extension.md)
- Related ADR: [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md)
- `cap-std` (Bytecode Alliance capability-based filesystem): https://github.com/bytecodealliance/cap-std
- `landlock` (Official Linux Landlock Rust crate): https://github.com/landlock-lsm/rust-landlock
- `openai/codex` (Apache-2.0, source attribution for `/usr/bin/sandbox-exec` `-D` parameterization, ancestor `file-write-unlink` move guards, and `kern.grade_cputype` JVM sysctl in `platform/mod.rs` & `platform/unix/macos.rs`): https://github.com/openai/codex
- `always-further/nono` (Apache-2.0, source attribution for all 5 legacy/modern macOS Keychain Mach IPC daemon denies, `ipc-posix-sem*`, signal/process-info isolation, and red-line credential paths in `platform/mod.rs` & `platform/unix/macos.rs`): https://github.com/always-further/nono
- `process-wrap` (Cross-platform process groups and Job Objects): https://github.com/watchexec/process-wrap
- Linux Landlock LSM documentation: https://docs.kernel.org/userspace-api/landlock.html
