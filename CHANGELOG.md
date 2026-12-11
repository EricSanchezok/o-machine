# Changelog

All notable changes to O-Machine are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]




## [v0.1.0-alpha.6] - 2026-12-11

### Features

- **oracle**: unify 4-slot ModelSlot routing, ReasoningEffort symmetry, and strict InferenceTarget (`b760343`)
- **evals**: add manual live E2E evaluation, telemetry, and visualization suite (`4d36d85`)
- **foreground**: complete Layer 5 ecosystem effects, multi-stream CLI, core fixes, and docs closure (ADR 0030) (`c1368fc`)
- **kernel**: implement Layer 4 TrajectoryCoordinator, multi-turn Gateway, and footprint enrichment (`3fb6c7f`)
- **kernel**: add Layer 3 two-tier semantic commutativity arbiter and Agent-Native prompts (`ac6db3a`)
- **kernel**: add Layer 2 speculative trajectory sandbox, side-effect staging, and unified run_turn cutover (`5952863`)
- **storage**: add Layer 1 versioned foreground commit ledger and pinned snapshots (`c1ce9a7`)
- **proto**: add Layer 0 concurrent foreground contracts, effect algebra, and arbiter config (`3809a57`)
- **experiments**: add extreme judge latency and compact-footprint cost boundary presets (`47582b7`)
- **experiments**: upgrade simulator to Pitman-Yor evolving resources and S^15 semantic judge (`623a54c`)
- **kernel**: add bidirectional same-channel reply_to and message ID visibility (`cc20b6b`)
- **experiments**: upgrade LHS ensemble and publication figures for Groups 1-3 (`c609811`)
- **experiments**: add parameterized discrete-event simulation suite (`36cd5d1`)
- **embodied**: align open_ai_chat naming, add TypeSafe SystemOne dialect, and skip empty-options Lobby ticks (#16) (`fde782e`)

### Fixes

- **kernel**: remove artificial arbiter and status_note max_tokens caps and relax footprint previews (`2145383`)
- **cli**: isolate concurrent same-source om ask replies by tracked turn send event IDs (`197f822`)
- **kernel**: drop Tier-1 channel write footprint from send so same-channel concurrent replies validate via Tier-2 (`f181419`)
- **experiments**: enforce Definition 1 at early barriers and realistic standalone modification work (`35b3a33`)
- **experiments**: harden discrete-event revision footprints, work conservation, and randomized ensemble (`72de211`)
- **release**: pass --repo explicitly in finalize-release job without checkout (`1991c1b`)

### Other Changes

- **kernel**: prune dead staged key, tighten trajectory footprint isolation, and mask internal recovery keys (`ca9e70b`)
- style(experiments): separate Figure 2a callouts and use symlog Y-axes in Figure 3 (`fc31745`)
- **experiments**: unify continuous probabilistic ReAct simulator with physical clock-time and USD billing (`aa42fbe`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.5...v0.1.0-alpha.6
## [v0.1.0-alpha.5] - 2026-12-10

### Fixes

- **mcp**: support --version/--help on oms-ext-mcp and drop ThinLTO bottleneck in release profile (`5c40699`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.4...v0.1.0-alpha.5
## [v0.1.0-alpha.4] - 2026-12-10

### Fixes

- **release**: update and verify Cargo.lock workspace versions in release-version.mjs (`1a7ac99`)

### Other Changes

- pin actionlint v1.7.12 with SHA-256 and pass explicit 1.98.1 toolchain input (`8d33933`)
- **release**: adopt multi-contributor release pipeline, channel isolation, and SLSA provenance (ADR 0029) (`f2f68d3`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.3...v0.1.0-alpha.4
## [v0.1.0-alpha.3] - 2026-12-09

### Features

- Shipped signed multi-platform binaries (`linux-x86_64`, `linux-aarch64`, `macos-aarch64`, `windows-x86_64`), all 8 official hot-pluggable extensions (`mcp`, `workspace`, `memory`, `browser`, `scheduler`, `todo`, `realtime`, `embodied`), and public multi-arch GHCR container images (`o-machine-server`, `o-machine-workspace`, `o-machine-workspace:slim`, `o-machine-browser`).
- Added zero-domain public IP Auto-HTTPS (`--exposure ip-tls` via Let's Encrypt `shortlived` profile) and hardened cloud deployment/backup scripts (`deploy/setup.sh`, `deploy/backup.sh`).

### Fixes

- Fixed `sdk::registry::RegistryClient` redirect validation for GitHub Releases presigned HTTPS query URLs (`release-assets.githubusercontent.com`).
- Fixed live `om host doctor` provider/route/sidecar reporting, ANSI-styled table alignment (`comfy-table` `custom_styling`), zero-width PTY table rendering, and external sidecar config sync warnings.

**Full Changelog**: https://github.com/EricSanchezok/o-machine/commits/v0.1.0-alpha.3
