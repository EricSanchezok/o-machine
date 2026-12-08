# O-Machine Roadmap & v1.0 Evolution Contract

This document defines O-Machine's phased engineering milestones from `v0.x` agile development to `v1.0+` long-term compatibility, alongside the four-layer migration ownership contract already wired into the repository.

## Phased Milestones

### Stage 1 — Core Loop (`v0.x`, active)
Schema and configuration contracts may evolve freely before `v1.0` while prioritizing the end-to-end personal AI agent loop:

- **Completed foundation**: Pure Rust microkernel (`proto`, `kernel`), multi-vendor LLM routing (`oracle` with unified `RecoveryClass` / `RetryPolicy` Full-Jitter backoff+failover and decoupled `runtime::recovery` in [ADR 0013](decisions/0013-inference-error-taxonomy-and-recovery-architecture.md), plus pure-Rust multimodal `MediaPolicy` compilation, 4-protocol tool-result parity, multimodal `read_blob`, and cold-cache media pruning in [ADR 0014](decisions/0014-multimodal-media-pipeline-and-context-lifecycle.md)) + remote host LLM management (`OracleHost` `oracle.*` with `StateStore` overlays, isolated AEAD `oracle.vault`, bootstrap tombstones/`reset`, and draft connectivity probing), pure symmetric three-plane HTTP/WS transport (`gateway` with unified `ExtensionPlane` `/v1/extension` `5 Upcalls × 9 Syscalls`, inter-extension Control RPC & global `BotControl` in [0013](specs/0013-inter-extension-control-rpc-and-general-primitives.md), unified tri-channel `SignalBus` / `WS /v1/signal` / `signal.{emit,list}` custom Pub/Sub in [0014](specs/0014-unified-signal-bus-and-custom-signals.md), declarative extension `[config]` / `[[config.fields]]` / `ext.vault` / `NeedsConfig` lifecycle / `LiveExtensionConfig` / `om ext config` in [0015](specs/0015-declarative-extension-configuration.md) & [ADR 0012](decisions/0012-declarative-extension-configuration-and-lifecycle.md), Wave 1 public-internet hardening in [0011](specs/0011-public-hardening-and-token-hygiene.md), and Wave 2 single-host cloud ops, streaming `BlobWriter` uploads, `Telemetry` TTL pruning, `oms {backup, restore, doctor}`, anti-SSRF server-side remote extension distribution + static `registry.json` (`om ext search/install`), Secret-File Sidecar auth (`--extension-token-file` / `[[extensions.external_tokens]]` + `oms-ext-workspace --token-file`), `deploy/` Docker/Compose/Caddy/`systemd`/`launchd` presets, deterministic ustar bundler, and multi-arch release CI in [0012](specs/0012-cloud-ops-extension-distribution-and-packaging.md)), unified zero-kernel official SDK (`sdk` with composable `client` including `RegistryClient`, `ext` including `LiveExtensionConfig`, `ext-daemon`, and `ext-cli` features), KERI cryptographic identity & QR device pairing (`oms` + `om` including `om model`, `om capability`, `om control`, `om signal`, `om bot watch`, `om ext config`, and `om token {create,rotate}`), durable SWMR SQLite + local FS CAS + AEAD-encrypted `0600 FsSecretStore` (`sqlite + fs`), exclusive `oms.lock`, the four-layer migration architecture, `oms` `ExtensionHost` + `om ext` / `om-<name>` external subcommand dispatch, the complete three-layer `Skill` architecture (cloud-authoritative Git-style `SkillRegistry` with owner-pinned `BlobStore` & four-way `BotPolicy`, `om skill` CLI & `extensions/workspace` event-driven `$OMACHINE_SKILLS_DIR` mirroring, and `ExtensionPlane` `UpcallKind::Skill` / `SkillsSync` ephemeral remote skill mounting), the standalone hot-pluggable MCP `2025-11-25`/`2026` adapter extension (`extensions/mcp`: `extension.toml` + `oms-ext-mcp` + `om-mcp` with tools + SEP-2640 `io.modelcontextprotocol/skills` + headless OAuth 2.1 and zero compile-time coupling to `oms`/`om`), the first-party workspace execution & binary blob-bridging extension (`extensions/workspace`: `extension.toml` + `oms-ext-workspace` + `om-workspace`, Bot execution/blob/skill surface, event-driven `$OMACHINE_SKILLS_DIR` sync, and zero-`unsafe` Linux Landlock + `oom_score_adj` hardening), and the first-party cognitive long-term memory extension (`extensions/memory`: `extension.toml` + `oms-ext-memory` + `om-memory`, tape-native bi-temporal SQLite + CJK-bigram FTS5 + local CPU ONNX INT8 embeddings & cross-encoder reranker, semantic-free hierarchical banks + Default-Deny Bot ACL, Hot `BeforeInfer` recall + Warm `SignalBus` observer + Cold sleep-time `Dreamer` & diff-gated `StaticSlot` mental models, declarative hot-reload `[config]`, Markdown export, and zero compile-time coupling to `oms`/`om`/`kernel` in [0016](specs/0016-memory-extension.md) & [ADR 0015](decisions/0015-memory-extension-architecture.md)).
- **Next core loop focus**:
  - Wave 3 stateless cloud-native persistence (`storage[s3]` for AWS S3 / Alibaba Cloud OSS / R2 / MinIO, `storage[postgres]`, `PgSecretStore`, `OMACHINE_SIGNING_KEY`, and cold-boot `ExtensionHost` reconciliation) — tracked in [draft-cloud-readiness-and-deployment.md](specs/draft-cloud-readiness-and-deployment.md).
  - Remote `omn` device nodes, explicit approval guardrails, and optional macOS/Windows native desktop sandboxes.
  - Persistent cron & prospective reminder scheduling (`extensions/scheduler`).
  - Messaging channel bridges (`extensions/channels`) and multi-device UX polish.

### Stage 2 — Hardening & Contract Freeze (`v0.9 / v1.0-rc`)
Before cutting `v1.0.0`, freeze all persistent contracts and verify zero-loss upgrades:

1. **Freeze `0001_initial.sql` as immutable `v1.0` baseline** and commit golden database fixtures (`crates/storage/tests/fixtures/db/v0001.db`) tested continuously in CI on every subsequent schema version.
2. **Lock host directory contracts** (`~/.o-machine-server/{config.toml,secrets.env,identity/,data/,secrets/,extensions/,backups/,logs/,workspace/}` and `~/.o-machine/{machines.toml,tokens/,extensions/}`).
3. **Evaluate telemetry retention & cold/hot separation** (default TTL retention and/or splitting high-volume `telemetry_*` tables into `data/telemetry.db` so long-running telemetry never bloats core event upgrades).
4. **Ship distribution & service supervision** (GitHub Releases, Homebrew formula, container image, `systemd` / `launchd` units).

### Stage 3 — Zero-Downtime Evolution (`v1.0+`)
Every release guarantees forward-only, fast, crash-safe upgrades without multi-hour startup stalls:

- **O(1) startup DDL only** (`< 1s`): `CREATE TABLE`, `ALTER TABLE ADD COLUMN ... DEFAULT <const>`, small targeted indexes.
- **O(N) work always runs in the background**: enqueued in `background_migrations`, executed in bounded `BEGIN IMMEDIATE` batches with writer-lock yield pauses and crash-resumable cursors.
- **Historical Event/JSON payloads never rewritten in place**: evolved via O(1) read-time upcasting (`proto::compat::Upcast`, `#[serde(default)]`, `#[serde(alias)]`).
- **Safety nets always active**: automatic consistent SQLite hot backup into `<data-dir>/backups/` prior to `vN -> vN+1` upgrades, strict downgrade refusal (`db_version > binary_version`, `config.toml`/`machines.toml` `schema_version > supported`), and rollback via backup restore rather than destructive down-migrations.

## Four-Layer Migration Ownership

| Migration Responsibility | Canonical Code Location | Execution Timing |
| --- | --- | --- |
| **SQLite O(1) DDL & pre-migration hot backup** | `crates/storage/src/sqlite/migrations/{mod.rs, sql/*.sql}` | Synchronous & transactional inside `SqliteDb::open` |
| **SQLite O(N) resumable data backfills** | `crates/storage/src/sqlite/background/mod.rs` | Asynchronous batched worker after startup; resumes across restarts |
| **Event & JSON payload evolution** | `crates/proto/src/compat/mod.rs` (and owning `crates/kernel` types) | O(1) read-time memory upcasting (storage-backend agnostic) |
| **Host config, directory layout & startup orchestration** | `apps/server/src/migrate/` and `apps/cli/src/migrate/` | Under exclusive `oms.lock` / before strict config parsing |
