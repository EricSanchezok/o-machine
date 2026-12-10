# Changelog

All notable changes to O-Machine are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [v0.1.0-alpha.3] - 2026-12-09

### Features

- Shipped signed multi-platform binaries (`linux-x86_64`, `linux-aarch64`, `macos-aarch64`, `windows-x86_64`), all 8 official hot-pluggable extensions (`mcp`, `workspace`, `memory`, `browser`, `scheduler`, `todo`, `realtime`, `embodied`), and public multi-arch GHCR container images (`o-machine-server`, `o-machine-workspace`, `o-machine-workspace:slim`, `o-machine-browser`).
- Added zero-domain public IP Auto-HTTPS (`--exposure ip-tls` via Let's Encrypt `shortlived` profile) and hardened cloud deployment/backup scripts (`deploy/setup.sh`, `deploy/backup.sh`).

### Fixes

- Fixed `sdk::registry::RegistryClient` redirect validation for GitHub Releases presigned HTTPS query URLs (`release-assets.githubusercontent.com`).
- Fixed live `om host doctor` provider/route/sidecar reporting, ANSI-styled table alignment (`comfy-table` `custom_styling`), zero-width PTY table rendering, and external sidecar config sync warnings.

**Full Changelog**: https://github.com/EricSanchezok/o-machine/commits/v0.1.0-alpha.3
