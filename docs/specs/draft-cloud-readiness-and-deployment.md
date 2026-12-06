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

### Wave 2 — Multi-Client Extension Distribution, Sidecar Secret-File Auth, Packaging & Single-Host Ops (P1 + Single-Host P2)

Promoted to Approved specification: [0012 — Wave 1 Audit Remediation, Single-Host Cloud Ops, Multi-Client Extension Distribution, and Packaging](0012-cloud-ops-extension-distribution-and-packaging.md).

- Note: GUI control-schema self-description (`<namespace>.schema`) is intentionally deferred until Desktop/Mobile GUI development (YAGNI), where it will reuse standard JSON Schema symmetrical with `CapabilitySpec`.
- Note: Sidecar bootstrap credentials standardized on Docker/Kubernetes/systemd read-only secret file mounts (`[[extensions.external_tokens]]` / `--extension-token-file` + `--token-file`) backed by `Gateway::set_memory_token`, avoiding plaintext secret env-var DSLs.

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
