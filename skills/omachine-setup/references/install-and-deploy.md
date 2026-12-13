# Installation, Deployment & Pairing

## 1. Install `om` (and optionally `oms`) Prebuilt Binaries

Supported official binary platforms: `linux-x86_64`, `linux-aarch64`, `macos-aarch64` (Windows users download the `.zip` archive from GitHub Releases). Every download is SHA-256 verified against `SHA256SUMS`.

```sh
# Client-only (`om`) latest pre-release + automatically sync local AI agent skills
curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh \
  | sh -s -- --prerelease --sync-skills

# Install both `om` and `oms` for local single-host operation
curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh \
  | sh -s -- --prerelease --bin all --sync-skills

# Pin an exact release tag
curl -fsSL https://raw.githubusercontent.com/EricSanchezok/o-machine/main/deploy/install.sh \
  | sh -s -- --version v0.1.0-alpha.7 --bin om --sync-skills
```

Verify installation and ensure `~/.local/bin` is on `PATH`:

```sh
om --version
om agent-skills status --json
```

If `om` was installed without `--sync-skills`, run:

```sh
om agent-skills sync --json
```

## 2A. Deploy `oms` on a Cloud Linux VPS (Docker Compose)

Clone the `deploy/` stack (or full repo) onto the VPS and run the guided installer. Check `deploy/setup.sh --help` for the complete flag list.

```sh
# Zero-domain Auto-HTTPS on public IPv4/IPv6 + isolated workspace sidecar
./deploy/setup.sh --preset standard --exposure ip-tls --non-interactive

# Custom domain Auto-HTTPS via Caddy + Let's Encrypt
./deploy/setup.sh --preset standard --exposure tls --domain om.example.com --non-interactive

# Private Tailscale HTTPS (no public ports exposed)
./deploy/setup.sh --preset standard --exposure tailscale --non-interactive

# Build from checkout with a regional Debian APT mirror (e.g., Mainland China)
./deploy/setup.sh --preset standard --exposure ip-tls \
  --mode build --apt-mirror mirrors.aliyun.com --non-interactive
```

Presets:
- `minimal`: `oms` core only.
- `standard`: `oms` + isolated `oms-workspace` sidecar (recommended default).
- `browser`: `oms` + Chromium `oms-browser` sidecar.
- `full`: `oms` + both `oms-workspace` and `oms-browser` sidecars (recommend >=4 vCPU / 8 GiB RAM).

On first boot, `oms` prints a one-time pairing URI (`om://p/...`) and writes the Recovery Key handoff file. Remind the user to save the Recovery Key securely and wipe the handoff file (`--wipe-recovery-key`).

## 2B. Run `oms` Natively on a Local Workstation

```sh
oms init --help
oms init
oms serve
```

Run `oms doctor` anytime to validate filesystem permissions, identity key, SQLite integrity, and extensions.

## 3. Pair `om` to `oms`

Redeem the one-time `om://p/...` pairing URI printed by `oms` (or minted via `om pair create` on an already-paired device):

```sh
om pair join "om://p/<ticket>" --name prod --json
```

Verify connection, server version, and host health:

```sh
om machine list --json
om status --json
om host doctor --json
```
