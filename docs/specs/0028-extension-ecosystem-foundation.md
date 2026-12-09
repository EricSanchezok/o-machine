# Extension Ecosystem Foundation: Core ABI Evolution, Versioned Contracts, Dependency Supervision, Two-Layer Identity, Supply Chain Trust, and 4-in-1 Atomic Rollback

Artifact-Version: 1
Status: Implemented

## Intent

Establish O-Machine's pre-v1.0 OS-level extension ecosystem foundation so hundreds or thousands of first-party and third-party extensions can evolve safely across kernel releases without ABI cliffs, silent inter-extension drift, startup races, naming collisions, diamond version deadlocks, supply-chain tampering, silent privilege escalation, or half-rolled-back private data:

1. **Core ABI Evolution & Versioned Contracts**: Replace exact-string-only wire matching (`om-ext/0-alpha`) with `EXTENSION_PROTOCOL_VERSION = "om-ext/1"`, a monotonic integer `api_level: u32` compatibility window (`[MIN_SUPPORTED_EXTENSION_API_LEVEL, EXTENSION_API_LEVEL]`), handshake `features` negotiation, and typed versioned inter-extension contracts (`InterfaceContract` `<interface>@<major>.<minor>` and `SignalContract` `signal:<family>@<major>.<minor>`) declared in `[contracts]` and reflected live across `ControlServiceSpec`, `SignalSpec`, `control.list`, `signal.list`, and `ext.list`.
2. **Static DAG Supervision & Reproducible Lockfile**: Resolve `[contracts].{provides, requires, optional}` deterministically via `ExtensionDependencyGraph`, boot extensions in topological order with `ExtensionRuntimeState::NeedsDependencies` (`missing_dependencies`) waking on provider readiness, isolate runtime faults without cascade-killing dependents, block unsafe `remove`/`disable`/breaking `upgrade`/`rollback` unless `force` is set, and auto-maintain `<data-dir>/extensions/extensions.lock` alongside `ext.graph` (`om ext tree`) and `ext.lock` (`om ext lock {export, sync [--prune]}`).
3. **Two-Layer Identity & Multi-Instance `--as` Coexistence**: Separate global `PackageId` (`<publisher>/<name>`) in manifests, registries, signatures, and lockfiles from local flat mount `ExtensionId` (`[a-z0-9-]`, `1..=30` chars; `omachine/*` defaults to `<name>`, third-party defaults to `<publisher>-<name>`, overridable via `--as <id>`). Enforce `"$self"` / `"$self-<suffix>"`-only self-owned namespaces in `extension.toml` (`control_provide`, `signal_emit`, `config.test_action`), support `manifest_file` + optional `extension_id` on `ExternalExtensionEntry`, inject `OMACHINE_EXT_ID` in `om <id>` external dispatch, and prevent diamond deadlocks via interface-only `requires` plus multi-version `provides` or side-by-side `--as` instances.
4. **Supply Chain Trust & Anti-Silent-Escalation Upgrades**: Enforce fail-closed Ed25519 Base64URL signatures over signed `registry.json` envelopes (monotonic `sequence` + `expires_at_ms` watermarks), bundles, and companion CLIs against `<data-dir>/extensions/trust.json` (`ext.trust.{list, add, remove}`, `OMACHINE_EXT_TRUST_POLICY={strict, enforced}`). Add fine-grained `control_call_interfaces`, server-enforced `PermissionDiff` escalation blocking (`approve_permissions && expected_manifest_sha256`), cross-`PackageId` hijack blocking (`replace_package`), and SemVer downgrade protection (`allow_downgrade`).
5. **4-in-1 Cold-State Atomic Rollback & Manual Rollback**: Inside the existing quiesced `suspend_existing_if_present` window, atomically snapshot `bundle/`, `data/` (CoW reflink via `reflink-copy` with recursive copy fallback capped by `OMACHINE_EXT_MAX_SNAPSHOT_MB`), `StateStore["ext:<id>:*"]` (physically disjoint from host `[config]` and `SecretStore`), and `extension.toml` + `state.json` into `.rollback-<seq>/`, recovering incomplete upgrades across crashes, promoting healthy upgrades to `.last-good/`, and exposing `ext.rollback` (`om ext rollback <id>`).

Non-goals:
- Dynamic LLM capability paging / context-budget compaction for 1,000 simultaneously installed extensions.
- Lazy on-demand process activation / socket-activated extension daemons.

## Contract

1. **Pure Protocol Contracts (`crates/proto`, `crates/host`)**:
   - `PackageId` (`<publisher>/<name>`, `OFFICIAL_PUBLISHER = "omachine"`), `SemVer`, `ContractVersion`, `InterfaceContract`, `SignalContract`, `ContractId`, `InterfaceFilter`, `SignalContractFilter`, `ExtensionFeature`, `ExtensionContractsSection`, `PermissionDiff`, `ExtensionDependencyGraph`, `ExtensionDependencyGraphView`, `ExtensionTrustPolicy`, `TrustedKeyRole`, `TrustedKeyRecord`, `ExtensionTrustStore`, `BundleSignature`, `ExtensionLockfile`, `LockedExtensionEntry`, and `ExtensionRollbackResult`.
   - `EXTENSION_PROTOCOL_VERSION = "om-ext/1"`, `EXTENSION_API_LEVEL = 1`, `MIN_SUPPORTED_EXTENSION_API_LEVEL = 1`, `EXTENSION_MANIFEST_SCHEMA_VERSION = 2`, `REGISTRY_SCHEMA_VERSION = 2`, `EXTENSION_LOCKFILE_SCHEMA_VERSION = 1`.
   - `ExtensionMetaSection` and `RegistryExtensionEntry` carry `package: PackageId` and `api_level: u32` (removing legacy `id`). `extension.toml` `[permissions].{control_provide, signal_emit}` and `[config].test_action` accept only `"$self"` / `"$self-<suffix>"` templates resolved by `resolve_self_namespace_template(template, instance_id)`.
   - `ControlServiceSpec.interface: Option<InterfaceContract>` and `SignalSpec.contract: Option<SignalContract>`; compatibility law is `provider.major == req.major && provider.minor >= req.minor`.
   - `ExtensionRuntimeState::NeedsDependencies` pairs symmetrically with `NeedsConfig`, surfacing `missing_dependencies: Vec<ContractId>` alongside `missing_config: Vec<String>`.
   - Under `proto/verify`, canonical domain-separated Ed25519 verification covers `omachine-ext-registry-v1`, `omachine-ext-bundle-v1`, and `omachine-ext-cli-v1`.
2. **Kernel & Gateway Enforcement (`crates/kernel`, `crates/gateway`)**:
   - `WS /v1/extension` handshake validates `protocol_version == EXTENSION_PROTOCOL_VERSION`, `MIN_SUPPORTED_EXTENSION_API_LEVEL <= api_level <= EXTENSION_API_LEVEL`, and returns `ExtensionServerFrame::Registered { protocol_version, api_level, features, epoch }`.
   - Cross-extension Control Plane calls authorize if either `control_call` matches `<ns>.<action>` OR `control_call_interfaces` matches the target namespace's live registered `ControlServiceSpec.interface` (`<iface>@<maj>` or `<iface>@<maj>.<action>`).
   - `ExtensionSupervisor` exposes `remove(id, force)`, `set_enabled(id, enabled, force)`, `rollback(id, force)`, `dependency_graph()`, `lockfile()`, `trust_list()`, `trust_add(req)`, `trust_remove(key_id)`, and `trust_record_watermark(registry_url, sequence)` wired through Control Plane `ext.{graph, lock, rollback, trust.list, trust.add, trust.remove, trust.watermark}`.
3. **Server Supervision, Trust, Snapshots & Lockfile (`apps/server`)**:
   - `ServerLayout` owns `extension_trust_path()` (`trust.json`) and `extension_lockfile_path()` (`extensions.lock`); `ExtensionsSection` adds `trust_policy` (`OMACHINE_EXT_TRUST_POLICY`) and `max_snapshot_mb` (`OMACHINE_EXT_MAX_SNAPSHOT_MB`, default `1024`).
   - `ExtensionHost::install(req)` executes one linear pipeline: archive acquire → staging → `verify_staged_install` (ABI, trust/signature, hijack, downgrade, `PermissionDiff` escalation requiring `approve_permissions && expected_manifest_sha256`, namespace collision, cycle/missing-dep gate, reverse-dep breaking-contract gate) → suspend → 4-in-1 cold snapshot → atomic swap → `extensions.lock` → supervisor activation & readiness probe → commit to `.last-good/` or 4-in-1 auto-rollback.
   - `ExtensionHost::recover()` finishes any pending 4-in-1 crash rollback (including `StateStore["ext:<id>:*"]`), boots in topological order with `NeedsDependencies`, and wakes waiting dependents upon `Running` provider announcements (including external sidecars).
4. **SDK, CLI, Packager, Extensions & Anti-Drift Gates (`crates/sdk`, `apps/cli`, `scripts/`, `extensions/*`)**:
   - `RegistryClient` validates signed v2 `registry.json` indexes (with sequence watermarks and expiry checks) and verifies companion CLI Ed25519 signatures.
   - `om ext` supports `install` (`--as`, `--approve-permissions`, `--allow-unsigned`, `--allow-downgrade`, `--allow-missing-deps`, `--replace-package`, `--skip-data-snapshot`, `--no-deps`, auto-dependency install, interactive `PermissionDiff` review), `tree`, `lock {export, sync [--prune]}`, `rollback`, `trust {list, add, remove}`, and fixes `<publisher>/<name>` classification plus `OMACHINE_EXT_ID` injection on external dispatch.
   - `scripts/build-extension-bundle.mjs` emits Manifest/Registry v2 with zero-dep `node:crypto` Ed25519 `keygen`/`pack`/`index` signing; `scripts/verify-rust-hygiene.mjs` Rule #9 permanently enforces Manifest v2 + `"$self"` across `extensions/**/extension.toml` and 1:1 constant alignment between `crates/proto` and `scripts/build-extension-bundle.mjs`.

## Plan

1. Record [ADR 0028](../decisions/0028-extension-ecosystem-foundation.md) and Spec `0028` (`Approved`), and add pure foundation contracts (`PackageId`, `contract`, `extension/{graph, trust, lockfile}`, `PermissionDiff`, `host` CoW snapshot helper) with unit tests.
2. Execute the atomic single-track cutover (`om-ext/1`, `api_level`, `features`, Manifest v2 + `$self`, `InterfaceContract`/`SignalContract`, `control_call_interfaces`, `NeedsDependencies`) across `proto`, `kernel`, `gateway`, `sdk`, `server`, `cli`, all 8 `extensions/*`, and `scripts/build-extension-bundle.mjs`.
3. Implement `apps/server` trust verification, topological `recover()` + `NeedsDependencies` wakeup, reverse-dep guards, single-pipeline `install()` security gates, 4-in-1 cold-state snapshot/crash-recovery/manual `rollback()`, and `extensions.lock`, paired with `gateway`/`sdk`/`om ext` CLI and Ed25519 bundler signing.
4. Add end-to-end integration tests across all 5 pillars, enable `scripts/verify-rust-hygiene.mjs` Rule #9, sync all repository docs & release workflow, promote Spec `0028` to `Implemented` and ADR `0028` to `Accepted`, and verify full CI green on `main`.

## Verification

- `node scripts/run-gates.mjs`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `cargo test --doc --workspace --all-features`
- Dedicated unit and integration suites covering ABI `api_level` window & `features` negotiation, multi-instance `--as` & diamond version coexistence, DAG topological startup & `NeedsDependencies` wakeup & reverse-dep guards, Ed25519 signature/watermark/expiry & `PermissionDiff`/hijack/downgrade rejection, 4-in-1 crash & manual data rollback, and `extensions.lock` export/sync.

## Evidence

- Pure contracts, SemVer strict total order, `$self` templates, `PermissionDiff`, `ExtensionDependencyGraph`, Ed25519 trust ring & watermarks, and lockfile validation: [crates/proto/tests/unit/ecosystem.rs](../../crates/proto/tests/unit/ecosystem.rs), [crates/proto/tests/unit/extension.rs](../../crates/proto/tests/unit/extension.rs).
- Safe CoW (`reflink-copy`) / recursive copy snapshot engine and embedded bundle signature inspection: [crates/host/tests/unit/extension.rs](../../crates/host/tests/unit/extension.rs).
- `WS /v1/extension` `api_level` window + forward-compatible `features` handshake negotiation, `control_call_interfaces` dynamic ACL enforcement, and `signal.list` `SignalContractFilter` filtering: [crates/kernel/tests/integration/extension_ecosystem.rs](../../crates/kernel/tests/integration/extension_ecosystem.rs).
- Live `ServerDaemon` DAG `NeedsDependencies` wakeup, runtime fault isolation, reverse-dep guards, cycle rejection, `--as` multi-instance & diamond major-version coexistence, `ExtensionTrustPolicy::Enforced` + Ed25519 verification + `PermissionDiff`/hijack/downgrade gates, and 4-in-1 cold-state auto-rollback / manual `ext.rollback` / crash recovery: [apps/server/tests/integration/extension_ecosystem.rs](../../apps/server/tests/integration/extension_ecosystem.rs), [apps/server/tests/integration/remote_install.rs](../../apps/server/tests/integration/remote_install.rs).
- Cross-language Node.js (`scripts/build-extension-bundle.mjs` `keygen`/`pack`/`index`) ↔ Rust Ed25519 signature verification, transitive registry dependency install, `--as` + `OMACHINE_EXT_ID` dispatch, `om ext tree`, `om ext rollback`, and `om ext lock export`/`sync --prune`: [apps/cli/tests/integration/ecosystem_cli.rs](../../apps/cli/tests/integration/ecosystem_cli.rs), [apps/cli/tests/integration/ext_cli.rs](../../apps/cli/tests/integration/ext_cli.rs).
- Permanent CI anti-drift gate (Rule #9 verifying Manifest v2, `"$self"` templates across all `extensions/**/extension.toml`, and `crates/proto` ↔ `scripts/build-extension-bundle.mjs` constant parity): [scripts/verify-rust-hygiene.mjs](../../scripts/verify-rust-hygiene.mjs).
