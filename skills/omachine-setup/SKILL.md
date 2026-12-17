---
name: omachine-setup
version: 1.0.0
description: "Use when installing, deploying, upgrading, pairing, or initially configuring O-Machine (`om` CLI and `oms` server) on macOS, Linux, or cloud VPS (Docker Compose + Auto-HTTPS or native binaries), including 4-slot model routing and core extension onboarding."
metadata:
  requires:
    bins: ["om"]
---

# O-Machine Setup & Onboarding

Guided workflow for installing `om` / `oms`, deploying a new server or pairing to an existing one, configuring initial models, and installing core extensions. Follow `omachine-shared` rules (`om agent-skills read omachine-shared`) for `--json`, secrets, and confirmations.

## Quick Decision Tree

1. **Client-only (connecting to an existing `oms` server)**:
   - Install `om` via `deploy/install.sh` (add `--prerelease` only when intentionally testing pre-release builds), sync local agent skills (`om agent-skills sync`), then redeem the user's pairing URI via `om pair join <uri>`.
2. **Local workstation (`om` + `oms` on macOS/Linux)**:
   - Install both binaries (`--bin all`), initialize with `oms init`, start `oms serve`, pair with `om pair join`, then configure models and extensions.
3. **Cloud Linux VPS (recommended for 24/7 continuous agent)**:
   - Use Docker Compose + `deploy/setup.sh` (`--preset standard|full`, `--exposure ip-tls|tls|tailscale|local`, `--non-interactive`). Zero-domain public IP Auto-HTTPS (`--exposure ip-tls`) works out of the box without buying a domain.

## Onboarding Sequence

1. **Install binaries & sync skills** -> [`references/install-and-deploy.md`](references/install-and-deploy.md).
2. **Pair `om` with `oms` and verify baseline health**:
   - `om status --json` and `om host doctor --json`.
3. **Configure providers, 4-slot model routing & core extensions** -> [`references/initial-configuration.md`](references/initial-configuration.md).
4. **End-to-end verification**:
   - Probe configured models (`om model probe <model> --json`), verify extensions are `Running` (`om ext list --json`), and send one smoke prompt (`om ask "Reply with OK" --json`).

## Guardrails

- Stable `v0.1.0+` releases resolve automatically via GitHub `/releases/latest` (and `om ext search` / `om ext install` target `/releases/latest/download/registry.json`). Pass `--prerelease` to `deploy/install.sh` (or `--channel edge` to `deploy/setup.sh`) only when intentionally testing pre-release builds.
- Never echo the `oms` Recovery Key back unnecessarily or store it in a git repo; remind the user to save it in a password manager and wipe `/run/handoff/recovery.key` once saved.
- Never install the `browser` sidecar/extension on small (<4 GiB RAM) VPS nodes unless explicitly requested.

## Reference Trigger Index

| Need | Read Reference |
|---|---|
| Binary installer (`install.sh`), Docker VPS setup (`setup.sh`), native `oms init/serve`, pairing | [`references/install-and-deploy.md`](references/install-and-deploy.md) |
| Adding LLM providers, setting 4-slot routes/reasoning efforts, installing core extensions | [`references/initial-configuration.md`](references/initial-configuration.md) |
| Day-2 management after initial setup (MCP, Embodied, cloud skills, traces, backups) | Load sibling skill `omachine-ops` (`om agent-skills read omachine-ops`) |
