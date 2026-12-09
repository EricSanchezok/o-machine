# 0028 — Extension Ecosystem Foundation: `om-ext/1` ABI Window, Versioned Contracts, DAG Supervision, Two-Layer Identity, Ed25519 Trust Ring, and 4-in-1 Atomic Rollback

## Status

Accepted
Class: architecture

## Context and Problem Statement

O-Machine treats its cloud microkernel (`oms`) as a personal-agent operating system hosting hot-pluggable out-of-process extensions (`extensions/*`, third-party bundles, and remote device nodes). Before freezing v1.0 wire and packaging contracts, five structural scaling hazards had to be solved cleanly at the architectural layer rather than patched piecemeal after release:

1. **Wire ABI Cliff & Silent Inter-Extension Drift**: Exact string matching on `EXTENSION_PROTOCOL_VERSION = "om-ext/0-alpha"` turned any additive Extension Plane evolution into a breaking cliff, while unversioned `ControlServiceSpec.interface: Option<String>` and unversioned `SignalSpec` allowed independently upgraded extensions to drift silently on RPC and signal schemas.
2. **Missing Dependency Graph & Unreproducible Fleet State**: `ExtensionHost::recover()` launched extensions in alphabetical ID order with no startup dependency awareness, no reverse-dependency protection on `remove`/`disable`/breaking `upgrade`, and no reproducible lockfile pinning exact digests, signatures, and topology.
3. **Flat Global Naming Collisions & Diamond Deadlocks**: `ExtensionId` (`1..=30` `[a-z0-9-]`) must stay short and flat to satisfy OpenAI/Anthropic 64-character `[a-zA-Z0-9_-]` LLM wire tool-name limits, `SourceId` (`ext:<id>`), `StateStore`/`SecretStore` isolation, and `om-<id>` CLI dispatch — yet using a single flat ID globally invited package squatting, prevented multi-instance `--as` installs (`manifest.extension.id != dir_name`), and risked Kubernetes-CRD-style diamond version lockouts.
4. **Supply Chain Tampering & Silent Hot-Upgrade Privilege Escalation**: `RegistryArtifact.signature` was unimplemented, `registry.json` lacked monotonic anti-rollback sequence numbers and expiration bounds, cross-extension interface callers had to request wildcard `control_call = ["*"]`, and hot upgrades could quietly widen permissions, swap publishers, or downgrade versions without a server-enforced gate.
5. **Half-Rolled-Back Private Data**: `ExtensionDiskRegistry`'s `.rollback-*` mechanism restored `bundle/` on failed boot probes while leaving mutated SQLite files in `data/` and keys in `StateStore["ext:<id>:*"]` permanently migrated forward, with no retained recovery point for post-boot semantic bugs.

## Decision Drivers

- **Shortest single-track logic path**: Eliminate redundant dual-ID fields, dual API-level ranges, half-valid optional version pairs, literal-vs-template manifest dual parsing, and duplicate manifest SHA-256 request hashes.
- **Hard 64-character LLM wire compatibility**: Preserve compact flat `ExtensionId` (`1..=30` `[a-z0-9-]`) across LLM tool names, storage prefixes, namespaces, and `om-<id>` binaries while giving the global ecosystem collision-free publisher namespacing.
- **Zero-cascade runtime fault isolation**: Prevent `systemd BindsTo=`-style crash cascades while still guaranteeing race-free topological startup and safe operator lifecycle mutations.
- **Zero-trust server enforcement & zero `unsafe` code**: Verify signatures, watermarks, permission escalations, package hijacks, and downgrades authoritatively inside `oms` using workspace `ed25519-dalek` and safe CoW reflinks (`reflink-copy`).
- **Permanent anti-drift enforcement**: Lock Manifest v2, `"$self"`-only namespaces, and `proto`↔packager constants via deterministic repository hygiene gates.

## Considered Options

1. **Five-pillar cohesive OS foundation**: `<publisher>/<name>` `PackageId` + local `ExtensionId` (`--as`, `"$self"`-only manifests); `om-ext/1` + single `api_level: u32` window + `features` negotiation; interface-only `[contracts]` (`InterfaceContract` & `SignalContract`, optional `recommended_providers`); topological boot with `NeedsDependencies` + runtime fault isolation + reverse-dep guards + auto-maintained `extensions.lock`; fail-closed Ed25519 Base64URL trust ring (`trust.json`) + signed `registry.json` + server-enforced `PermissionDiff` (`approve_permissions` + `expected_manifest_sha256`) + `control_call_interfaces`; and quiesced 4-in-1 cold-state CoW snapshot with retained `.last-good/` manual `rollback` (Chosen)
2. **Minimal protocol placeholders**: Add optional unused metadata fields (`min_api`, `signature`, `depends`) while deferring DAG supervision, signature verification, `PermissionDiff` enforcement, and 4-in-1 data rollback until post-v1.0
3. **Full package-name dependency solver + KERI publisher logs + `BindsTo=` runtime cascade stopping + multi-generation snapshot stacks**: Allow hard `PackageId@^semver` dependencies, require full KERI key-rotation logs per publisher, stop dependents whenever a provider faults, and retain multi-version snapshot histories on disk

## Decision Outcome

Chosen option: **Option 1** — land the complete, minimal-path five-pillar foundation directly before v1.0 freeze across `crates/proto`, `crates/host`, `crates/kernel`, `crates/gateway`, `crates/sdk`, `apps/server`, `apps/cli`, all 8 first-party extensions, and `scripts/`:

- **Two-Layer Identity & `"$self"` Binding**: `PackageId` (`<publisher>/<name>`) replaces `ExtensionMetaSection.id` and `RegistryExtensionEntry.id`; `omachine/*` defaults to `<name>`, third-party packages default to `<publisher>-<name>` (requiring `--as <id>` if exceeding 30 characters); `extension.toml` restricts `control_provide`, `signal_emit`, and `config.test_action` exclusively to `"$self"` / `"$self-<suffix>"` templates bound at mount time, while `om <id>` injects `OMACHINE_EXT_ID` so multi-instance companion CLIs target `<id>.*` automatically.
- **Core ABI Window & Versioned Contracts**: `EXTENSION_PROTOCOL_VERSION = "om-ext/1"`, single `api_level: u32 = 1` validated against `[MIN_SUPPORTED_EXTENSION_API_LEVEL, EXTENSION_API_LEVEL]`, symmetrical `features` negotiation on `WS /v1/extension`, single typed `ControlServiceSpec.interface: Option<InterfaceContract>` and `SignalSpec.contract: Option<SignalContract>` unified under `ContractId`, and interface-only `[contracts].requires` (`provider.major == req.major && provider.minor >= req.minor`) with optional `recommended_providers` for CLI auto-install ergonomics.
- **DAG Supervision, Fault Isolation & Lockfile**: Pure `ExtensionDependencyGraph` drives cycle rejection, topological boot via `ExtensionRuntimeState::NeedsDependencies` (`missing_dependencies`, twin of `NeedsConfig` / `missing_config`), event-driven wakeup from supervised and external providers, runtime fault isolation via `Signal::RuntimeChanged` without cascade-killing, reverse-dependency refusal on `remove`/`disable`/breaking `upgrade`/`rollback` (`--force` override), and auto-maintained `<data-dir>/extensions/extensions.lock` (`ext.graph` / `om ext tree`, `ext.lock` / `om ext lock {export, sync [--prune]}`).
- **Fail-Closed Ed25519 Trust & Hot-Upgrade Gates**: `<data-dir>/extensions/trust.json` stores trusted Ed25519 Base64URL keys and per-registry monotonic `sequence` watermarks; remote registry/URL installs enforce valid signatures and non-expired indexes while local unsigned bundles require explicit `--allow-unsigned` (blockable via `OMACHINE_EXT_TRUST_POLICY=enforced`); `control_call_interfaces` replaces wildcard cross-extension grants; and `ExtensionHost::install` enforces `PermissionDiff` escalation approval (`approve_permissions && expected_manifest_sha256`), cross-`PackageId` hijack blocking (`replace_package`), and SemVer downgrade blocking (`allow_downgrade`).
- **4-in-1 Cold-State Snapshot & Manual Rollback**: After `suspend_existing_if_present`, `oms` atomically captures `bundle/`, `data/` (CoW `reflink-copy` preferred, bounded non-CoW copy capped by `OMACHINE_EXT_MAX_SNAPSHOT_MB` = 1024 MiB), `StateStore["ext:<id>:*"]` (strictly disjoint from host `[config]` and `SecretStore`), and `extension.toml`/`state.json`, automatically rolling back failed boots or interrupted crashes and retaining the latest committed `.last-good/` snapshot for `ext.rollback` (`om ext rollback <id>`).

### Positive Consequences

- Extensions evolve safely across kernel releases and multiple major inter-extension contract versions without breaking LLM wire tool limits or risking diamond lockouts.
- Multi-instance deployments (`--as workspace-gpu`, sidecar `manifest_file` + `extension_id`, and `om workspace-gpu ...`) work uniformly across every extension by construction.
- Supply-chain tampering, rollback/freeze attacks, silent hot-upgrade escalations, publisher hijacks, and half-rolled-back private databases are eliminated fail-closed inside `oms`.
- `scripts/verify-rust-hygiene.mjs` Rule #9 prevents Manifest v2, `"$self"`, and bundler constant drift on every local check and CI run.

### Negative Consequences

- Pre-v1.0 breaking upgrade of `extension.toml` (`schema_version = 2`), `registry.json` (`schema_version = 2`), `EXTENSION_PROTOCOL_VERSION` (`"om-ext/1"`), and `ControlServiceSpec.interface` requires atomic updates across all 8 built-in extensions, tests, and `scripts/build-extension-bundle.mjs`.
- Local unsigned bundle development requires passing `--allow-unsigned` explicitly (or generating and trusting a local Ed25519 key via `build-extension-bundle.mjs keygen`).
- Retaining `.last-good/` keeps up to one prior bundle and data snapshot per upgraded extension (instant and near-zero extra blocks on CoW filesystems like APFS/Btrfs/XFS; bounded by `max_snapshot_mb` on non-CoW filesystems).

## Pros and Cons of the Options

### Option 1: Five-Pillar Cohesive OS Foundation

- Good, because it solves all five structural scaling hazards end-to-end with the shortest non-redundant logic paths, zero `unsafe` code, and deterministic CI guardrails before v1.0 freeze.
- Bad, because it touches every layer from `crates/proto` through `apps/cli` and all 8 built-in extensions in a coordinated pre-v1.0 cutover.

### Option 2: Minimal Protocol Placeholders

- Good, because initial code churn is small.
- Bad, because unverified fields rot rapidly without runtime enforcement, creating false security confidence and forcing disruptive breaking migrations once third-party extensions exist.

### Option 3: Concrete Package Deps + KERI Publisher Logs + Cascade Stopping + Snapshot Stacks

- Good, because concrete package deps mimic Cargo/npm and multi-generation snapshots allow arbitrary-depth rollbacks.
- Bad, because hard `PackageId` dependencies recreate diamond lockouts and prevent alternative contract implementations; full KERI logs raise third-party publishing friction disproportionately; `BindsTo=` cascade-killing destabilizes live agent sessions and invalidates LLM KV-caches on provider hot-reloads; and multi-generation snapshot stacks add storage-GC complexity beyond a single post-upgrade safety net.

## Links

- Governing Spec: [0028 — Extension Ecosystem Foundation](../specs/0028-extension-ecosystem-foundation.md)
- Related ADR: [0008 — Unified `ExtensionPlane`, `5 Upcalls × 9 Syscalls` contract, and hot-pluggable out-of-process extensions](0008-extension-plane-and-hot-plug-architecture.md)
- Related ADR: [0012 — Declarative extension configuration (`[config]` / `[[config.fields]]`), isolated `ext.vault` storage, and `NeedsConfig` lifecycle](0012-declarative-extension-configuration-and-lifecycle.md)
- Related ADR: [0017 — Symmetric least-privilege extension authorization across supervised, sidecar, token, and pairing paths](0017-symmetric-extension-authorization-and-external-sidecars.md)
- Related ADR: [0021 — Pure-kernel primitives: `Bot.labels`, kernel-owned single-track `ext.*`, `ReasoningEffort`, and normalized `Event.idempotency_key`](0021-core-primitives-labels-ext-directory-and-reasoning.md)
- External Source — Fuchsia FIDL Platform Versioning (`api_level` compatibility windows): https://fuchsia.dev/fuchsia-src/contribute/evolution/fidl-versioning
- External Source — WebAssembly Component Model / WIT Versioned Interface Contracts: https://component-model.bytecodealliance.org/design/wit.html
- External Source — The Update Framework (TUF) Specification (rollback/freeze protection via monotonic sequence & expiry metadata): https://theupdateframework.github.io/specification/latest/
- External Source — Chrome Extensions Permission Warnings & Upgrade Diff Gating: https://developer.chrome.com/docs/extensions/develop/concepts/permission-warnings
- External Source — `systemd.unit` Ordering (`After`/`Requires` vs `BindsTo` blast-radius avoidance): https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html
- External Source — Copy-on-Write Reflinks (`clonefile` / `FICLONE` via `reflink-copy`): https://docs.rs/reflink-copy/
