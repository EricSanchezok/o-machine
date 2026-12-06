# Cloud Readiness, Packaging, Multi-Client Extension Distribution, and Deployment Plan

Artifact-Version: 1
Status: Draft

## Intent

Capture every audited production-readiness, public-internet security, packaging, multi-client extension distribution, and cloud-persistence gap discovered in O-Machine's current codebase before shipping cloud deployment workflows across three sequential delivery waves (**Wave 1 → Wave 2 → Wave 3**). This draft prevents institutional memory loss across sessions and aligns parallel work on first-party extensions (`extensions/memory`, `extensions/scheduler`) with a single canonical packaging and distribution contract.

Core design boundaries preserved throughout all waves:

- **Minimal core binaries & images, never monolithic fat bundles**: `oms` and `om` remain zero-extension minimal cores; turnkey multi-component stacks are delivered via declarative `deploy/` presets (`minimal` vs `standard`) and hot-pluggable `.tar.gz` extension bundles, never by compiling extensions back into `oms`.
- **Two-class extension deployment model**: Lightweight host-supervised extensions (`mcp`, `memory`, `scheduler`, `channels`) live under `<data-dir>/extensions/` and hot-install/hot-upgrade without restarting `oms`; high-blast-radius code-execution or local-device extensions (`workspace`, future `omn`) run in isolated Sidecar containers or remote hosts over `WS /v1/extension` ([ADR 0009](../decisions/0009-workspace-extension-architecture.md)).
- **Reverse-proxy TLS termination**: TLS/ACME certificate lifecycle remains delegated to reverse proxies (Caddy, Nginx, cloud ALB, Cloudflare Tunnel, Tailscale) rather than embedding an in-process ACME server inside `oms`, paired with strict server/client guardrails against accidental public plaintext exposure.

Non-goals for this master plan: multi-tenant SaaS user management inside a single `oms` instance, cross-device `Timeline::Channel` chat mirroring ([ADR 0010](../decisions/0010-remote-oracle-readonly-observe-and-channel-isolation.md)), or embedding APNs/FCM push SDKs inside `crates/kernel`.

## Contract

### Wave 1 — Public-Internet Hardening & Identity/Token Hygiene (P0, Implemented)

Implemented and verified in [0011 — Public-Internet Hardening, Domain-Migration Sync, and Token Lifecycle Hygiene](0011-public-hardening-and-token-hygiene.md).

### Wave 2 — Multi-Client Extension Distribution, Sidecar Bootstrap, Packaging & Single-Host Ops (P1 + Single-Host P2)

7. **Server-side remote extension installation & static `registry.json`**:
   - Extend `ExtensionInstallRequest` (`ext.install`) to accept `source: Blob { blob_id } | Url { url, expected_archive_sha256 }` alongside `expected_manifest_sha256`, preserving local offline `.tar.gz` uploads while letting CLI, Desktop, and Mobile clients trigger zero-upload installs and hot-upgrades (`replace: true`).
   - `oms` fetches the platform-matching `<os>-<arch>` archive directly over HTTPS with strict anti-SSRF DNS/IP filtering (blocking loopback, RFC 1918, link-local, and cloud metadata IPs such as `169.254.169.254` unless an operator explicitly allowlists a private registry), verifies both `archive_sha256` and `manifest_sha256`, and runs existing transactional stop-before-swap installation with `.rollback-*` rollback.
   - Standardize a minimal static `registry.json` index schema (extension metadata, version, permission preview, and per-`<os>-<arch>` server bundle + optional companion CLI URLs & SHA-256 digests) plus optional server-side allowed registry policy.
8. **Non-interactive Sidecar & automation bootstrap credentials**: Add a declarative least-privilege bootstrap credential mechanism (e.g., `0600` mounted token file or `OMACHINE_BOOTSTRAP_EXTENSION_TOKENS` strictly restricted to `PlaneAccess::EXTENSION_ONLY` and pinned `SourceId`) so `docker compose up -d` connects `oms-workspace` (and CI/Terraform deployments) automatically without manual `om pair create` copy-paste.
9. **GUI self-describing extension control metadata**: Reserve an optional lightweight introspection seam (e.g., `<namespace>.schema` Control RPC or manifest-declared action schema descriptors) so Desktop and Mobile clients can discover and render settings/management UIs for installed extensions without running companion `om-<id>` CLI binaries.
10. **Packaging, `deploy/` presets & multi-arch release automation**:
    - Standardize Linux release binaries on a portable ABI (static `musl` or a single locked conservative `glibc` baseline) across `linux-x86_64` and `linux-aarch64` so hot-installed extension bundles never hit libc mismatch across Debian, Ubuntu, Alpine, Amazon Linux, and Alibaba Cloud Linux.
    - Ship `deploy/` artifacts: `Dockerfile.oms` (with explicit guidance/variant for `stdio` MCP runtimes vs slim core), `Dockerfile.workspace`, `docker-compose.yml` (`minimal` and `standard` profiles mounting persistent `/var/lib/o-machine`, plus optional Caddy auto-TLS and Cloudflare Tunnel / Tailscale guides), and `systemd` / `launchd` units.
    - Add a GitHub Actions release workflow building multi-arch `oms`, `om`, per-extension `.tar.gz` bundles, `registry.json`, and `linux/amd64` + `linux/arm64` OCI images.
11. **Single-host long-horizon resource & ops hygiene**:
    - Convert `POST /v1/blobs` ([crates/gateway/src/server/blobs.rs](../../crates/gateway/src/server/blobs.rs)) from full-in-RAM `to_bytes` buffering to chunked temp-file streaming with incremental SHA-256 hashing so 1–2 GB cloud VMs cannot OOM under concurrent large uploads.
    - Add configurable `Telemetry` TTL retention pruning (or separate `data/telemetry.db`) so SQLite telemetry tables cannot grow unboundedly over months of continuous operation.
    - Expose `oms backup`, `oms restore`, and `oms doctor` operator commands wrapping existing `SqliteDb::backup_to` for consistent `<data-dir>` disaster-recovery snapshots (ready for external S3/OSS/Restic upload).

### Wave 3 — Cloud-Native Stateless Persistence & Mobile Push Seam (P2 Cloud-Native)

12. **S3-compatible `BlobStore` (`crates/storage`, `feature = "s3"`)**: Implement `S3BlobStore` over standard S3-compatible HTTP APIs with configurable `endpoint`, `region`, `bucket`, and path-style toggle—covering AWS S3, Alibaba Cloud OSS (S3-compatible endpoint), Cloudflare R2, and MinIO with one backend—freely composable with either `sqlite` or `postgres` inside `StorageBundle`.
13. **PostgreSQL structured backend (`crates/storage`, `feature = "postgres"`)**: Implement `PostgresEventStore`, `PostgresBotStore`, `PostgresStateStore`, and `PostgresTelemetry`, verified against all existing backend-agnostic black-box conformance suites under `crates/storage/tests/integration/conformance/`.
14. **Decouple remaining local disk state for stateless containers (Fargate / Alibaba Cloud SAE / Kubernetes)**:
    - Add `PgSecretStore` (envelope-encrypted at the application layer with `SecretMasterKey` + `XChaCha20-Poly1305` so database administrators never observe plaintext credentials).
    - Support external `OMACHINE_SIGNING_KEY` injection (mirroring existing `OMACHINE_SECRET_MASTER_KEY` in [apps/server/src/env.rs](../../apps/server/src/env.rs)) or encrypted PG keystore persistence so `identity/` requires no local block volume.
    - Add declarative `ExtensionHost` reconciliation from `StateStore` (persisting `{ id, version, source_url, archive_sha256, manifest_sha256, enabled }`) so stateless containers automatically re-fetch and verify installed extensions on cold restart.
15. **Mobile background push notification seam (out-of-kernel)**: Keep offline mobile wake-up strictly outside `crates/kernel` as a future `extensions/push` extension subscribing to `ObserveBus` (`ObserveEvent::EventAppended` on `Timeline::Channel`) and forwarding via APNs / FCM / WebPush, storing device push tokens in its own `ext:push:*` `StateStore` namespace.

## Plan

1. **Before starting each wave**, promote its scoped items from this master draft into an Approved numbered spec (`docs/specs/NNNN-*.md`) and record any new durable architectural alternatives as MADR entries under `docs/decisions/`.
2. **Execute Wave 1 (Public-Internet Hardening)**: Fix `blobs.rs` `Cache-Control: private`, shrink `/healthz` + update `StatusSnapshot`/`om ext install`, add rate limiting + `trusted_proxies`, add plaintext HTTP guardrails, wire durable `SignedIdentityProfile.endpoints` sync, and ship `token.{create,rotate}` + audit timestamps + recovery-key handoff.
3. **Execute Wave 2 (Packaging, Distribution & Single-Host Cloud Ops)**: Implement URL-based anti-SSRF `ext.install` + `registry.json`, Sidecar bootstrap tokens, optional `<namespace>.schema` convention, streaming blob uploads, `Telemetry` TTL pruning, `oms backup`/`doctor`, `deploy/` Docker/Compose/TLS/`systemd` templates, and multi-arch release CI.
4. **Execute Wave 3 (Stateless Cloud-Native Persistence)**: Implement `storage[s3]` (AWS S3 / Alibaba Cloud OSS / R2 / MinIO), `storage[postgres]`, `PgSecretStore`, `OMACHINE_SIGNING_KEY`, and `ExtensionHost` declarative cold-boot reconciliation.

## Verification

- **Wave 1**: Integration tests proving `Cache-Control: private` on `/v1/blobs/{id}`, minimal unauthenticated `/healthz`, `429 Too Many Requests` enforcement behind `trusted_proxies`, client refusal of non-loopback plaintext `http://` unless opted in, persistent domain-migration endpoint refresh in `machines.toml`, and `token.{create,rotate}` revocation semantics.
- **Wave 2**: Integration tests proving server-side HTTPS `ext.install` with dual SHA-256 verification and SSRF IP rejection, zero-touch `oms` + `oms-workspace` Compose bootstrap, bounded-RAM streaming blob uploads, `Telemetry` TTL pruning, `oms backup` restore integrity, and live `docker compose up` E2E pairing smoke test on Linux `amd64`/`arm64`.
- **Wave 3**: Full 5-store conformance suite against PostgreSQL + S3-compatible endpoint (MinIO/LocalStack), `PgSecretStore` encryption-at-rest tests, and stateless container kill/recreate recovery verifying preserved `MachineId`, secrets, events, and auto-reconciled extensions.
- **Repository-wide**: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features`, and `node scripts/run-gates.mjs`.

## Evidence

- Wave 1 implemented evidence: [0011-public-hardening-and-token-hygiene.md](0011-public-hardening-and-token-hygiene.md).
- Waves 2–3 pending until implementation. Baseline code audit references: [crates/gateway/src/server/blobs.rs](../../crates/gateway/src/server/blobs.rs), [crates/gateway/src/server/control.rs](../../crates/gateway/src/server/control.rs), [crates/gateway/src/server/mod.rs](../../crates/gateway/src/server/mod.rs), [crates/gateway/src/client/endpoints.rs](../../crates/gateway/src/client/endpoints.rs), [crates/kernel/src/gateway/auth.rs](../../crates/kernel/src/gateway/auth.rs), [crates/proto/src/extension.rs](../../crates/proto/src/extension.rs), [apps/server/src/layout.rs](../../apps/server/src/layout.rs), [apps/server/src/env.rs](../../apps/server/src/env.rs), [apps/server/src/runtime.rs](../../apps/server/src/runtime.rs), [apps/server/src/extensions/mod.rs](../../apps/server/src/extensions/mod.rs), [apps/cli/src/cli/ext.rs](../../apps/cli/src/cli/ext.rs), [docs/roadmap.md](../roadmap.md).
