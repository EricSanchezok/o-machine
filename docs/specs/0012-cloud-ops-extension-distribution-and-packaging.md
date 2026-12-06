# Wave 1 Audit Remediation, Single-Host Cloud Ops, Multi-Client Extension Distribution, and Packaging

Artifact-Version: 1
Status: Approved

## Intent

Close every critical/high/medium standards and security gap identified during the post-Wave-1 audit (Phase 0), then ship O-Machine's single-host cloud production operations, server-side anti-SSRF remote extension distribution over static `registry.json`, cloud-native Secret-File Sidecar authentication, and multi-arch container/VPS deployment presets (Phases 1–4) so a single Alibaba Cloud / AWS / VPS host runs reliably long-term before Wave 3 stateless persistence (`s3`/`postgres`).

Non-goals: GUI control-schema self-description DSL (deferred until Desktop/Mobile GUI exists), PostgreSQL or S3-compatible persistence backends (Wave 3), or mobile push notification bridges (`extensions/push`, Wave 3).

## Contract

### Phase 0 — Wave 1 Security & Standards Remediation

1. **Monotonic token privilege attenuation & linearizable `TokenStore` (`proto`, `kernel`)**:
   - `PlaneAccess::contains(self, other)` enforces strict subset delegation: `token.create`, `token.put`, and `pair.create` reject requested planes exceeding the caller's `planes`; cross-token `token.rotate`, `token.revoke`, and `token.put` require target `planes` to be a subset of caller `planes`.
   - `token.rotate` preserves existing `expires_at` when `ttl_secs` is omitted, and expiring callers cannot mint or extend tokens past their own `expires_at`.
   - `create_token` and `token.put` share identical validation including `is_valid_control_namespace` checks on `extension.control_namespaces`.
   - `TokenStore` serializes persisted-token mutations under an async `token_op_lock`, rolls back `rotate_token` step-2 failures, cancels/evicts active sessions when `token.put` replaces an existing ID, filters expired tokens in `has_source_id`, and runs expired token/pairing purge + `last_used_at` flush in a dedicated `Kernel::run()` maintenance task independent of `blob_sweep_interval`.
2. **Strict RFC 3986 loopback/HTTPS guardrail, byte-level anti-spoofing XFF, exact IPv6 `/64` rate limiting, and RFC/WHATWG HTTP headers (`gateway`)**:
   - `is_loopback_endpoint` and `normalize_endpoint_url` parse RFC 3986 authority strictly (case-insensitive scheme, split on `/ ? # \`, proper `Ipv4Addr::is_loopback()` / `Ipv6Addr::to_canonical().is_loopback()` — never `starts_with("127.")`), and `EndpointPool` disables automatic HTTP redirects (`Policy::none()`).
   - `resolve_client_ip_from_xff_bytes` parses raw `X-Forwarded-For` header bytes right-to-left per hop (immune to `obs-text` header dropping) and accepts `ip:port` / `[ipv6]:port` proxy hops; `parse_ip_net` strictly requires `/96..=/128` for IPv4-mapped IPv6 CIDRs.
   - `MaybePeerIp(Option<IpAddr>)` fails closed (never defaults to `127.0.0.1` when `ConnectInfo` is absent).
   - `RateLimiter` keys IPv6 by `/64`, uses exact zero-drift integer refill (`TOKEN_SCALE = 60_000`), isolates per-bucket locks with idle-first eviction, and bounds `auth_failure` globally alongside configurable global multipliers.
   - CORS explicitly allows `Authorization`, `Content-Type`, `Range`, `If-None-Match`, `x-blob-name` and exposes `Retry-After`, `ETag`, `Content-Range`, `Accept-Ranges`, `x-blob-name`, `x-blob-pinned`; `401` responses include `WWW-Authenticate: Bearer`; dynamic/auth endpoints emit `Cache-Control: no-store`; blob downloads emit `Vary: Authorization`, `X-Content-Type-Options: nosniff`, and `Content-Security-Policy: default-src 'none'; sandbox`.
   - Mount `/livez` (`200`), `/readyz` (`200` iff `!shutdown && machine_id.is_some()`, else `503`), and return `503` on `/healthz` while draining; enforce `max_ws_connections` on `ServerConfig`, rate-limit `/v1/pair/redeem` before body read, authorize blob uploads/downloads (`403` on missing `Storage` scope) before reading body or validating `BlobId`, and check revocation via O(1) `CancelToken` per download chunk.
   - Client transport rejects profile version downgrades, passes effective filtered endpoints to `on_identity_updated`, applies a 30s per-version sync cooldown, covers `ResilientExtensionConnection` and `BlobsApi`, maps WS `429`/`Retry-After`, runs pre-redeem `/healthz` verification on single-endpoint `pair()`, and deduplicates `identity.update_profile` fetches.
3. **Recovery-key symlink/clobber hardening & zero-lockout CLI rotation (`host`, `apps/server`, `apps/cli`)**:
   - `host::fs` enforces `DirBuilderExt::mode(0o700)`, randomized temp sibling suffixes, `write_secret_0600_create_new` (`O_NOFOLLOW` + `create_new`), and `verify_secret_file_not_world_readable`.
   - `oms` validates `--recovery-key-file` via deepest-existing-ancestor canonicalization against all `ServerLayout` directories, refuses overwriting existing files, prints emergency fallback if write fails post-init, adds `OMACHINE_RATE_LIMIT_*` env overrides, and warns on wildcard `trusted_proxies`, disabled public rate limits, or `https://` without `trusted_proxies`.
   - `om token rotate` performs two-phase safe cutover (60s safety grace → local `0600` persist → best-effort revoke, printing replacement secret on disk error); `allow_insecure_http` persists only when non-loopback plaintext endpoints exist, auto-clears upon HTTPS migration, and is checked in `resolve_credentials`; `om ext install` propagates auth/MITM/network errors from `status()`.

### Phases 1–4 — Wave 2 Cloud Ops, Distribution & Packaging

4. **Streaming `BlobStore` uploads, `Telemetry` TTL pruning, and `oms {backup, restore, doctor}` (`kernel`, `storage`, `gateway`, `apps/server`)**:
   - `BlobStore::begin_put` returns a chunk-push `BlobWriter`; `SqliteFsBlobStore` streams directly to a `NamedTempFile` in `blobs/.tmp` with incremental SHA-256 and persists into sharded CAS inside `BEGIN IMMEDIATE` (TOCTOU-safe, $O(1)$ RAM); `POST /v1/blobs` streams HTTP body chunks directly into `BlobWriter`.
   - `Telemetry::prune_before(cutoff_ms)` deletes expired rows in bounded transactions (`SqliteTelemetry`) and sorted-vec drains (`InMemoryTelemetry`), driven by `KernelConfig.telemetry_retention_days` (default `90`, `0` disables; `OMACHINE_TELEMETRY_RETENTION_DAYS`) inside `Kernel::run()`.
   - `oms backup`, `oms restore` (acquiring exclusive `InstanceLock` with staging + rollback), and read-only `oms doctor [--json]` (non-destructive lock probe, keystore/SQLite/config/permissions diagnostics) operate cleanly on `<data-dir>`.
5. **Server-side anti-SSRF remote extension install & static `registry.json` (`proto`, `host`, `sdk`, `apps/server`, `apps/cli`)**:
   - `ExtensionInstallRequest` replaces `blob_id` with tagged `source: ExtensionInstallSource::{ Blob { blob_id }, Url { url, expected_archive_sha256 } }`; `proto::extension` defines `ExtensionRegistryIndex` (`schema_version = 1`), `RegistryExtensionEntry`, and `RegistryArtifact` (with reserved optional `signature`).
   - `oms` `[extensions]` config adds `allowed_install_hosts`, `allow_private_registry_hosts`, and `max_remote_bundle_mb`; `ExtensionHost` fetches `Url` sources over HTTPS with DNS-pinned anti-SSRF IP filtering (blocking loopback, RFC 1918, link-local / `169.254.169.254`, CGNAT, ULA, multicast on initial request and every redirect hop), streams to temp file verifying both `archive_sha256` and `manifest_sha256`, and extracts via streaming reader into the existing transactional stop-before-swap installer.
   - `sdk::registry::RegistryClient` fetches/parses `registry.json` and verifies companion CLI artifacts; `om ext search` and `om ext install <id[@ver] | https://... | ./path>` (plus `OMACHINE_EXT_REGISTRY`) support zero-upload remote installs and local companion CLI caching.
6. **Cloud-native Secret-File Sidecar auth (`apps/server`, `extensions/workspace`)**:
   - `oms` supports declarative `[[extensions.external_tokens]]` (`source_id`, `token_file`, `label`) in `config.toml` and repeatable `--extension-token-file <source_id>=<path>` on `oms serve`, loading non-world-readable Docker/K8s/systemd secret files into `Gateway::set_memory_token(..., TokenPolicy::extension_only(source_id))` *after* `maybe_mint_startup_pairing` so first-boot peer pairing is undisturbed.
   - `oms-ext-workspace` adds `--token-file` (`OMACHINE_WORKSPACE_TOKEN_FILE`) and `--allow-insecure-http` (`OMACHINE_ALLOW_INSECURE_HTTP`) for standalone Docker Compose / K8s Sidecar operation.
7. **Packaging, `deploy/` presets, and multi-arch release CI (`deploy/`, `scripts/`, `.github/workflows/`)**:
   - Conservative `glibc` (`debian:bookworm-slim`) multi-stage `deploy/Dockerfile.oms` (minimal zero-extension core) and `deploy/Dockerfile.workspace` (non-root isolated Sidecar), `deploy/docker-compose.yml` (`minimal`, `standard`, and `tls` profiles with native Compose `secrets:`), `deploy/Caddyfile`, `deploy/systemd/oms.service`, `deploy/launchd/com.omachine.oms.plist`, `deploy/README.md`, `scripts/build-extension-bundle.mjs`, and `.github/workflows/release.yml`.

## Plan

1. Execute Phase 0 Wave 1 remediations across `host`, `proto`, `kernel`, `gateway`, `apps/server`, and `apps/cli` with full regression coverage.
2. Execute Phase 1 (`BlobWriter` streaming, `Telemetry::prune_before`, `oms backup/restore/doctor`).
3. Execute Phase 2 (`ExtensionInstallSource`, anti-SSRF server fetcher, `registry.json` SDK + `om ext search/install`).
4. Execute Phase 3 (Secret-File external extension tokens on `oms` + `--token-file` / `--allow-insecure-http` on `oms-ext-workspace`).
5. Execute Phase 4 (`deploy/` Docker/Compose/Caddy/systemd/launchd templates + `build-extension-bundle.mjs` + `release.yml`), self-audit all changes, sync docs, and verify CI green.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features server -- -D warnings`
- `cargo clippy -p gateway --all-targets --no-default-features --features client -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo tree -p o-machine-cli --edges normal | grep -E "kernel|oracle|mcp|rmcp|sqlite|axum"` (empty)
- `cargo tree -p gateway --no-default-features --features client --edges normal | grep "kernel"` (empty)
- `node scripts/run-gates.mjs`

## Evidence

Pending until implementation.
