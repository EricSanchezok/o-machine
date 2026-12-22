# O-Machine Cloud & Self-Hosted Deployment Guide

This directory contains production-ready container images, Docker Compose presets, automatic HTTPS reverse proxy templates, and native OS service definitions for deploying O-Machine Server (`oms`) on any Linux VPS (Alibaba Cloud ECS, AWS EC2, Hetzner, DigitalOcean) or macOS workstation.

## Architecture at a Glance

- **Minimal Core Image (`deploy/Dockerfile.oms`)**: ships `oms` alongside co-located `om`, `oms-ext-ops` (for default-on host-managed self-administration), and lightweight `node` 22 (`npx`) + `uv`/`uvx` runtimes so host-supervised `omachine/mcp` stdio servers work out of the box (`debian:bookworm-slim`, non-root UID `10001`, zero pre-bundled runtime extensions, glibc arena tuning `MALLOC_ARENA_MAX=2` / `MALLOC_MMAP_THRESHOLD_=131072`, `TZ=${TZ:-UTC}`, `stop_grace_period: 25s`, optional `APT_MIRROR`/`RUST_IMAGE`/`DEBIAN_IMAGE` build overrides, and bounded `20m × 3` JSON log rotation). Persistent state lives strictly inside `/var/lib/o-machine` (SQLite WAL + content-addressed blob CAS + `0600` identity keystore + encrypted secret vault).
- **Standalone Push Relay Image (`deploy/Dockerfile.push-relay`)**: minimal non-root (`10001:10001`) OCI image shipping `roamie-push-relay` for official or self-hosted Roamie mobile push notification deployments (`ghcr.io/ericsanchezok/o-machine-push-relay:latest`).
- **Isolated Workspace Sidecar (`deploy/Dockerfile.workspace`)**: ships `oms-ext-workspace` in its own unprivileged container (`cap_drop: [ALL]`, `no-new-privileges: true`) sharing a single file-mounted least-privilege secret (`/run/secrets/workspace_token`) with `oms`. Published in two tags: default `:latest` (standard dev & personal-agent environment with `git`, `rg`, `fd`, `jq`, `sqlite3`, `tmux`, `procps`, `python3` + `uv`/`uvx`, `node` 22 + `npm`/`npx`) and `:slim` (minimal shell + search base). Includes zero-config startup mirror detection (`OMACHINE_WORKSPACE_MIRROR=auto`) that automatically switches `uv`/`pip`/`npm`/`go`/`rustup`/`hf` to Mainland China mirrors when global registries are blocked or severely degraded.
- **Isolated Browser Sidecar (`deploy/Dockerfile.browser`)**: ships `oms-ext-browser` alongside SHA-256-verified pinned `PinchTab` (`v0.15.2`), Debian `chromium`, and `fonts-noto-cjk` in its own unprivileged container (`UID 10001`, `init: true`, `shm_size: "1gb"`, `cap_drop: [ALL]`, `no-new-privileges: true`). Connects with manifest-scoped `TokenPolicy::extension(ExtensionPermissions)` (`ext:browser`, `/run/secrets/browser_token`, `extensions/browser/extension.toml`) and derives its AEAD credential vault & state-snapshot keys from `/run/secrets/browser_master_key`.
- **Self-Hosted LiveKit SFU Preset (`deploy/docker-compose.livekit.yml` + `deploy/livekit.yaml.example`)**: single-node zero-Redis `livekit/livekit-server` deployment (`network_mode: host`, `room.auto_create: false`, UDP `50000-60000`, TCP `7881`, `sysctl` socket buffer guidance, and TURN SSRF egress hardening checklist) paired with the pure-Rust `realtime` extension (`om-ext-realtime`, installable directly via `om ext install realtime` with zero media-plane bloat inside `oms`).
- **Dynamic Extension Distribution**: install, pin, hot-upgrade, or roll back extensions at runtime from any paired device with `om ext search`, `om ext install <pkg> [--as <id>]`, `om ext tree`, `om ext rollback <id>`, and `om ext lock {export, sync}` — `oms` verifies Ed25519 signatures and SHA-256 digests over HTTPS (anti-SSRF hardened) against `<data-dir>/extensions/trust.json`, blocks silent permission escalations, cross-package hijacks, and downgrades, and performs quiesced 4-in-1 cold-state (`bundle/` + `data/` + `StateStore["ext:<id>:*"]` + meta) snapshots with automatic and manual rollback.

---

## Installing the Client CLI (`deploy/install.sh`)

Install the prebuilt `om` CLI on Linux (`x86_64`/`aarch64`) or macOS Apple Silicon (`aarch64`) without installing Rust — downloads directly from GitHub Releases and verifies `SHA256SUMS` before extracting:

```bash
# Install latest stable `om` into ~/.local/bin
curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh | sh

# Install a specific release or both `om` + `oms` (including `oms-ext-ops`)
curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh \
  | sh -s -- --version v0.1.0 --bin all --sync-skills
```

---

## Quickstart 0: One-Command Guided Setup (`./deploy/setup.sh`)

Works identically on any Linux VPS (**Alibaba Cloud ECS**, **AWS EC2**, **Hetzner**, **DigitalOcean**, **Tencent/Huawei Cloud**) or self-hosted Linux/macOS host (`amd64` and `arm64`):

```bash
# Interactive guided wizard (selects preset, exposure mode, image pull/build, generates
# idempotent 0400 UID-10001 secrets + 0600 deploy/.env, starts stack, and prints pairing URI)
./deploy/setup.sh

# Non-interactive examples:
# 1) Zero-domain Standard + Auto-HTTPS using public IP (Let's Encrypt shortlived IP cert — no domain needed!)
./deploy/setup.sh --preset standard --exposure ip-tls --non-interactive

# 2) Standard (oms + workspace) + custom domain Auto-HTTPS on AWS / Hetzner / DigitalOcean
./deploy/setup.sh --preset standard --exposure tls --domain om.example.com --non-interactive

# 3) Full (oms + workspace + browser) built from checkout with Mainland China Debian mirror
./deploy/setup.sh --preset full --exposure tls --domain om.example.com \
  --mode build --apt-mirror mirrors.aliyun.com --non-interactive

# 4) Private Tailscale Serve (zero open public ports)
./deploy/setup.sh --preset standard --exposure tailscale --non-interactive
```

What `./deploy/setup.sh` configures automatically:
- **Idempotent secrets (`deploy/secrets/`, `0700` dir / `0400` files)**: generates missing 256-bit tokens (`workspace_token`, `browser_token`, `browser_master_key`), applies `chown 10001:10001` on Linux for standalone Docker Engine, and never overwrites existing tokens on re-runs.
- **Deterministic `deploy/.env` (`0600`)**: backs up any prior `.env` to `.env.bak.<timestamp>` (`0600`), sets `COMPOSE_FILE`, `TZ` (auto-detected from host or passed via `--tz <IANA_TZ>`), `COMPOSE_PROFILES`, `OMS_DOMAIN`, `OMACHINE_ADVERTISED_ENDPOINTS`, and `OMACHINE_TRUSTED_PROXIES`, pins `:edge` tags when `--channel edge` is selected, and manages gitignored `deploy/docker-compose.local.yml` automatically for `--preset full`.
- **Full checkout for sidecars**: `standard`, `browser`, and `full` presets bind-mount `../extensions/<name>/extension.toml` by default — clone the full repository (not a `deploy/`-only sparse copy) or set `OMS_WORKSPACE_MANIFEST_FILE` / `OMS_BROWSER_MANIFEST_FILE` explicitly.
- **Day-2 simplicity**: after setup, routine operations inside `deploy/` need zero `-f` flags (`cd deploy && docker compose ps / logs -f oms / pull && docker compose up -d`).
- **Pre-release & Mainland China networking**: use `--mode pull` once GHCR release tags are published, or `--mode build` (with optional `--apt-mirror mirrors.aliyun.com`) to build directly from a git checkout.

---

## Quickstart 1: Docker Compose (`Minimal` Core)

Runs only `oms`, bound to `127.0.0.1:8080` by default (never accidentally exposing plaintext HTTP to the public internet):

```bash
# 1. Start minimal oms core
docker compose -f deploy/docker-compose.yml up -d

# 2. Capture your one-time offline Recovery Key from tmpfs handoff, save it offline, then delete it
docker compose -f deploy/docker-compose.yml exec oms cat /run/handoff/recovery.key
docker compose -f deploy/docker-compose.yml exec oms rm -f /run/handoff/recovery.key

# 3. View the first-boot peer pairing QR / URI in logs and pair your workstation CLI
docker compose -f deploy/docker-compose.yml logs oms | grep -A4 "om://p/"
om pair join "om://p/..."
```

> **Note:** To build images locally from a git checkout instead of pulling from GHCR, append `--build`.

---

## Quickstart 2: Docker Compose (`Standard` = Core + Isolated Workspace Sidecar)

Adds the isolated `oms-workspace` container sharing a 256-bit Docker Secret (`workspace_token`) over the private Compose bridge network:

```bash
# 1. Generate a 256-bit shared sidecar secret readable by container UID/GID 10001 (never commit deploy/secrets/)
mkdir -p deploy/secrets && chmod 700 deploy/secrets
openssl rand -hex 32 > deploy/secrets/workspace_token
# Standalone Linux Docker Engine ignores Compose `secrets[].uid/gid/mode` (Swarm-only),
# so assign ownership/group to UID/GID 10001 explicitly:
sudo chown 10001:10001 deploy/secrets/workspace_token && sudo chmod 0400 deploy/secrets/workspace_token
# (Alternative preserving your host user as owner: `sudo chgrp 10001 deploy/secrets/workspace_token && chmod 0440 deploy/secrets/workspace_token`)

# 2. Start oms + oms-workspace sidecar
docker compose \
  -f deploy/docker-compose.yml \
  -f deploy/docker-compose.standard.yml \
  up -d
```

Security invariants enforced automatically:
- `workspace_token` is never passed in CLI flags, environment variables, or `docker inspect`.
- `oms` reads `extensions/workspace/extension.toml` (override with `OMS_WORKSPACE_MANIFEST_FILE` on standalone hosts) and binds `ext:workspace` strictly to `TokenPolicy::extension(ExtensionPermissions)` **after** evaluating first-boot `AutoIfNoTokens`, so your initial peer pairing QR is never suppressed and the sidecar enforces identical least-privilege Upcall, Signal, Syscall, and BlobStore boundaries as host-supervised mode (including full `skills` write parity).
- Package caches and isolated mount `$HOME` persist across container upgrades via `oms_workspace_spool` (`/var/tmp/om-spool`) while keeping `/workspace` free of dotfiles and host `/home` unreachable under Linux Landlock.
- In Mainland China or degraded networks, `oms-workspace` auto-detects mirror reachability on startup (`OMACHINE_WORKSPACE_MIRROR=auto`; override with `global` or `cn`, or pass `--build-arg APT_MIRROR=mirrors.aliyun.com` when building locally). To use the minimal image instead of the standard dev image, set `OMS_WORKSPACE_IMAGE=ghcr.io/ericsanchezok/o-machine-workspace:slim`.

---

## Quickstart 2b: Docker Compose (`Browser` = Core + Isolated Chromium Sidecar)

Adds the isolated `oms-browser` container (`deploy/docker-compose.browser.yml`) with dedicated `1 GiB` `/dev/shm`, persistent profiles & encrypted credential vault (`/var/lib/om-browser`), and read-only Docker Secrets (`browser_token`, `browser_master_key`):

```bash
# 1. Generate 256-bit secrets readable by container UID/GID 10001 (never commit deploy/secrets/)
mkdir -p deploy/secrets && chmod 700 deploy/secrets
openssl rand -hex 32 > deploy/secrets/browser_token
openssl rand -hex 32 > deploy/secrets/browser_master_key
sudo chown 10001:10001 deploy/secrets/browser_token deploy/secrets/browser_master_key
sudo chmod 0400 deploy/secrets/browser_token deploy/secrets/browser_master_key

# 2. Start oms + oms-browser sidecar
docker compose \
  -f deploy/docker-compose.yml \
  -f deploy/docker-compose.browser.yml \
  up -d
```

To run **both** `oms-workspace` and `oms-browser` together, run `./deploy/setup.sh --preset full` (which generates a gitignored `deploy/docker-compose.local.yml` combining both `--external-extension` flags cleanly) — or, for custom / multi-instance sidecars of the same package, supply a local override listing each `--external-extension` flag (and manifest volume mount) on `oms`, or declare each sidecar under `[[extensions.external]]` in `config.toml` using `manifest_file` with an optional `extension_id` mount override (mirroring `--as <id>` for supervised bundles).

---

## Quickstart 2c: Real-Time WebRTC SFU (`LiveKit` + `realtime` Extension)

Pairs `om-ext-realtime` (`oms-ext-realtime` + `om-realtime`) with either **LiveKit Cloud** (zero server ops) or a **self-hosted single-node LiveKit SFU** (`deploy/docker-compose.livekit.yml`):

```bash
# 1. Self-hosted option: copy config template, generate 32+ char credentials, and start LiveKit (`network_mode: host`)
cp deploy/livekit.yaml.example deploy/livekit.yaml
# Edit deploy/livekit.yaml to set a freshly generated `keys:` pair (never commit deploy/livekit.yaml)
docker compose -f deploy/docker-compose.livekit.yml up -d

# 2. Install & configure the `realtime` extension (`api_secret` stored encrypted in `ext.vault`)
om ext install realtime
om ext config realtime set \
  server_url=wss://rtc.example.com \
  api_key=<your-api-key> \
  api_secret=<your-api-secret>

# 3. Verify SFU connectivity, NTP clock skew (< 5000 ms), and launch a short-lived demo room
om realtime doctor
om realtime demo --show-token
```

Security & reliability invariants enforced by `deploy/livekit.yaml.example`:
- `room.auto_create: false` guarantees no client JWT can spontaneously open untracked SFU rooms.
- `network_mode: host` avoids Docker userland proxy overhead across UDP `50000-60000`.
- Before enabling embedded TURN on a cloud VM, enforce host `nftables`/`iptables` egress blocks against `127.0.0.0/8`, RFC1918 private ranges, and `169.254.0.0/16` (cloud IMDS SSRF prevention).

---

## Quickstart 3: Public HTTPS with Automatic Let's Encrypt (`--profile tls`)

Supports **both** custom domains (`deploy/Caddyfile`) and **zero-domain public IP addresses** (`deploy/Caddyfile.ip` using Let's Encrypt's GA `shortlived` IP certificate profile with automatic ~6-day background renewal). Open TCP ports `80` and `443` in your cloud security group / firewall.

- **Zero-domain (public IP only)**: run `./deploy/setup.sh --preset standard --exposure ip-tls` (auto-detects your public IP and configures `OMS_CADDYFILE=./Caddyfile.ip` + `OMS_PUBLIC_IP=<IP>` so browsers, mobile clients, and `om` CLI connect with a trusted green-lock `https://<IP>`).
- **Custom domain**: point an `A`/`AAAA` DNS record (e.g. `om.example.com`) to your cloud VM public IP and create `deploy/.env` (never commit):

```dotenv
OMS_DOMAIN=om.example.com
OMACHINE_ADVERTISED_ENDPOINTS=https://om.example.com
OMACHINE_TRUSTED_PROXIES=172.16.0.0/12,10.0.0.0/8,192.168.0.0/16
# Optional: configure your LLM provider keys (or manage them remotely via `om model provider add`)
# OPENAI_API_KEY=sk-...
# ANTHROPIC_API_KEY=sk-ant-...
```

Start with `--profile tls` (works with either `minimal` or `standard`):

```bash
docker compose \
  -f deploy/docker-compose.yml \
  -f deploy/docker-compose.standard.yml \
  --profile tls \
  up -d
```

Caddy automatically obtains and renews TLS certificates, enables HTTP/2 + WebSockets (`/v1/data`, `/v1/signal`, `/v1/extension`), streams large blobs unbuffered (`flush_interval -1`), and forwards client IPs cleanly to `oms`'s rate limiter.

---

## Private Exposure Without Opening Public Ports

If you do not want a public domain or open inbound ports on your cloud VM:

1. **Tailscale Serve** (zero public ingress, automatic MagicDNS HTTPS):
   ```bash
   tailscale serve --bg http://127.0.0.1:8080
   # Set OMACHINE_ADVERTISED_ENDPOINTS=https://<host>.<tailnet>.ts.net
   ```
2. **Cloudflare Tunnel (`cloudflared`)**:
   ```bash
   cloudflared tunnel --url http://127.0.0.1:8080
   # Set OMACHINE_ADVERTISED_ENDPOINTS=https://om.yourdomain.com
   ```

---

## Installing & Upgrading Extensions at Runtime

After pairing your local `om` CLI (`om pair join ...`):

```bash
# Inspect or register trusted Ed25519 publisher/registry signing keys (<data-dir>/extensions/trust.json)
om ext trust list
om ext trust add --key-id <id> --public-key <b64url> --publisher <pub> --role registry

# Search the signed static extension registry (v2)
om ext search

# Hot-install an extension directly onto the server (auto-resolves required contracts in topological order;
# server verifies Ed25519 signature + SHA-256 directly; client verifies & installs local companion CLI)
om ext install mcp
om ext install workspace
om ext install workspace --as workspace-gpu   # multi-instance mount; `om workspace-gpu ...` routes automatically
om ext install memory
om ext install browser
om ext install realtime

# Inspect dependency graph, hot-upgrade (prompts on PermissionDiff escalation), or manually roll back 4-in-1 state
om ext tree
om ext install mcp --replace
om ext rollback mcp

# Reproducible fleet deployments via <data-dir>/extensions/extensions.lock
om ext lock export -o extensions.lock
om ext lock sync extensions.lock --prune

# Inspect installed extensions
om ext list
```

Operator security & snapshot controls:
- **Trust policy (`OMACHINE_EXT_TRUST_POLICY` / `[extensions].trust_policy`)**: defaults to `strict` (remote registries & URLs require trusted Ed25519 signatures and monotonic non-expired `sequence` watermarks; local unsigned bundles require explicit `--allow-unsigned`). Set `enforced` in production to reject unsigned bundles everywhere, including local uploads.
- **Cold-state 4-in-1 rollback snapshot ceiling (`OMACHINE_EXT_MAX_SNAPSHOT_MB` / `[extensions].max_snapshot_mb`)**: defaults to `1024` MiB on non-CoW filesystems (APFS `clonefile` and Linux Btrfs/XFS `FICLONE` reflinks are near-instant with negligible extra blocks). Pass `--skip-data-snapshot` only when explicitly opting out of `data/` capture for giant caches.
- **Self-hosted / air-gapped mirrors & signing**: generate an Ed25519 keypair with `node scripts/build-extension-bundle.mjs keygen`, sign mirrors with `build-extension-bundle.mjs index --key-id <id> --signing-key-env OMACHINE_RELEASE_SIGNING_KEY`, verify offline with `build-extension-bundle.mjs verify`, trust the public key via `om ext trust add`, point `OMACHINE_EXT_REGISTRY` (or `--registry`) at your mirror, and restrict download hosts via `[extensions].allowed_install_hosts` / `OMACHINE_EXT_ALLOWED_INSTALL_HOSTS`.

### Release Channels, Built-In Trust Root & SLSA Provenance

O-Machine strictly isolates stable releases from pre-releases across GitHub Releases, extension registries, and GHCR containers (see [ADR 0029](../docs/decisions/0029-multi-contributor-release-and-supply-chain-pipeline.md)):

| Channel | Git Tag | GitHub Release | GHCR Container Tags | Extension Registry URL |
| --- | --- | --- | --- | --- |
| **Stable** | `vX.Y.Z` | `Latest` | `:X.Y.Z`, `:X.Y`, `:latest` (`:slim` for minimal workspace) | `.../releases/latest/download/registry.json` (default) |
| **Pre-release (`edge`)** | `vX.Y.Z-alpha.N` / `-rc.N` | `Pre-release` | `:X.Y.Z-<pre>`, `:edge` (`:edge-slim` for minimal workspace) | `.../releases/download/<tag>/registry.json` |

- **Built-in official trust root**: Fresh hosts automatically trust `omachine-release-v2` (Ed25519 verifying key embedded in `crates/proto/src/extension/trust.rs`; signing seed isolated exclusively inside the tag-restricted GitHub `release` Environment).
- **SLSA Build Provenance verification**: Every official release archive and multi-arch GHCR container carries zero-key GitHub Artifact Attestations (`actions/attest-build-provenance@v2`). Verify any downloaded artifact or container image independently with the GitHub CLI:
  ```bash
  gh attestation verify o-machine-core-v0.1.0-linux-x86_64.tar.gz --repo EricSanchezok/o-machine
  gh attestation verify oci://ghcr.io/ericsanchezok/o-machine-server:latest --repo EricSanchezok/o-machine
  ```
- **Testing pre-release (`edge`) builds**: Pass `--channel edge` to `./deploy/setup.sh` (or set `OMS_IMAGE=ghcr.io/ericsanchezok/o-machine-server:edge` and `OMS_WORKSPACE_IMAGE=ghcr.io/ericsanchezok/o-machine-workspace:edge` in `deploy/.env`). Pre-release `om` binaries automatically target their matching release tag `registry.json`; stable `om` (`v0.1.0+`) targets `/releases/latest/download/registry.json` by default.

---

## Backups, Restore & Diagnostics (`oms backup` / `restore` / `doctor`)

All persistent state (`o-machine.db`, `blobs/`, `identity/`, `secrets/`, `extensions/`, `config.toml`, `secrets.env`) can be backed up **online** while `oms` is live using SQLite's online Backup API.

Use the cloud-agnostic [`deploy/backup.sh`](backup.sh) script for unattended cron or `systemd` backups with atomic `0600` output, strict retention pruning (`oms-backup-*.tar.gz` only), and optional vendor-neutral offsite sync:

```bash
# Auto-detect running Docker `oms` container (or local `oms` binary), keep 7 newest snapshots
./deploy/backup.sh --out-dir ./deploy/backups --keep 7

# Optional read-only `oms doctor` preflight + offsite upload (pick any: S3/R2/MinIO, OSS, rclone)
./deploy/backup.sh --doctor --keep 14 --s3-uri s3://my-bucket/o-machine-backups
./deploy/backup.sh --doctor --keep 14 --oss-uri oss://my-bucket/o-machine-backups
./deploy/backup.sh --doctor --keep 14 --rclone-remote myremote:o-machine-backups
```

Or run the underlying `oms` commands directly:

```bash
# Run diagnostics (strictly read-only; exits non-zero on any failure)
docker compose -f deploy/docker-compose.yml exec oms oms doctor

# Create a consistent 0600 backup archive with SHA-256 manifest
docker compose -f deploy/docker-compose.yml exec oms \
  oms backup --output /var/lib/o-machine/backups/oms-$(date +%F).tar.gz
```

To restore onto a fresh server or after disaster recovery (**stop `oms` first** — `oms restore` refuses to run while `oms.lock` is held):

```bash
oms restore --data-dir /var/lib/o-machine /path/to/oms-2026-01-01.tar.gz --force
oms doctor --data-dir /var/lib/o-machine
```

> **Security Reminder:** Backup archives contain `identity/signing.key`, `identity/vault.key`, and `secrets.env`. Store them strictly with `0600` permissions and server-side or client-side encryption (e.g. `age` / KMS-encrypted S3 or OSS bucket).

---

## Native Bare-Metal Service Units

- **Linux (`systemd`)**: see [systemd/oms.service](systemd/oms.service) (uses `DynamicUser=yes`, `StateDirectory=o-machine`, `ProtectSystem=strict`, and optional `LoadCredential` for sidecar secrets) and scheduled online backup units [systemd/oms-backup.service](systemd/oms-backup.service) + [systemd/oms-backup.timer](systemd/oms-backup.timer) (daily `03:30` with jitter, invoking `deploy/backup.sh`).
- **macOS (`launchd`)**: see [launchd/com.omachine.oms.plist](launchd/com.omachine.oms.plist) (per-user LaunchAgent template).
