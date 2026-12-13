# 0029 — Multi-contributor release automation, channel isolation, zero-recompile containers, and SLSA supply-chain provenance

## Status

Accepted
Class: process

## Context and Problem Statement

Early alpha releases of O-Machine (`v0.1.0-alpha.1` through `v0.1.0-alpha.3`) exposed five structural weaknesses in an ad-hoc tag-triggered pipeline:

1. **Unverified release code paths**: `ci.yml` never linted `.github/workflows/` or validated release packaging, so retired runners (`macos-14`) and stray YAML lines only surfaced after pushing live `v*` tags.
2. **Pre-release channel contamination**: `release.yml` published hyphenated pre-releases (`-alpha.*`) without `--prerelease` and unconditionally overwrote GHCR `:latest` / `:slim`, which would immediately redirect every production `om ext search` (`releases/latest/download/registry.json`) and `docker compose pull` onto unstable builds once a stable `v0.1.0` ships.
3. **Redundant compilation & non-atomic publishing**: `publish-containers` waited on all four platforms (including 25-minute Windows builds) and then recompiled Rust from scratch inside Docker, while `publish-release` made GitHub Releases public before container manifests finished merging.
4. **Version drift & laptop-driven tagging**: `Cargo.toml` and `extensions/*/extension.toml` stayed frozen at `0.1.0` regardless of the git tag, and pushing tags directly from a developer laptop breaks under multi-contributor `main` branch protection.
5. **Broad signing key & cache exposure**: `OMACHINE_RELEASE_SIGNING_KEY` lived as a repository-wide secret rather than inside a tag-restricted deployment environment, and CI shared Rust caches with release builds.

We need a single-track, zero-shim release architecture that runs fast and cleanly for a small core team today while scaling seamlessly to multi-contributor teams, branch/tag protection, release branches, and independent extension releases.

## Decision Drivers

- **Single-track & minimal logic path**: Zero duplicate `Dockerfile.release` templates, zero legacy signing key shims, and one canonical SemVer/version validator (`scripts/release-version.mjs`).
- **Branch-protection & multi-contributor readiness**: Releases must be prepared via reviewed Pull Requests (`prepare-release.yml`) compatible with `main` and `release/vX.Y` branch protection, backed by GitHub Repository Rulesets and a protected `release` Environment.
- **Strict security isolation**: Signing keys live exclusively inside the `release` Environment (restricted to `refs/tags/v*` tags), CI and Release caches are isolated (`v1-ci` vs `v1-release`), and non-release workflows cannot mint `v*` tags or read signing material.
- **Atomic, verified publishing**: Never expose a half-published release or an unverified signature; verify checksums, Ed25519 signatures against the built-in `crates/proto` trust root, and Linux binary ABI (`--version`) before promoting a Draft Release to public.
- **Fast wall-clock release time**: Reuse compiled Linux binaries inside existing Dockerfiles via BuildKit named build contexts without duplicating Dockerfiles.

## Considered Options

1. **Option 1 — Cloud Release PR + Protected `release` Environment + BuildKit Context Reuse + Atomic Draft→Verify→SLSA→Publish (Chosen)**
   - Pin `rust-toolchain.toml` (`1.98.1`) and add `[profile.release]` (`strip = "symbols"` for smaller artifacts without ThinLTO link bottlenecks across 18 release binaries).
   - Centralize SemVer parsing, workspace/extension lockstep checks, `CHANGELOG.md` updates, and `crates/proto` trust-root extraction in `scripts/release-version.mjs`; add `verify` to `scripts/build-extension-bundle.mjs`.
   - Prepare releases via cloud `prepare-release.yml` (opens a reviewed Release PR); cut signed releases only via protected `v*` tags enforced by GitHub Rulesets (`Protect main`, `Protect release tags (v*)`).
   - Isolate `OMACHINE_RELEASE_SIGNING_KEY` (`omachine-release-v2`) strictly inside the `release` Environment (`tag: v*` policy only), isolate CI/Release Rust caches, batch release compilation into 3 workspace builds (core + `host`-only daemons + `client`-only CLIs), reuse Linux binaries in Docker via BuildKit `--build-context builder=./prebuilt`, verify checksums + Ed25519 signatures + binary `--version` before publishing, attach SLSA Build Provenance (`actions/attest-build-provenance@v2`), enforce strict stable (`Latest`/`:latest`/`:slim`) vs pre-release (`--prerelease`/`:edge`/`:edge-slim`) channels, and run weekly scheduled 4-platform dry-runs alongside `actionlint`/`shellcheck`/Conventional Commit PR title checks in `ci.yml`.
2. **Option 2 — Local Release Script (`scripts/release.mjs`) Pushing Directly to `main` + Tag**
   - Fast for a solo developer, but breaks immediately once `main` branch protection is enabled and couples release state to individual developer workstations.
3. **Option 3 — Separate `Dockerfile.*.release` Files for Prebuilt CI Images**
   - Avoids Rust recompilation inside Docker, but duplicates runtime apt packages, non-root users, environment variables, and healthchecks across two sets of Dockerfiles, inviting silent drift.
4. **Option 4 — Full Third-Party Release Bot (`release-plz` / `cargo-dist`) With Custom GitHub App PAT**
   - Automates PR creation and tagging, but adds external GitHub App credential management and forces O-Machine's custom multi-extension `registry.json` v2 + Ed25519 trust ring + multi-target sidecar containers into rigid third-party templates.

## Decision Outcome

Chosen option: **Option 1**, because it aligns O-Machine directly with large-team open-source supply-chain and governance standards while remaining 100% dependency-free, single-track, and tailored to O-Machine's Ed25519 extension ecosystem and multi-container topology.

### Live Contract & Phased Scaling Path

- **Trust root**: `crates/proto/src/extension/trust.rs` embeds the sole official release verifying key `omachine-release-v2`; its private seed resides exclusively in the GitHub `release` Environment secret `OMACHINE_RELEASE_SIGNING_KEY` (restricted to `refs/tags/v*` deployments).
- **Channel isolation**:
  - **Stable (`vX.Y.Z`)**: promotes GitHub `Latest` (`--prerelease=false --latest=true`) and pushes multi-arch GHCR `:X.Y.Z`, `:X.Y`, `:latest` (plus `:X.Y.Z-slim`, `:X.Y-slim`, `:slim` for `o-machine-workspace`).
  - **Pre-release (`vX.Y.Z-<pre>`)**: marks GitHub `--prerelease=true --latest=false` and pushes GHCR `:X.Y.Z-<pre>` and `:edge` (plus `:X.Y.Z-<pre>-slim` and `:edge-slim`), never overwriting `Latest` or `:latest`/`:slim`.
- **Single-track container reuse**: CI downloads `linux-bins-linux-{x86_64,aarch64}` from `build-artifacts` and passes `build-contexts: builder=./prebuilt` to `docker/build-push-action@v6`, shadowing the internal `AS builder` stage in [deploy/Dockerfile.oms](../../deploy/Dockerfile.oms), [deploy/Dockerfile.workspace](../../deploy/Dockerfile.workspace), and [deploy/Dockerfile.browser](../../deploy/Dockerfile.browser) without duplicating Dockerfiles or altering local `docker build` behavior.
- **Zero-rewrite scaling switches**:
  - *Multi-maintainer review*: Raise `required_approving_review_count` on `Protect main` from `0` to `1` and enable `Required reviewers` on the `release` Environment in GitHub Settings.
  - *Patch hotfixes*: Cut `release/vX.Y` branches from `main` and dispatch `prepare-release.yml` with `base_ref=release/vX.Y`.
  - *Independent extension releases*: Relax the lockstep equality check in `scripts/release-version.mjs` and host `registry.json` on a dedicated static registry endpoint without changing `crates/proto` schema v2 verification.

## Pros and Cons of the Options

### Option 1 — Cloud Release PR + Protected Environment + BuildKit Context Reuse + Atomic Draft→Verify→SLSA→Publish

- Good, because `actionlint`, `shellcheck`, `release-version.mjs self-check`, Conventional Commit PR titles, and weekly scheduled 4-platform dry-runs catch workflow/platform regressions weeks before release day.
- Good, because BuildKit `--build-context builder=./prebuilt` eliminates duplicate Rust compilation inside Docker with zero extra Dockerfiles.
- Good, because `Draft → Verify → SLSA Attest → Multi-Arch Merge → Atomic Publish` guarantees zero partial or unverified public releases.
- Good, because `Protect main`, `Protect release tags (v*)`, `release` Environment isolation, and `v1-ci`/`v1-release` cache separation enforce strong supply-chain boundaries without requiring custom PATs or external bots.
- Bad, because cutting a tag after merging a Release PR remains an explicit authenticated maintainer action (until an organization optionally wires a dedicated fine-grained GitHub App).

### Option 2 — Local Release Script Pushing Directly to `main`

- Good, because one local command finishes quickly for a single author.
- Bad, because it conflicts with `main` branch protection, cannot enforce multi-maintainer PR review of release notes/versions, and risks dirty workstation state.

### Option 3 — Separate `Dockerfile.*.release` Files

- Good, because each Dockerfile is small and single-purpose.
- Bad, because every runtime package, user, or healthcheck update must be kept in sync across six Dockerfiles instead of three.

### Option 4 — External `cargo-dist` / `release-plz` + Custom GitHub App

- Good, because automated Release PRs open on every merge without manual dispatch.
- Bad, because custom `om-ext-*` dual-feature packaging, Ed25519 `registry.json` v2 signing, and multi-target sidecar containers still require bespoke workflow logic, creating unnecessary indirection and external credential management.

## Links

- Related decision: [0028 — Extension Ecosystem Foundation](0028-extension-ecosystem-foundation.md)
- Implementation: [.github/workflows/ci.yml](../../.github/workflows/ci.yml), [.github/workflows/prepare-release.yml](../../.github/workflows/prepare-release.yml), [.github/workflows/release.yml](../../.github/workflows/release.yml), [scripts/release-version.mjs](../../scripts/release-version.mjs), [scripts/build-extension-bundle.mjs](../../scripts/build-extension-bundle.mjs), [deploy/install.sh](../../deploy/install.sh)
- External standards:
  - Docker BuildKit Named Build Context Precedence — https://docs.docker.com/build/concepts/context/#named-contexts
  - SLSA Build Provenance & GitHub Artifact Attestations — https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds
  - The Update Framework (TUF) Specification — https://theupdateframework.github.io/specification/latest/
  - Keep a Changelog 1.1.0 — https://keepachangelog.com/en/1.1.0/
  - Conventional Commits 1.0.0 — https://www.conventionalcommits.org/en/v1.0.0/
