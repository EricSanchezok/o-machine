# Cloud Linux Workspace Sidecar Deployment

This directory provides reference deployment templates for running [`extensions/workspace`](../../extensions/workspace/Cargo.toml) (`oms-ext-workspace`) as an unprivileged Cloud Linux Sidecar beside `oms`.

## Why a Sidecar Container?

- **Microkernel isolation**: `oms` retains exclusive access to `identity/`, `secrets.env`, `secrets/`, and SQLite `data/`. User- and agent-executed code never runs inside the `oms` process or container.
- **Zero Docker-nesting hazards**: Unlike `bwrap` or `systemd-run --user` (which break inside default unprivileged containers) or Docker-in-Docker (`--privileged` / `/var/run/docker.sock`), `oms-ext-workspace` runs cleanly with `cap_drop: [ALL]` and `security_opt: [no-new-privileges:true]`.
- **Defense in depth**:
  - **Outer container boundary**: cgroups v2 `mem_limit` and `pids_limit`, non-root UID `10001`, optional `internal: true` Docker network (no outbound Internet egress while keeping `oms` WebSocket + `/v1/blobs` connectivity).
  - **Inner zero-`unsafe` Linux confinement**: On Linux kernels >= 5.13, `oms-ext-workspace` self-reexecs its hidden `_exec-child` entrypoint to raise `/proc/self/oom_score_adj` to `+1000` (so memory spikes kill the runaway child instead of the sidecar daemon) and applies Linux Landlock filesystem rules confining writes to the mounted workdir and `/tmp` while leaving system binaries/libraries read-only.
  - **Blob & env hygiene**: `pull_blob` / `push_blob` enforce capability-based path confinement via `cap-std` (rejecting symlink escapes, `..`, absolute paths, and FIFOs/devices), and child processes receive a sanitized environment with `OMACHINE_*` and dynamic-linker variables stripped.

## Quick Start

### 1. Build the sidecar image

From the repository root:

```sh
docker build -f deploy/workspace-sidecar/Dockerfile -t o-machine/workspace-sidecar:latest .
```

### 2. Provision an extension-only token

Mint a least-privilege Extension Plane pairing ticket for the sidecar's canonical `SourceId` (use `<kind>:<slug>`, such as `node:cloud`, so remote tool names encode cleanly as `node_cloud_ws__exec` without a hash suffix):

```sh
om pair create --planes extension --source node:cloud --label "Cloud Linux Sidecar"
```

Redeem the resulting pairing URI to obtain the bearer token for `node:cloud` and export it as `OM_WS_CLOUD_TOKEN` in your deployment secret manager or shell environment.

> Note: `oms`'s `/v1/blobs` endpoint accepts any authenticated token with at least one enabled plane, so an extension-only token (`planes.extension = true`, `data = false`, `control = false`) can both register tools over `WS /v1/extension` and transfer binary files via `pull_blob` / `push_blob` without Control Plane privileges.

### 3. Start `oms` and the sidecar

Single cloud workspace sidecar:

```sh
docker compose -f deploy/workspace-sidecar/docker-compose.example.yml up -d
```

To also start the air-gapped Python sidecar (`node:cloud-py`, group `py`), export `OM_WS_PY_TOKEN` and enable the `multi` profile:

```sh
docker compose -f deploy/workspace-sidecar/docker-compose.example.yml --profile multi up -d
```

> Multi-sidecar note: `oms` allows only one active owner per Control Plane namespace (`workspace.*`). Pass `--control-namespace=false` on secondary sidecars (as shown in `workspace-py`) so only the primary sidecar registers `workspace.*`.

### 4. Mount multiple directories on one sidecar (optional)

A single `oms-ext-workspace` process can expose multiple isolated workspaces as separate `CapabilityGroup`s via repeatable `--mount <group>=<dir>` flags or `OMACHINE_WORKSPACE_MOUNTS`:

```sh
oms-ext-workspace serve \
  --endpoint http://oms:8741 \
  --token "$OM_WS_CLOUD_TOKEN" \
  --source node:cloud \
  --mount repo_a=/workspaces/repo-a \
  --mount repo_b=/workspaces/repo-b
```

This registers `node_cloud_repo_a__{exec,proc,pull_blob,push_blob}` and `node_cloud_repo_b__{exec,proc,pull_blob,push_blob}` concurrently on one connection.

### 5. Inspect and manage from `om`

Install or run the companion CLI `om-workspace` (discovered automatically by `om workspace ...` when installed via `om ext install` or placed on `PATH`):

```sh
om workspace status
om workspace procs
om workspace procs --bot <bot-id>
om workspace kill <proc-id>
om workspace kill --bot <bot-id>
om workspace kill --all
```

Every spawned process records the unforgeable calling `Actor` (`Foreground` or `Bot { id, name }`). Background processes survive when a `Bot` finishes a turn (`BotStatus::Idle`) and are automatically reaped when a `Bot` is permanently archived via `close` (`BotStatus::Closed`; disable with `--reap-on-bot-close=false`).

## Non-Blocking Defaults

Operational quotas default to unlimited (`0` / `None`) so long builds, parallel test suites, or large artifact transfers are never blocked artificially:

- `--max-concurrent-procs 0` (unlimited)
- `--max-proc-lifetime-secs` unset (unlimited)
- `--default-yield-ms 20000` (commands still running after 20 s transition seamlessly to background `ProcessManager`)
- `--sandbox auto` (`strict` refuses startup if Linux Landlock is unavailable; `none` disables OS filesystem confinement while keeping `ProcessGroup` and `cap-std` blob confinement)
