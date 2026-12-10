# Changelog

All notable changes to O-Machine are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]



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
